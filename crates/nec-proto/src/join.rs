//! The packets that take the client from the loading screen into the world:
//! `LoginQueueDone`, `TimeSync`, `ConnectedPlayer`, `ServerMap`, `SyncClock`,
//! `ClimateManagerPacket` and `MetaData`. See `docs/M3-JOIN-HANDSHAKE.md`.

use crate::classes::ItemVisual;
use crate::lifecycle::SafetyState;
use crate::writer::{put_f32, put_f64, put_i16, put_i32, put_i64, put_utf};
use crate::DecodeError;

/// `LoginQueueDone` is declared as a `LongField`; the client ignores the value
/// but the eight bytes must be there.
pub fn encode_login_queue_done() -> [u8; 8] {
    [0; 8]
}

/// `TimeSync`: `i64 clientTime`, `i64 serverTime`, both nanoseconds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TimeSync {
    pub client_time: i64,
    pub server_time: i64,
}

impl TimeSync {
    pub fn decode(payload: &[u8]) -> Result<Self, DecodeError> {
        let read = |at: usize| -> Result<i64, DecodeError> {
            let bytes = payload.get(at..at + 8).ok_or(DecodeError::UnexpectedEnd)?;
            Ok(i64::from_be_bytes(bytes.try_into().expect("8 bytes")))
        };
        Ok(Self {
            client_time: read(0)?,
            server_time: read(8)?,
        })
    }

    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(16);
        put_i64(&mut out, self.client_time);
        put_i64(&mut out, self.server_time);
        out
    }
}

/// `GameTime` as the packet form carries it (`GameTime.netSave`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct GameClock {
    pub multiplier: f32,
    pub nights_survived: i32,
    pub target_zombies: i32,
    pub last_time_of_day: f32,
    pub time_of_day: f32,
    pub day: i32,
    pub month: i32,
    pub year: i32,
}

impl GameClock {
    /// A fresh world: 9 July 1993 at 09:00, as the reference server starts.
    pub const START: Self = Self {
        multiplier: 1.0,
        nights_survived: 0,
        target_zombies: 750,
        last_time_of_day: 9.0,
        time_of_day: 9.0,
        day: 8,
        month: 6,
        year: 1993,
    };

    /// `table` is the optional Lua table of `GameTime` (`dynamicRadio`,
    /// `lastWipe`), already serialised; `None` sends the one-byte "absent" flag.
    pub(crate) fn encode_into(&self, out: &mut Vec<u8>, table: Option<&[u8]>) {
        put_f32(out, self.multiplier);
        put_i32(out, self.nights_survived);
        put_i32(out, self.target_zombies);
        put_f32(out, self.last_time_of_day);
        put_f32(out, self.time_of_day);
        put_i32(out, self.day);
        put_i32(out, self.month);
        put_i32(out, self.year);
        put_f32(out, 0.0);
        put_f32(out, 0.0);
        put_i32(out, 0);
        match table {
            Some(table) => {
                out.push(1);
                out.extend_from_slice(table);
            }
            None => out.push(0),
        }
    }
}

/// PlayerCheats.save writes an EnumSet in CheatType declaration order.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct PlayerCheats(pub [bool; 25]);

impl PlayerCheats {
    pub fn write(&self, out: &mut Vec<u8>) {
        put_i32(out, self.0.iter().filter(|&&set| set).count() as i32);
        for (ordinal, &set) in self.0.iter().enumerate() {
            if set {
                out.push(ordinal as u8);
            }
        }
    }
}

/// The local player as `ConnectedPlayer` (7) describes it in its `-1` form.
#[derive(Debug, Clone, PartialEq)]
pub struct ConnectedPlayer {
    pub player_index: u8,
    pub online_id: i16,
    pub clock: GameClock,
    /// Serialised `GameTime` table; `None` is the smallest conformant choice.
    pub clock_table: Option<Vec<u8>>,
    pub bare_hands_id: i32,
    pub position: (f32, f32, f32),
    pub username: String,
    pub safety: SafetyState,
    pub role_name: String,
    pub role_description: String,
    pub role_colour: [f32; 4],
    pub role_position: i32,
    pub role_capabilities: Vec<u8>,
    pub role_read_only: bool,
    pub cheats: PlayerCheats,
    pub extra_info_flags: PlayerCheats,
    pub tag_prefix: String,
    pub tag_colour: [f32; 3],
    pub hours_survived: f64,
    pub zombie_kills: i32,
    pub display_name: String,
    pub speak_colour: [f32; 3],
    pub show_tag: bool,
    pub faction_pvp: bool,
    pub auto_drink: bool,
}

impl ConnectedPlayer {
    /// A player with the unprivileged `user` role and no tags.
    pub fn new(
        player_index: u8,
        online_id: i16,
        position: (f32, f32, f32),
        username: &str,
    ) -> Self {
        Self {
            player_index,
            online_id,
            clock: GameClock::START,
            clock_table: None,
            bare_hands_id: 0,
            position,
            username: username.to_owned(),
            safety: SafetyState::default(),
            role_name: "user".to_owned(),
            role_description: "Have no capabilities.".to_owned(),
            role_colour: [0.9, 0.9, 0.9, 1.0],
            role_position: 2000,
            role_capabilities: Vec::new(),
            role_read_only: true,
            cheats: PlayerCheats::default(),
            extra_info_flags: PlayerCheats::default(),
            tag_prefix: String::new(),
            tag_colour: [1.0, 1.0, 1.0],
            display_name: username.to_owned(),
            speak_colour: [0.9, 0.9, 0.9],
            hours_survived: 0.0,
            zombie_kills: 0,
            show_tag: true,
            faction_pvp: false,
            auto_drink: true,
        }
    }

    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(160);
        // `-1` marks "this is you"; `ConnectedPacket.parse` only calls
        // `setOnlineID` on this branch.
        put_i16(&mut out, -1);
        out.push(self.player_index);
        put_i16(&mut out, self.online_id);
        self.clock
            .encode_into(&mut out, self.clock_table.as_deref());
        self.encode_identity(&mut out);
        self.encode_details(&mut out, None, &[]);
        out
    }

    /// The non-Steam, remote form of `ConnectedPlayer`. The client constructs
    /// the remote character from the descriptor, human visual and worn visuals.
    pub fn encode_remote(
        &self,
        descriptor: &[u8],
        human_visual: &[u8],
        item_visuals: &[ItemVisual],
    ) -> Vec<u8> {
        self.encode_remote_with_attachments(
            descriptor, human_visual, item_visuals, &[], &crate::health::Condition::default(),
        )
    }

    pub fn encode_remote_with_attachments(
        &self,
        descriptor: &[u8],
        human_visual: &[u8],
        item_visuals: &[ItemVisual],
        attachments: &[(String, String, i32)],
        condition: &crate::health::Condition,
    ) -> Vec<u8> {
        let mut out = Vec::with_capacity(160 + descriptor.len() + human_visual.len());
        put_i16(&mut out, self.online_id);
        self.encode_identity(&mut out);
        out.extend_from_slice(descriptor);
        out.extend_from_slice(human_visual);
        let count = i16::try_from(item_visuals.len()).expect("ItemVisuals count fits in i16");
        put_i16(&mut out, count);
        for visual in item_visuals {
            visual.write(&mut out);
        }
        self.encode_details(&mut out, Some(condition), attachments);
        out
    }

    fn encode_identity(&self, out: &mut Vec<u8>) {
        put_i32(out, self.bare_hands_id);
        put_f32(out, self.position.0);
        put_f32(out, self.position.1);
        put_f32(out, self.position.2);
        put_utf(out, &self.username);
    }

    fn encode_details(
        &self,
        out: &mut Vec<u8>,
        remote: Option<&crate::health::Condition>,
        attachments: &[(String, String, i32)],
    ) {
        self.safety.write(out);
        self.cheats.write(out);
        // Role.
        crate::services::RoleWire {
            name: &self.role_name,
            description: &self.role_description,
            colour: self.role_colour,
            position: self.role_position,
            capabilities: &self.role_capabilities,
            read_only: self.role_read_only,
        }
        .write(out);
        // Only remote players carry XP between extraInfoFlags and tagPrefix.
        self.extra_info_flags.write(out);
        if let Some(condition) = remote {
            condition.write_xp(out);
        }
        put_utf(out, &self.tag_prefix);
        for component in self.tag_colour {
            put_f32(out, component);
        }
        put_f64(out, self.hours_survived);
        put_i32(out, self.zombie_kills);
        put_utf(out, &self.display_name);
        for component in self.speak_colour {
            put_f32(out, component);
        }
        out.push(u8::from(self.show_tag));
        out.push(u8::from(self.faction_pvp));
        out.push(u8::from(self.auto_drink));
        put_i32(out, attachments.len() as i32);
        for (location, full_type, item_id) in attachments {
            put_utf(out, location);
            put_utf(out, full_type);
            put_i32(out, *item_id);
        }
        // Sneak, strength, fitness levels.
        put_i32(out, 0);
        put_i32(out, 0);
        put_i32(out, 0);
    }
}

/// Number of booleans in `ServerMap` for a chunk grid width: one per 64-square
/// server cell across the area the client keeps loaded.
pub fn server_map_width(chunk_grid_width: u8) -> usize {
    let squares = (i32::from(chunk_grid_width) - 1) * 8;
    let mut width = squares / 64;
    if squares % 64 != 0 {
        width += 1;
    }
    (width + 1).max(1) as usize
}

/// North-west 64-square server cell represented by a stock ClientServerMap.
pub fn server_map_origin(center: (i32, i32), chunk_grid_width: u8) -> (i32, i32) {
    let radius = i32::from(chunk_grid_width) / 2;
    let cell = |coordinate: i32| (coordinate.div_euclid(8) - radius).div_euclid(8);
    (cell(center.0), cell(center.1))
}

/// `ServerMap` (39): `i8 playerIndex`, `i32 centerX`, `i32 centerY`,
/// `i8 chunkGridWidth`, then `width * width` booleans and a counted list of corrupt chunks.
pub fn encode_server_map(
    player_index: u8,
    center: (i32, i32),
    chunk_grid_width: u8,
    loaded: bool,
) -> Vec<u8> {
    encode_server_map_cells(player_index, center, chunk_grid_width, |_, _| loaded, [])
}

pub fn encode_server_map_cells(
    player_index: u8,
    center: (i32, i32),
    chunk_grid_width: u8,
    mut is_loaded: impl FnMut(i32, i32) -> bool,
    corrupt: impl IntoIterator<Item = (i32, i32)>,
) -> Vec<u8> {
    let width = server_map_width(chunk_grid_width);
    let mut out = Vec::with_capacity(14 + width * width);
    out.push(player_index);
    put_i32(&mut out, center.0);
    put_i32(&mut out, center.1);
    out.push(chunk_grid_width);
    let origin = server_map_origin(center, chunk_grid_width);
    for y in origin.1..origin.1 + width as i32 {
        for x in origin.0..origin.0 + width as i32 {
            out.push(u8::from(is_loaded(x, y)));
        }
    }
    // ClientServerMap only lists corrupt chunks within the current view.
    let count_at = out.len();
    put_i32(&mut out, 0);
    let mut count = 0i32;
    for (wx, wy) in corrupt {
        let x = wx.div_euclid(8) - origin.0;
        let y = wy.div_euclid(8) - origin.1;
        if (0..width as i32).contains(&x) && (0..width as i32).contains(&y) {
            put_i32(&mut out, (wx << 16).wrapping_add(wy));
            count += 1;
        }
    }
    out[count_at..count_at + 4].copy_from_slice(&count.to_be_bytes());
    out
}

/// `SyncClock` (106): `u8 fastForward`, `f32 timeOfDay`, `i32 nightsSurvived`.
pub fn encode_sync_clock(fast_forward: bool, time_of_day: f32, nights_survived: i32) -> Vec<u8> {
    let mut out = Vec::with_capacity(9);
    out.push(u8::from(fast_forward));
    put_f32(&mut out, time_of_day);
    put_i32(&mut out, nights_survived);
    out
}

/// Body of `ClimateManagerPacket` `type 0` (149 bytes) from the capture: a mild
/// clear day with an idle weather period. Layout: `u8 type`, 13 climate floats,
/// 2 colour blocks of 8 floats, 1 boolean, 6 floats, 1 boolean, 1 float,
/// 1 boolean, then the weather period (`false`, one byte).
const CLIMATE_FULL: [u8; 149] = [
    0x00, 0x3d, 0x1b, 0x8e, 0xf7, 0x3e, 0xb3, 0x47, 0x8e, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x00, 0x41, 0xb2, 0x43, 0x48, 0x00, 0x00, 0x00, 0x00, 0x3c, 0xea, 0xd5, 0x5f, 0xbe, 0xb1, 0xd2,
    0x84, 0x3d, 0x6a, 0xd5, 0x5f, 0x3f, 0x5b, 0xc7, 0x37, 0x42, 0xa5, 0x8f, 0x4c, 0x3f, 0x5b, 0xc7,
    0x37, 0x3f, 0x06, 0x44, 0x58, 0x3e, 0x22, 0x21, 0xda, 0x3e, 0x82, 0x12, 0xd8, 0x3e, 0x7f, 0x5f,
    0xc4, 0x3e, 0x9d, 0xd3, 0x7a, 0x3f, 0x14, 0xd8, 0x59, 0x3f, 0x28, 0xe5, 0x85, 0x3f, 0x30, 0xad,
    0xde, 0x3f, 0x3e, 0x3d, 0x3f, 0x3f, 0x66, 0x66, 0x66, 0x3f, 0x66, 0x66, 0x66, 0x3f, 0x73, 0x33,
    0x33, 0x3f, 0x80, 0x00, 0x00, 0x3f, 0x66, 0x66, 0x66, 0x3f, 0x66, 0x66, 0x66, 0x3f, 0x73, 0x33,
    0x33, 0x3f, 0x80, 0x00, 0x00, 0x00, 0x3e, 0xd1, 0x47, 0xe6, 0x00, 0x00, 0x00, 0x00, 0x3e, 0xd1,
    0xfe, 0x32, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x3c, 0xea, 0xd5, 0x5f, 0x00, 0x3e,
    0x4c, 0xcc, 0xcd, 0x00, 0x00,
];

/// `ClimateManagerPacket` (191) `type 0`: the full climate state.
pub fn encode_climate_full() -> Vec<u8> {
    CLIMATE_FULL.to_vec()
}

/// `MetaData` (110) with nothing in it: safehouse, non-PvP zone, faction and
/// designation-zone counts, all zero.
pub fn encode_meta_data_empty() -> Vec<u8> {
    vec![0; 16]
}

/// The chat setup the client needs before `ConnectedPlayer`: without it
/// `ChatManager.serverChat` is null (the welcome message throws) and the chat
/// window fails on every frame. Replayed from the capture, in its order: one
/// `InitPlayerChat` (two tab titles), five `PlayerJoinChat` each followed by an
/// `AddChatTab`, then `PlayerConnectedToChat`. The `PlayerJoinChat` bodies hold
/// per-channel chat settings that are not decoded here.
pub fn chat_setup() -> Vec<(crate::PacketType, Vec<u8>)> {
    use crate::PacketType::{AddChatTab, InitPlayerChat, PlayerConnectedToChat, PlayerJoinChat};
    const INIT: &str = "00020001001a55495f636861745f61646d696e5f7461625f7469746c655f69640000001955495f636861745f6d61696e5f7461625f7469746c655f6964";
    const JOINS: [&str; 5] = [
        "0000000600000000000301013f3333333f3333333f3333333f80000000084469616c6f67756501000101000100000101bf80000000",
        "000000080000000000050101000000003f0080813f8000003f80000000084469616c6f67756501000001000000000001bf80000000",
        "0000000200000000000101013f8000003f8000003f8000003f80000000084469616c6f6775650101010100010101010141f000000141700000",
        "0000000300000000000201013f8000003e4ccccd3e4ccccd3f80000000084469616c6f677565010000000000010101014270000001bf800000",
        "0000000000000000000001013f8000003f25a5a6000000003f80000000084469616c6f67756501000001010100010101bf80000000",
    ];
    let mut packets = vec![(InitPlayerChat, from_hex(INIT))];
    for join in JOINS {
        packets.push((PlayerJoinChat, from_hex(join)));
        packets.push((AddChatTab, vec![0, 0]));
    }
    packets.push((PlayerConnectedToChat, Vec::new()));
    packets
}

fn from_hex(text: &str) -> Vec<u8> {
    let digits: Vec<u8> = text.bytes().filter(|byte| *byte != b' ').collect();
    digits
        .chunks(2)
        .map(|pair| u8::from_str_radix(std::str::from_utf8(pair).expect("ascii"), 16).expect("hex"))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hex(text: &str) -> Vec<u8> {
        (0..text.len())
            .step_by(2)
            .map(|at| u8::from_str_radix(&text[at..at + 2], 16).unwrap())
            .collect()
    }

    /// Reference frame 1032 with a synthetic three-byte username (405 bytes after the id).
    const CAPTURED_CONNECTED_PLAYER: &str = "ffff0000003f80000000000000000002ee41100000411000000000000800000006000007c9000000000000000000000000010000000200000c64796e616d6963526164696f0200000001013ff000000000000002000000060000046e616d650000244175746f6d6174656420456d657267656e63792042726f6164636173742053797374656d000004667265710140f7f9800000000000000863617465676f7279000009456d657267656e63790000047575696400000b454d52472d37313139383400000872656769737465720301000014616972436f756e7465724d756c7469706c696572013ff00000000000000000086c617374576970650141dabe266d4000005f80272246271e0046129e0000000000000341646101010000000000000000000475736572001548617665206e6f206361706162696c69746965732e3f6666663f6666663f6666663f800000000007d00101010000003f8000003f8000003f80000000000000000000000000000000034164613f3dbdbe3f31b1b23f5dddde01000100000000000000000000000000000000";

    #[test]
    fn connected_player_updates_only_the_two_flag_fields_in_the_42_22_capture() {
        let mut captured = hex(CAPTURED_CONNECTED_PLAYER);
        assert_eq!(captured.len(), 405);
        // Original role begins at 290. Its trailing extra-info byte is at 342.
        assert_eq!(captured[342], 0);
        captured.splice(342..343, [0; 4]);
        captured.splice(290..290, [0; 4]);
        let mut player = ConnectedPlayer::new(0, 0, (10_695.5, 9_383.5, 0.0), "Ada");
        // Values the capture happens to carry.
        // Bytes 5.. are the 45-byte GameTime head, then the 209-byte table.
        player.clock_table = Some(captured[50..50 + 209].to_vec());
        player.bare_hands_id = 0x5f80_2722;
        player.role_capabilities = vec![1];
        player.speak_colour = [
            f32::from_bits(0x3f3d_bdbe),
            f32::from_bits(0x3f31_b1b2),
            f32::from_bits(0x3f5d_ddde),
        ];
        player.auto_drink = true;
        let encoded = player.encode();
        let at = encoded.iter().zip(&captured).position(|(a, b)| a != b);
        assert_eq!(
            (at, encoded.len()),
            (None, captured.len()),
            "first differing byte"
        );
        assert_eq!(encoded, captured);
    }

    #[test]
    fn minimal_connected_player_starts_with_the_local_marker() {
        let body = ConnectedPlayer::new(0, 7, (10_745.0, 9_412.0, 0.0), "Ada").encode();
        assert_eq!(&body[..2], &[0xff, 0xff], "the -1 form");
        assert_eq!(&body[2..5], &[0, 0, 7], "playerIndex 0, onlineId 7");
        // The capture's 405 bytes, minus its 209-byte GameTime table and its one capability.
        assert_eq!(body.len(), 405 - 209 - 1 + 7); // two counts replace one byte
    }

    #[test]
    fn remote_connected_player_has_counted_visuals_and_xp_before_the_tag() {
        let mut player = ConnectedPlayer::new(0, 291, (1.0, 2.0, 3.0), "remote");
        player.bare_hands_id = 0x1234_5678;
        player.tag_prefix = "survivor".to_owned();
        player.hours_survived = 47.625;
        player.zombie_kills = 271;
        player.cheats.0[15] = true;
        player.cheats.0[0] = true;
        player.extra_info_flags.0[1] = true;
        let descriptor = crate::default_survivor_desc("Alex", "Green");
        let human_visual = crate::player::default_human_visual();
        let shirt = ItemVisual {
            full_type: "Base.Tshirt".to_owned(),
            tint: Some([1, 2, 3]),
            ..ItemVisual::default()
        };
        let body = player.encode_remote(&descriptor, &human_visual, std::slice::from_ref(&shirt));
        let mut read = crate::Reader::new(&body);
        assert_eq!(read.i16().unwrap(), 291);
        assert_eq!(read.i32().unwrap(), 0x1234_5678);
        assert_eq!(read.f32().unwrap(), 1.0);
        assert_eq!(read.f32().unwrap(), 2.0);
        assert_eq!(read.f32().unwrap(), 3.0);
        assert_eq!(read.utf().unwrap(), "remote");
        assert_eq!(read.take(descriptor.len()).unwrap(), descriptor);
        assert_eq!(read.take(human_visual.len()).unwrap(), human_visual);
        assert_eq!(read.i16().unwrap(), 1);
        assert_eq!(ItemVisual::read(&mut read).unwrap(), shirt);
        let local = player.encode();
        // The local form uses a five-byte header and the 45-byte default
        // GameTime block. The remote form inserts XP in the shared details.
        let local_details = 5 + 45 + 4 + 12 + 2 + player.username.len();
        let details = read.consumed();
        read.take(10).unwrap(); // Safety
        assert_eq!(read.i32().unwrap(), 2);
        assert_eq!(read.take(2).unwrap(), &[0, 15]);
        assert_eq!(read.utf().unwrap(), player.role_name);
        assert_eq!(read.utf().unwrap(), player.role_description);
        read.take(4 * 4 + 4).unwrap(); // Role color and position
        let capabilities = read.u8().unwrap();
        read.take(usize::from(capabilities)).unwrap();
        read.bool().unwrap(); // Role isReadOnly
        assert_eq!(read.i32().unwrap(), 1); // extraInfoFlags
        assert_eq!(read.u8().unwrap(), 1);
        let xp = read.consumed();
        assert_eq!(
            &body[details..xp],
            &local[local_details..local_details + xp - details]
        );
        assert_eq!(read.i32().unwrap(), 0); // traits
        assert_eq!(read.f32().unwrap(), 0.0); // total XP
        for _ in 0..5 {
            assert_eq!(read.i32().unwrap(), 0); // level, last level, and three map sizes
        }
        let tag = read.consumed();
        assert_eq!(read.utf().unwrap(), "survivor");
        for component in player.tag_colour {
            assert_eq!(read.f32().unwrap(), component);
        }
        assert_eq!(read.f64().unwrap(), 47.625);
        assert_eq!(read.i32().unwrap(), 271);
        assert_eq!(&body[tag..], &local[local_details + xp - details..]);
    }

    #[test]
    fn server_map_has_the_documented_boolean_count() {
        // Grid width 19 -> 16 booleans plus the required count.
        assert_eq!(server_map_width(19), 4);
        let body = encode_server_map(0, (10_695, 9_383), 19, false);
        assert_eq!(body.len(), 30);
        assert_eq!(
            body,
            hex("00000029c7000024a7130000000000000000000000000000000000000000")
        );
        // Grid width 21 (the client default): 160 squares -> 3 + 1 = 4 as well.
        assert_eq!(server_map_width(21), 4);
        assert_eq!(server_map_width(13), 3);
        // Stock 42.23.0, 20261217-210030-stock-4223-join, frames 690 and 1129.
        assert_eq!(encode_server_map(0, (10770, 10271), 13, false),
            hex("0000002a120000281f0d00000000000000000000000000"));
        assert_eq!(encode_server_map(0, (10770, 10271), 13, true),
            hex("0000002a120000281f0d01010101010101010100000000"));
    }

    #[test]
    fn sync_clock_matches_the_capture() {
        assert_eq!(
            encode_sync_clock(false, f32::from_bits(0x4110_02b8), 0),
            hex("00411002b800000000")
        );
    }

    #[test]
    fn climate_body_is_the_captured_149_bytes() {
        let captured = "003d1b8ef73eb3478e000000000000000041b24348000000003cead55fbeb1d2843d6ad55f3f5bc73742a58f4c3f5bc7373f0644583e2221da3e8212d83e7f5fc43e9dd37a3f14d8593f28e5853f30adde3f3e3d3f3f6666663f6666663f7333333f8000003f6666663f6666663f7333333f800000003ed147e6000000003ed1fe3200000000000000003cead55f003e4ccccd0000";
        assert_eq!(encode_climate_full(), hex(captured));
        assert_eq!(
            encode_climate_full().len(),
            1 + 13 * 4 + 2 * 32 + 1 + 6 * 4 + 1 + 4 + 1 + 1
        );
    }

    #[test]
    fn time_sync_round_trips_and_echoes_the_client_time() {
        let request = TimeSync::decode(&hex("0000143fd0dd4e500000000000000000")).unwrap();
        assert_eq!(request.client_time, 0x143f_d0dd_4e50);
        let reply = TimeSync {
            server_time: 0x143f_d10c_0420,
            ..request
        };
        assert_eq!(reply.encode(), hex("0000143fd0dd4e500000143fd10c0420"));
        assert!(TimeSync::decode(&[0; 15]).is_err());
    }

    #[test]
    fn chat_setup_matches_the_captured_packet_sizes() {
        let sizes: Vec<(u16, usize)> = chat_setup()
            .iter()
            .map(|(kind, body)| (kind.id(), body.len()))
            .collect();
        assert_eq!(
            sizes,
            [
                (269, 61),
                (270, 53),
                (275, 2),
                (270, 53),
                (275, 2),
                (270, 57),
                (275, 2),
                (270, 57),
                (275, 2),
                (270, 53),
                (275, 2),
                (277, 0),
            ]
        );
    }

    #[test]
    fn login_queue_done_is_eight_zero_bytes() {
        assert_eq!(encode_login_queue_done(), [0; 8]);
    }

    #[test]
    fn meta_data_with_no_entries_is_four_zero_counts() {
        assert_eq!(encode_meta_data_empty(), vec![0; 16]);
    }
}
