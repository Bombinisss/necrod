//! `NetTimedAction` (122): the conversation a client has with the server to run a
//! timed action on the world (`docs/M4-PERSISTENCE.md` 6f, "Opening and closing").
//!
//! `i8 id`, `u8 state`, `ConnectionPlayer` (`i16`), then `i64 duration` only on
//! `Accept`, and on `Request` a `utf16 type`, a `utf16 name` and a Lua table of
//! arguments. The server reads the referenced object or item and any arguments
//! needed by the action it implements.

use crate::inventory::{ContainerId, TransactionState};
use crate::writer::{put_i16, put_i64, put_utf};
use crate::{DecodeError, Reader};

mod health;
pub use health::{HealthAction, HealthArgs, ItemRef, PlayerRef};

/// What each known action declares as its `getDuration()`. The wire carries
/// `getDuration() * 20` milliseconds (`M4-PERSISTENCE.md` 6f), and the client divides
/// by 20 again, so the table holds the Lua number, not the product.
const DECLARED_DURATION: [(&str, i64); 13] = [
    ("ISRadioAction", 30),
    ("ISRestAction", 10_000),
    ("ISAddSheetRope", 20),
    ("ISRemoveSheetRope", 20),
    ("ISOpenCloseWindow", 1),
    ("ISSmashWindow", 35),
    ("ISRemoveBrokenGlass", 100),
    ("ISOpenCloseDoor", 0),
    ("ISOpenCloseCurtain", 0),
    ("ISAddSheetAction", 50),
    ("ISRemoveSheetAction", 50),
    ("ISLockDoor", 0),
    ("ISWearClothing", 50),
];

/// The milliseconds the wire carries per unit of a Lua `getDuration()`.
pub const DURATION_UNIT_MS: i64 = 20;

/// The `duration` an `Accept` carries for the action `kind`: its Lua `getDuration()`
/// times 20. The server validates the class separately from this timing lookup.
pub fn duration_ms(kind: &str) -> i64 {
    // The animation completes locally. NetTimedAction.getDuration keeps
    // the negative sentinel in milliseconds rather than scaling it.
    if matches!(kind, "ISSitOnGround" | "ISWaitWhileGettingUp") {
        return -1;
    }
    DECLARED_DURATION
        .iter()
        .find(|(name, _)| *name == kind)
        .map_or(0, |(_, declared)| declared * DURATION_UNIT_MS)
}

/// A `NetObject` argument: `objectType` `1` is an object on a square.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct ObjectRef {
    /// The object's index in its square's object list.
    pub index: i16,
    pub x: i32,
    pub y: i32,
    pub z: i8,
}

/// What a client asks for: the Lua action class and, when its arguments name one, the
/// object it acts on.
#[derive(Debug, Clone, PartialEq)]
pub struct TimedRequest {
    /// `type`: for example `ISOpenCloseWindow`.
    pub kind: String,
    pub name: String,
    /// The first argument of Lua type 7 (an `IsoObject`) read as a `NetObject`.
    pub object: Option<ObjectRef>,
    /// The hand equip or unequip arguments (`M5-ZOMBIES.md` 6c6 and 6c8).
    pub equip: Option<EquipArgs>,
    /// The item ID named by an `ISWearClothing` request.
    pub wear_item: Option<i32>,
    pub lock: Option<bool>,
    pub health: Option<HealthArgs>,
    /// Raw PZNetKahluaTable arguments for native subsystem actions.
    pub arguments: Vec<u8>,
}

/// `ISEquipWeaponAction`'s `actionArgs`: `item`, `maxTimeInit`, `primary`, `twoHands`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct EquipArgs {
    /// The item's ID. A table value of type 6 is a `ContainerID` then the `i32` item ID.
    pub item: Option<i32>,
    /// `maxTimeInit * 20`, the duration in milliseconds (6c6: `getDuration()` is `maxTime`).
    pub duration_ms: Option<i64>,
    /// `true` main hand, `false` off hand.
    pub primary: Option<bool>,
    pub two_hands: Option<bool>,
}

/// Read item action arguments from the table (`i32` count, then entries).
/// A value type this reader does not know ends the walk; what was found stands.
fn read_item_args(table: &[u8]) -> EquipArgs {
    let mut args = EquipArgs::default();
    let mut reader = Reader::new(table);
    let Ok(count) = reader.i32() else {
        return args;
    };
    for _ in 0..count.max(0) {
        let Ok(1) = reader.u8() else { return args };
        let Ok(key) = reader.utf() else { return args };
        let Ok(kind) = reader.u8() else { return args };
        match kind {
            0 => {
                if reader.i32().is_err() {
                    return args;
                }
            }
            1 => {
                if reader.utf().is_err() {
                    return args;
                }
            }
            2 => {
                let Ok(value) = reader.f64() else { return args };
                if key == "maxTimeInit" {
                    args.duration_ms = Some((value * DURATION_UNIT_MS as f64).round() as i64);
                }
            }
            5 => {
                let Ok(value) = reader.u8() else { return args };
                match key.as_str() {
                    "primary" => args.primary = Some(value != 0),
                    "twoHands" => args.two_hands = Some(value != 0),
                    _ => {}
                }
            }
            6 => {
                let Ok(id) = ContainerId::read(&mut reader).and_then(|_| reader.i32()) else {
                    return args;
                };
                if key == "item" {
                    args.item = Some(id);
                }
            }
            // `IsoPlayer`: `i16 id`, `u8 index`.
            8 => {
                if reader.i16().is_err() || reader.u8().is_err() {
                    return args;
                }
            }
            255 | 27 => {}
            28 => {
                if reader.take(4).is_err() {
                    return args;
                }
            }
            31 => {
                if reader.u8().is_err() {
                    return args;
                }
            }
            _ => return args,
        }
    }
    args
}

#[derive(Debug, Clone, PartialEq)]
pub struct NetTimedAction {
    pub id: i8,
    pub state: TransactionState,
    pub player: i16,
    /// Milliseconds; only on `Accept`.
    pub duration: Option<i64>,
    /// Only on `Request`.
    pub request: Option<TimedRequest>,
}

impl NetTimedAction {
    /// The server's `Accept`: the action may run for `duration` milliseconds.
    pub fn accept(id: i8, player: i16, duration: i64) -> Self {
        Self {
            id,
            state: TransactionState::Accept,
            player,
            duration: Some(duration),
            request: None,
        }
    }

    pub fn done(id: i8, player: i16) -> Self {
        Self {
            id,
            state: TransactionState::Done,
            player,
            duration: None,
            request: None,
        }
    }

    /// `Reject` cancels: the client releases the action.
    pub fn reject(id: i8, player: i16) -> Self {
        Self {
            id,
            state: TransactionState::Reject,
            player,
            duration: None,
            request: None,
        }
    }

    pub fn decode(payload: &[u8]) -> Result<Self, DecodeError> {
        let mut reader = Reader::new(payload);
        let id = reader.u8()? as i8;
        let state = TransactionState::from_byte(reader.u8()?)?;
        let player = reader.i16()?;
        let duration = (state == TransactionState::Accept)
            .then(|| reader.i64())
            .transpose()?;
        let request = if state == TransactionState::Request {
            // Java String.trim removes code points through U+0020.
            let trim = |s: String| s.trim_matches(|c| c <= ' ').to_owned();
            let kind = trim(reader.utf()?);
            let name = trim(reader.utf()?);
            let table = &payload[reader.consumed()..];
            // NetTimedAction.parse uses a signed byte for the argument
            // count including the class itself. Every table entry also
            // needs at least two type tags. Check before any action parser.
            let mut header = Reader::new(table);
            let count = header.i32()?;
            if !(0..i32::from(i8::MAX)).contains(&count)
                || count as usize > header.remaining() / 2
            {
                return Err(DecodeError::BadItem("timed action argument count"));
            }
            let health = HealthAction::for_kind(&kind)
                .map(|action| HealthArgs::read(action, table))
                .transpose()?;
            let (equip, wear_item) = match kind.as_str() {
                "ISEquipWeaponAction" | "ISUnequipAction" => (Some(read_item_args(table)), None),
                "ISWearClothing" => (None, read_item_args(table).item),
                _ => (None, None),
            };
            let mut args = ObjectArgs::default();
            read_object_args(&mut reader, &mut args, 0);
            Some(TimedRequest {
                kind,
                name,
                object: args.object,
                equip,
                wear_item,
                lock: args.lock,
                health,
                arguments: table.to_vec(),
            })
        } else {
            reader.finish()?;
            None
        };
        Ok(Self {
            id,
            state,
            player,
            duration,
            request,
        })
    }

    /// A reply the server sends. A `Request` is what a client sends; it is encoded
    /// with an empty argument table (the server never sends one).
    pub fn encode(&self) -> Vec<u8> {
        let mut out = vec![self.id as u8, self.state as u8];
        put_i16(&mut out, self.player);
        if let Some(duration) = self.duration {
            put_i64(&mut out, duration);
        }
        if let Some(request) = &self.request {
            put_utf(&mut out, &request.kind);
            put_utf(&mut out, &request.name);
            out.extend_from_slice(&0i32.to_be_bytes());
        }
        out
    }
}

#[derive(Default)]
struct ObjectArgs {
    object: Option<ObjectRef>,
    lock: Option<bool>,
}

/// Decode the first object reference and the top-level lock action flag.
fn read_object_args(reader: &mut Reader<'_>, args: &mut ObjectArgs, depth: u8) -> Option<()> {
    if depth >= 16 {
        return None;
    }
    let count = reader.i32().ok()?;
    for _ in 0..count.max(0) {
        let mut lock_key = false;
        for field in 0..2 {
            let kind = reader.u8().ok()?;
            match kind {
                0 | 20 => {
                    reader.i32().ok()?;
                }
                1 => {
                    let text = reader.utf().ok()?;
                    lock_key = depth == 0 && field == 0 && text == "lock";
                }
                2 => {
                    reader.f64().ok()?;
                }
                // The `PZNetKahluaTableImpl` type bytes (6f), not `wire-formats.md`'s:
                // -1 is "not saved" and 27 is null, neither with a payload.
                255 | 27 => {}
                3 => {
                    crate::classes::LuaTable::read(reader, u32::from(depth) + 1).ok()?;
                }
                4 => read_object_args(reader, args, depth + 1)?,
                5 | 31 => {
                    let value = reader.u8().ok()?;
                    if kind == 5 && lock_key {
                        args.lock = Some(value != 0);
                    }
                }
                7 => {
                    // `NetObject`: `objectType`, and for type 1 an index and a square.
                    let object_type = reader.u8().ok()?;
                    if object_type != 1 {
                        continue;
                    }
                    let found = ObjectRef {
                        index: reader.i16().ok()?,
                        x: reader.i32().ok()?,
                        y: reader.i32().ok()?,
                        z: reader.u8().ok()? as i8,
                    };
                    args.object.get_or_insert(found);
                }
                // `PlayerID`: `i16 id`, `u8 playerIndex`.
                8 => {
                    reader.i16().ok()?;
                    reader.u8().ok()?;
                }
                13 => {
                    reader.take(9).ok()?;
                }
                28 => {
                    reader.take(4).ok()?;
                }
                29 => {
                    reader.i64().ok()?;
                }
                30 => {
                    reader.i16().ok()?;
                }
                _ => return None,
            }
        }
    }
    Some(())
}

#[derive(Clone, Debug, PartialEq)]
pub enum Argument {
    Text(String),
    Number(f64),
    Bool(bool),
    Item(ContainerId, i32),
    Object(ObjectRef),
    Player(i16, u8),
    Container(ContainerId),
    Part(i16, String),
    BloodPart(u8),
    Vehicle(i16),
    Square(i32, i32, i8),
    Animal(i16),
    NestBox(i32),
    Corpse(i16, u8),
    CraftBench(i64, i16),
    Resource(i64, String),
    Table(Arguments),
    List(Vec<Argument>),
    Null,
}

pub type Arguments = Vec<(Argument, Argument)>;

impl Argument {
    pub fn named<'a>(args: &'a Arguments, key: &str) -> Option<&'a Self> {
        args.iter().rev().find_map(|(name, value)| match name {
            Self::Text(name) if name == key => Some(value),
            _ => None,
        })
    }

    pub fn number(&self) -> Option<f64> {
        match self {
            Self::Number(value) => Some(*value),
            _ => None,
        }
    }

    pub fn boolean(&self) -> Option<bool> {
        match self {
            Self::Bool(value) => Some(*value),
            _ => None,
        }
    }
}

pub fn arguments(bytes: &[u8]) -> Result<Arguments, DecodeError> {
    let mut reader = Reader::new(bytes);
    let table = read_arguments(&mut reader, 0)?;
    reader.finish()?;
    Ok(table)
}

fn read_arguments(r: &mut Reader<'_>, depth: u8) -> Result<Arguments, DecodeError> {
    let count = r.i32()?;
    if depth > 8 || !(0..=512).contains(&count) || count as usize > r.remaining() / 2 {
        return Err(DecodeError::BadItem("timed action arguments"));
    }
    (0..count)
        .map(|_| Ok((read_argument(r, depth)?, read_argument(r, depth)?)))
        .collect()
}

fn read_argument(r: &mut Reader<'_>, depth: u8) -> Result<Argument, DecodeError> {
    let tag = r.u8()?;
    read_typed_argument(r, depth, tag)
}

fn read_typed_argument(r: &mut Reader<'_>, depth: u8, tag: u8) -> Result<Argument, DecodeError> {
    if depth > 8 {
        return Err(DecodeError::BadItem("timed action argument depth"));
    }
    Ok(match tag {
        0 | 32 | 37 | 39 => Argument::Number(f64::from(r.i32()?)),
        1 | 14 | 18 | 22 | 25 => Argument::Text(r.utf()?),
        2 => Argument::Number(r.f64()?),
        3 => saved_argument(crate::classes::LuaValue::Table(
            crate::classes::LuaTable::read(r, u32::from(depth) + 1)?,
        )),
        4 => Argument::Table(read_arguments(r, depth + 1)?),
        5 => Argument::Bool(r.bool()?),
        6 => Argument::Item(ContainerId::read(r)?, r.i32()?),
        7 => read_net_object(r)?,
        8 => Argument::Player(r.i16()?, r.u8()?),
        9 => Argument::Container(ContainerId::read(r)?),
        11 | 24 => Argument::Part(r.i16()?, r.utf()?),
        12 => Argument::Vehicle(r.i16()?),
        13 => Argument::Square(r.i32()?, r.i32()?, r.u8()? as i8),
        15 => match r.i32()? {
            index @ 0..=17 => Argument::BloodPart(index as u8),
            _ => return Err(DecodeError::BadItem("invalid blood body part")),
        },
        16 => Argument::Corpse(r.i16()?, r.u8()?),
        17 => Argument::Animal(r.i16()?),
        20 => Argument::NestBox(r.i32()?),
        23 => match r.u8()? {
            // The fluid component is identified by the containing item or object.
            6 => Argument::Item(ContainerId::read(r)?, r.i32()?),
            7 => read_net_object(r)?,
            _ => return Err(DecodeError::BadItem("unsupported timed action fluid owner")),
        },
        26 => {
            let count = r.i32()?;
            if !(0..=512).contains(&count) {
                return Err(DecodeError::BadItem("timed action list length"));
            }
            let mut items = Vec::new();
            for _ in 0..count {
                let tag = r.u8()?;
                if tag == 255 {
                    break;
                }
                items.push(read_typed_argument(r, depth + 1, tag)?);
            }
            Argument::List(items)
        }
        27 | 255 => Argument::Null,
        28 => Argument::Number(f64::from(r.f32()?)),
        29 => Argument::Number(r.i64()? as f64),
        30 => Argument::Number(f64::from(r.i16()?)),
        31 => Argument::Number(f64::from(r.u8()? as i8)),
        19 => Argument::Resource(r.i64()?, r.utf()?),
        36 => Argument::CraftBench(r.i64()?, r.i16()?),
        _ => return Err(DecodeError::BadItem("unsupported timed action value")),
    })
}

fn read_net_object(r: &mut Reader<'_>) -> Result<Argument, DecodeError> {
    match r.u8()? {
        0 => Ok(Argument::Null),
        1 => Ok(Argument::Object(ObjectRef {
            index: r.i16()?,
            x: r.i32()?,
            y: r.i32()?,
            z: r.u8()? as i8,
        })),
        _ => Err(DecodeError::BadItem("unsupported timed action object")),
    }
}

fn saved_argument(value: crate::classes::LuaValue) -> Argument {
    use crate::classes::LuaValue;
    match value {
        LuaValue::Str(value) => Argument::Text(value),
        LuaValue::Num(value) => Argument::Number(value),
        LuaValue::Bool(value) => Argument::Bool(value),
        LuaValue::Table(value) => Argument::Table(
            value
                .0
                .into_iter()
                .map(|(key, value)| (saved_argument(key), saved_argument(value)))
                .collect(),
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stock_garment_action_has_a_typed_body_part() {
        let frame = hex(concat!(
            "0201000000104953526570616972436c6f7468696e670000000000060100096368617261637465",
            "7208000000010008636c6f7468696e67060700001ef220a1010004706172740f00000006010006",
            "66616272696306070000328bfef40100067468726561640607000047db92530100066e6565646c",
            "650607000051c1a2a4",
        ));
        let request = NetTimedAction::decode(&frame).unwrap().request.unwrap();
        assert_eq!(request.kind, "ISRepairClothing");
        let args = arguments(&request.arguments).unwrap();
        assert_eq!(Argument::named(&args, "part"), Some(&Argument::BloodPart(6)));
        assert!(matches!(Argument::named(&args, "needle"), Some(Argument::Item(_, 0x51c1a2a4))));
        for invalid in [-1_i32, 18, 256] {
            let mut table = request.arguments.clone();
            let at = table.windows(5).position(|w| w == [15, 0, 0, 0, 6]).unwrap() + 1;
            table[at..at + 4].copy_from_slice(&invalid.to_be_bytes());
            assert!(arguments(&table).is_err());
        }
    }

    #[test]
    fn stock_corpse_storage_and_retrieval_name_the_container() {
        let deposit = hex(concat!(
            "020100000019495344726f70436f72707365496e746f436f6e7461696e6572000000000002",
            "0100096368617261637465720800000001000f746172676574436f6e7461696e6572090400002a1e000024cc0000010000",
        ));
        let retrieve = hex(concat!(
            "030100000010495347726162436f727073654974656d000000000002",
            "010009636861726163746572080000000100046974656d060400002a1e000024cc000001000000000018",
        ));
        let container = ContainerId::ObjectContainer {
            x: 10782,
            y: 9420,
            z: 0,
            index: 1,
            container_index: 0,
        };
        let deposit = NetTimedAction::decode(&deposit).unwrap().request.unwrap();
        assert_eq!(deposit.kind, "ISDropCorpseIntoContainer");
        assert_eq!(
            Argument::named(&arguments(&deposit.arguments).unwrap(), "targetContainer"),
            Some(&Argument::Container(container.clone()))
        );
        let retrieve = NetTimedAction::decode(&retrieve).unwrap().request.unwrap();
        assert_eq!(retrieve.kind, "ISGrabCorpseItem");
        assert_eq!(
            Argument::named(&arguments(&retrieve.arguments).unwrap(), "item"),
            Some(&Argument::Item(container, 24))
        );
    }

    #[test]
    fn stock_corpse_window_throw_names_the_window_object() {
        let frame = hex(concat!(
            "02010000001a49535468726f77436f727073655468726f75676857696e646f77000000000002",
            "0100096368617261637465720800000001000677696e646f770701000300002a18000024d200",
        ));
        let request = NetTimedAction::decode(&frame).unwrap().request.unwrap();
        assert_eq!(request.kind, "ISThrowCorpseThroughWindow");
        let args = arguments(&request.arguments).unwrap();
        assert_eq!(
            Argument::named(&args, "window"),
            Some(&Argument::Object(ObjectRef {
                index: 3,
                x: 10776,
                y: 9426,
                z: 0,
            }))
        );
        assert_eq!(Argument::named(&args, "dir"), None);
    }

    #[test]
    fn stock_corpse_fence_throw_names_the_edge_object_and_direction() {
        let frame = hex(concat!(
            "02010000001649535468726f77436f727073654f76657246656e6365000000000003",
            "0100096368617261637465720800000001000566656e63650701000100002a17000024dd00",
            "0100036469722000000004",
        ));
        let request = NetTimedAction::decode(&frame).unwrap().request.unwrap();
        assert_eq!(request.kind, "ISThrowCorpseOverFence");
        let args = arguments(&request.arguments).unwrap();
        assert_eq!(
            Argument::named(&args, "fence"),
            Some(&Argument::Object(ObjectRef {
                index: 1,
                x: 10775,
                y: 9437,
                z: 0,
            }))
        );
        assert_eq!(Argument::named(&args, "dir"), Some(&Argument::Number(4.0)));
    }

    #[test]
    fn stock_ground_corpse_grab_and_release_arguments() {
        let grab = hex(concat!(
            "010100000012495347726162436f72707365416374696f6e000000000002",
            "0100096368617261637465720800000001000a636f72707365426f647910000104",
        ));
        let release = hex(concat!(
            "020100000012495344726f70436f72707365416374696f6e000000000002",
            "0100096368617261637465720800000001000c7461726765745371756172651b",
        ));
        let grab = NetTimedAction::decode(&grab).unwrap().request.unwrap();
        let release = NetTimedAction::decode(&release).unwrap().request.unwrap();
        assert_eq!(grab.kind, "ISGrabCorpseAction");
        assert_eq!(release.kind, "ISDropCorpseAction");
        let grab = arguments(&grab.arguments).unwrap();
        let release = arguments(&release.arguments).unwrap();
        assert_eq!(
            Argument::named(&grab, "corpseBody"),
            Some(&Argument::Corpse(1, crate::lifecycle::DEAD_BODY_TYPE))
        );
        assert_eq!(
            Argument::named(&release, "targetSquare"),
            Some(&Argument::Null)
        );
    }

    #[test]
    fn stock_vehicle_door_request_reads_vehicle_before_part_name() {
        let frame = hex(concat!(
            "01010000001149534f70656e56656869636c65446f6f72000000000003010009636861726163746572",
            "0800000001000776656869636c650c000c010004706172740b000c000d446f6f7246726f6e744c656674"
        ));
        let request = NetTimedAction::decode(&frame).unwrap().request.unwrap();
        assert_eq!(request.kind, "ISOpenVehicleDoor");
        let args = arguments(&request.arguments).unwrap();
        assert_eq!(
            Argument::named(&args, "character"),
            Some(&Argument::Player(0, 0))
        );
        assert_eq!(
            Argument::named(&args, "vehicle"),
            Some(&Argument::Vehicle(12))
        );
        assert_eq!(
            Argument::named(&args, "part"),
            Some(&Argument::Part(12, "DoorFrontLeft".into()))
        );
    }

    #[test]
    fn timed_plain_lua_tables_keep_fields_after_their_save_type_tags() {
        let mut bytes = vec![0, 0, 0, 2, 1, 0, 4, b'h', b'i', b'n', b't', 3];
        crate::classes::LuaTable(vec![(
            crate::classes::LuaValue::Str("shown".into()),
            crate::classes::LuaValue::Bool(true),
        )])
        .write(&mut bytes);
        bytes.extend([1, 0, 4, b'h', b'o', b'o', b'k', 7, 0]);
        let args = arguments(&bytes).unwrap();
        assert_eq!(Argument::named(&args, "hook"), Some(&Argument::Null));
        assert_eq!(
            Argument::named(&args, "hint"),
            Some(&Argument::Table(vec![(
                Argument::Text("shown".into()),
                Argument::Bool(true)
            )]))
        );
    }

    fn hex(value: &str) -> Vec<u8> {
        (0..value.len())
            .step_by(2)
            .map(|at| u8::from_str_radix(&value[at..at + 2], 16).unwrap())
            .collect()
    }

    /// The request the stock client sent for "Open window" at (10744, 9412, 0),
    /// captured by the logging proxy (round 9): id 1, `Request`, player 0, type
    /// `ISOpenCloseWindow`, no name, `{character = <player 0>, object = <(10744,
    /// 9412, 0) object 3>}`.
    const OPEN_WINDOW: &str = "01010000\
        0011\
        49534f70656e436c6f736557696e646f77\
        0000\
        00000002\
        01000963686172616374657208000000\
        0100066f626a656374\
        07010003000029f8000024c400";

    #[test]
    fn the_clients_open_window_request_decodes_to_the_window_it_names() {
        let packet = NetTimedAction::decode(&hex(OPEN_WINDOW)).unwrap();
        assert_eq!(packet.id, 1);
        assert_eq!(packet.state, TransactionState::Request);
        assert_eq!(packet.player, 0);
        let request = packet.request.unwrap();
        assert_eq!(request.kind, "ISOpenCloseWindow");
        assert_eq!(request.name, "");
        assert_eq!(
            request.object,
            Some(ObjectRef {
                index: 3,
                x: 10_744,
                y: 9_412,
                z: 0
            })
        );
    }

    #[test]
    fn the_duration_is_the_declared_get_duration_times_twenty_milliseconds() {
        // `ISOpenCloseWindow:getDuration()` is 1 and `ISOpenCloseDoor:getDuration()` is 0.
        assert_eq!(duration_ms("ISOpenCloseWindow"), DURATION_UNIT_MS);
        assert_eq!(duration_ms("ISOpenCloseWindow"), 20);
        assert_eq!(duration_ms("ISRadioAction"), 600);
        assert_eq!(duration_ms("ISRestAction"), 200_000);
        assert_eq!(duration_ms("ISOpenCloseDoor"), 0);
        assert_eq!(duration_ms("ISWaitWhileGettingUp"), -1);
        assert_eq!(duration_ms("ISSitOnGround"), -1);
        assert_eq!(duration_ms(""), 0);
    }

    /// A request body with one table entry whose value is `value` (type byte first),
    /// followed by the `object` entry the reader should still find.
    fn request_with(value: &[u8]) -> Vec<u8> {
        let mut out = vec![1, 1, 0, 0];
        for text in ["ISSomething", ""] {
            out.extend_from_slice(&(text.len() as i16).to_be_bytes());
            out.extend_from_slice(text.as_bytes());
        }
        out.extend_from_slice(&2i32.to_be_bytes());
        out.extend_from_slice(&[1, 0, 1, 97]);
        out.extend_from_slice(value);
        out.extend_from_slice(&[1, 0, 6]);
        out.extend_from_slice(b"object");
        out.extend_from_slice(&[7, 1, 0, 3, 0, 0, 0, 10, 0, 0, 0, 20, 0]);
        out
    }

    #[test]
    fn every_value_type_the_6f_table_gives_a_size_to_is_stepped_over_correctly() {
        let found = Some(ObjectRef {
            index: 3,
            x: 10,
            y: 20,
            z: 0,
        });
        let cases = [
            (
                "integer (0): four bytes, a string in wire-formats.md",
                vec![0, 0, 0, 0, 9],
            ),
            ("string (1)", vec![1, 0, 2, 104, 105]),
            ("double (2)", [&[2][..], &1.5f64.to_be_bytes()].concat()),
            ("boolean (5)", vec![5, 1]),
            ("null (27)", vec![27]),
            ("not saved (-1)", vec![255]),
            ("float (28)", vec![28, 0, 0, 0, 0]),
            ("long (29)", vec![29, 0, 0, 0, 0, 0, 0, 0, 1]),
            ("short (30)", vec![30, 0, 1]),
            ("byte (31)", vec![31, 1]),
            ("player (8): id and index", vec![8, 0, 1, 0]),
            ("nest box (20): signed i32 index", vec![20, 0, 0, 0, 3]),
            // A nested table (3) holding one string entry, then the object after it.
            (
                "nested table (3)",
                vec![3, 0, 0, 0, 1, 0, 0, 1, 107, 0, 0, 1, 118],
            ),
        ];
        for (what, value) in cases {
            let packet = NetTimedAction::decode(&request_with(&value)).unwrap();
            assert_eq!(packet.request.unwrap().object, found, "{what}");
        }
    }

    #[test]
    fn a_nested_table_can_hold_the_object() {
        // {a = {object = <object>}}: the object is found inside a type-4 table.
        let mut bytes = vec![1, 1, 0, 0, 0, 1, 120, 0, 0];
        bytes.extend_from_slice(&1i32.to_be_bytes());
        bytes.extend_from_slice(&[1, 0, 1, 97]);
        bytes.extend_from_slice(&[4, 0, 0, 0, 1, 1, 0, 6]);
        bytes.extend_from_slice(b"object");
        bytes.extend_from_slice(&[7, 1, 0, 9, 0, 0, 0, 5, 0, 0, 0, 6, 0]);
        let request = NetTimedAction::decode(&bytes).unwrap().request.unwrap();
        assert_eq!(
            request.object,
            Some(ObjectRef {
                index: 9,
                x: 5,
                y: 6,
                z: 0
            })
        );
    }

    #[test]
    fn stock_nest_box_is_distinct_from_a_generic_numeric_argument() {
        let bytes = [
            0, 0, 0, 1, 1, 0, 7, b'n', b'e', b's', b't', b'b', b'o', b'x', 20, 0, 0, 0, 3,
        ];
        let table = arguments(&bytes).unwrap();
        assert_eq!(
            Argument::named(&table, "nestbox"),
            Some(&Argument::NestBox(3))
        );
        assert_eq!(
            Argument::named(&table, "nestbox").and_then(Argument::number),
            None
        );
        assert!(arguments(&bytes[..bytes.len() - 1]).is_err());
        let mut negative = bytes;
        negative[15..].copy_from_slice(&(-1_i32).to_be_bytes());
        assert_eq!(
            Argument::named(&arguments(&negative).unwrap(), "nestbox"),
            Some(&Argument::NestBox(-1))
        );
    }

    #[test]
    fn accept_carries_a_duration_and_done_and_reject_carry_nothing_more() {
        let accept = NetTimedAction::accept(1, 0, 500).encode();
        // id, state, player, then an i64 of milliseconds.
        assert_eq!(accept.len(), 1 + 1 + 2 + 8);
        assert_eq!(accept[1], 2, "Accept");
        assert_eq!(&accept[4..], 500i64.to_be_bytes());
        assert_eq!(NetTimedAction::done(1, 0).encode(), [1, 3, 0, 0]);
        assert_eq!(NetTimedAction::reject(7, 2).encode(), [7, 0, 0, 2]);
        for packet in [
            NetTimedAction::accept(1, 0, 500),
            NetTimedAction::done(1, 0),
            NetTimedAction::reject(7, 2),
        ] {
            assert_eq!(NetTimedAction::decode(&packet.encode()).unwrap(), packet);
        }
    }

    #[test]
    fn a_request_with_an_argument_type_it_does_not_know_has_no_object_but_still_decodes() {
        let mut bytes = hex(OPEN_WINDOW);
        // Replace the first value's type (8, a player) with one nobody knows.
        let at = bytes.windows(9).position(|w| w == b"character").unwrap() + 9;
        bytes[at] = 99;
        let packet = NetTimedAction::decode(&bytes).unwrap();
        assert_eq!(packet.request.unwrap().object, None);
    }

    #[test]
    fn constructor_count_includes_class_and_checks_minimum_tag_bytes() {
        let mut bytes = hex(OPEN_WINDOW);
        let table = bytes.windows(9).position(|w| w == b"character").unwrap() - 7;
        bytes.truncate(table);
        bytes.extend(126i32.to_be_bytes());
        for key in 0i32..126 {
            bytes.push(0);
            bytes.extend(key.to_be_bytes());
            bytes.extend([5, 1]);
        }
        assert!(NetTimedAction::decode(&bytes).is_ok());
        for count in [-1, 127, 255, i32::MAX] {
            bytes[table..table + 4].copy_from_slice(&count.to_be_bytes());
            assert!(NetTimedAction::decode(&bytes).is_err());
        }
        bytes[table..table + 4].copy_from_slice(&2i32.to_be_bytes());
        bytes.truncate(table + 7);
        assert!(NetTimedAction::decode(&bytes).is_err());
    }

    #[test]
    fn a_truncated_request_is_an_error_not_a_panic() {
        let bytes = hex(OPEN_WINDOW);
        for cut in [0, 1, 3, 6, 12] {
            assert!(NetTimedAction::decode(&bytes[..cut]).is_err(), "cut {cut}");
        }
        // Trailing bytes after a Done are refused.
        assert!(NetTimedAction::decode(&[1, 3, 0, 0, 9]).is_err());
    }

    /// An equip request the stock client sent (round 10): item `0x11b4b3fd` in the main hand,
    /// `maxTimeInit` 50, not two-handed.
    const EQUIP: &str = "01010000001349534571756970576561706f6e416374696f6e000000000006010009636861726163746572080000000100046974656d0607000011b4b3fd01000b6d617854696d65496e69740240490000000000000100077072696d617279050101000874776f48616e6473050001000c616c776179735475726e4f6e1b";

    #[test]
    fn an_equip_request_names_the_item_the_hand_and_the_duration() {
        let packet = NetTimedAction::decode(&hex(EQUIP)).unwrap();
        let request = packet.request.unwrap();
        assert_eq!(request.kind, "ISEquipWeaponAction");
        let equip = request.equip.unwrap();
        assert_eq!(equip.item, Some(0x11b4_b3fd));
        assert_eq!(equip.duration_ms, Some(1_000), "50 ticks of 20 ms");
        assert_eq!(equip.primary, Some(true));
        assert_eq!(equip.two_hands, Some(false));
    }

    #[test]
    fn a_wear_request_reads_the_item_after_its_container_id() {
        let mut bytes = vec![1, 1, 0, 0];
        put_utf(&mut bytes, "ISWearClothing");
        put_utf(&mut bytes, "");
        bytes.extend_from_slice(&1i32.to_be_bytes());
        bytes.push(1); // string key
        put_utf(&mut bytes, "item");
        bytes.push(6); // InventoryItem reference
        bytes.extend_from_slice(
            &ContainerId::InventoryContainer {
                player: 0,
                world_item_id: 4_000_001,
            }
            .encode(),
        );
        bytes.extend_from_slice(&4_000_002i32.to_be_bytes());
        let request = NetTimedAction::decode(&bytes).unwrap().request.unwrap();
        assert_eq!(request.wear_item, Some(4_000_002));
        assert!(request.equip.is_none());
        assert_eq!(duration_ms(&request.kind), 1_000);
    }
}
