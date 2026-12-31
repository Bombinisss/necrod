//! `ConnectionDetails.write` — the `RequestData` body the server sends before
//! the client leaves the connect screen.
//!
//! Row numbers in the comments are the rows of the table in
//! `docs/request-data-payloads.md` ("Connection details"). The nested blocks
//! cite `docs/codec-spec.csv`.

use crate::services::RoleWire;
use crate::writer::{put_f32, put_i32, put_utf};

/// World version (`IsoWorld.getWorldVersion`) the blocks are written for.
use crate::WORLD_VERSION;

/// What a server has to say about itself in `ConnectionDetails`.
///
/// Everything not listed here is a fixed "fresh world" value chosen in
/// [`ConnectionDetailsBody::encode`].
#[derive(Debug, Clone, PartialEq)]
pub struct ConnectionDetailsBody {
    pub reset_id: i32,
    pub max_players: i32,
    pub role_name: String,
    pub role_description: String,
    pub game_map: String,
    pub start: (i32, i32, i32),
    pub poisonous_berry: String,
    pub poisonous_mushroom: String,
    /// `WorldDictionary.saveDataForClient`, already framed (row 23); see
    /// [`crate::world_dictionary`].
    pub world_dictionary: Vec<u8>,
}

impl ConnectionDetailsBody {
    pub fn encode(&self) -> Vec<u8> {
        self.encode_with_public_options(&[])
    }

    pub fn encode_with_public_options(&self, public_options: &[(&str, &str)]) -> Vec<u8> {
        self.encode_with_options(public_options, &[])
    }

    pub fn encode_with_options(
        &self,
        public_options: &[(&str, &str)],
        sandbox_options: &[(&str, &str)],
    ) -> Vec<u8> {
        self.encode_with_role(
            public_options,
            sandbox_options,
            RoleWire {
                name: &self.role_name,
                description: &self.role_description,
                colour: [1.0; 4],
                position: 0,
                capabilities: &[],
                read_only: false,
            },
        )
    }

    pub fn encode_with_role(
        &self,
        public_options: &[(&str, &str)],
        sandbox_options: &[(&str, &str)],
        role: RoleWire<'_>,
    ) -> Vec<u8> {
        self.encode_with_global_objects(public_options, sandbox_options, role, &[0])
    }

    pub fn encode_with_global_objects(
        &self,
        public_options: &[(&str, &str)],
        sandbox_options: &[(&str, &str)],
        role: RoleWire<'_>,
        global_objects: &[u8],
    ) -> Vec<u8> {
        self.encode_with_global_objects_and_mods(public_options,sandbox_options,role,global_objects,&[])
    }

    pub fn encode_with_global_objects_and_mods(
        &self, public_options: &[(&str,&str)], sandbox_options: &[(&str,&str)],
        role: RoleWire<'_>, global_objects: &[u8], mods: &[String],
    ) -> Vec<u8> {
        self.encode_with_season(public_options, sandbox_options, role, global_objects, mods, &ErosionSeason::default(), [144, 0, 0, 0], crate::join::GameClock::START)
    }

    pub fn encode_with_season(
        &self, public_options: &[(&str,&str)], sandbox_options: &[(&str,&str)],
        role: RoleWire<'_>, global_objects: &[u8], mods: &[String], season: &ErosionSeason,
        erosion_time: [i32; 4], clock: crate::join::GameClock,
    ) -> Vec<u8> {
        self.encode_with_season_and_preset(
            public_options, sandbox_options, role, global_objects, mods, season,
            erosion_time, clock, "",
        )
    }

    pub fn encode_with_season_and_preset(
        &self, public_options: &[(&str, &str)], sandbox_options: &[(&str, &str)],
        role: RoleWire<'_>, global_objects: &[u8], mods: &[String], season: &ErosionSeason,
        erosion_time: [i32; 4], clock: crate::join::GameClock, preset: &str,
    ) -> Vec<u8> {
        let mut out = Vec::with_capacity(1024);

        // 1  isCoopHost
        out.push(0);
        // 2  maxPlayers
        put_i32(&mut out, self.max_players);
        // 3  hasHostSteamId — false on a direct-IP, no-Steam server, so rows 4
        //    (hostSteamId) and 5 (serverName) are both absent.
        out.push(0);
        // 6  playerCount = connection.playerIds[0] / 4
        out.push(0);
        // 7  role block
        role.write(&mut out);
        // 8  gameMap
        put_utf(&mut out, &self.game_map);
        // 9-10  workshop items — Steam only, absent.
        // Local/no-Steam mod IDs; Workshop download metadata is absent.
        put_i32(&mut out, mods.len() as i32);
        for id in mods {
            put_utf(&mut out,id);
            put_utf(&mut out,"");
            put_utf(&mut out,id);
        }
        // 14  startX, startY, startZ
        put_i32(&mut out, self.start.0);
        put_i32(&mut out, self.start.1);
        put_i32(&mut out, self.start.2);
        // 15-16  serverOptionCount, then each public option's UTF name and value.
        put_i32(&mut out, public_options.len() as i32);
        for (name, value) in public_options {
            put_utf(&mut out, name);
            put_utf(&mut out, value);
        }
        // 17  SandboxOptions.save
        write_sandbox_options(&mut out, sandbox_options, preset);
        // 18  GameTime
        encode_game_time(&mut out, clock);
        // 19  ErosionConfig.save
        encode_erosion_config(&mut out, season, erosion_time);
        // 20  SGlobalObjects.saveInitialStateForClient.
        out.extend_from_slice(global_objects);
        // 21  GameServer.resetId is latched at startup, separately from
        // the public ResetID that can be changed by reloadoptions.
        put_i32(&mut out, self.reset_id);
        // 22  poisonousBerry, poisonousMushroom
        put_utf(&mut out, &self.poisonous_berry);
        put_utf(&mut out, &self.poisonous_mushroom);
        // 23  WorldDictionary.saveDataForClient
        out.extend_from_slice(&self.world_dictionary);

        out
    }
}

/// `SandboxOptions.save` (`codec-spec.csv`, codec `SandboxOptions`, 10 rows).
///
/// Rows 1-4 are the bytes `S A N D`, row 5 is `253`, row 6 is the block
/// version `6`, row 7 is the option count and rows 8-9 are `UTF name`,
/// `UTF value` per option. Row 10 is a **single** `UTF` preset name written
/// once after the loop, not per option.
pub fn write_sandbox_options(out: &mut Vec<u8>, options: &[(&str, &str)], preset: &str) {
    out.extend_from_slice(b"SAND"); // 1-4
    put_i32(out, WORLD_VERSION); // 5
    put_i32(out, 6); // 6
    put_i32(out, options.len() as i32); // 7 option count
    for (name, value) in options {
        put_utf(out, name);
        put_utf(out, value);
    }
    put_utf(out, preset); // 10 preset
}

/// `GameTime` in a `ConnectionDetails` body.
///
/// `docs/save-formats.md` distinguishes the stream variant (magic, version,
/// core options, helicopter fields, climate block) from the `ByteBuffer`
/// variant that carries only the time state, rows 3-13 of its table. The
/// berry/mushroom strings travel separately as row 22, so this is the
/// `ByteBuffer` variant.
fn encode_game_time(out: &mut Vec<u8>, mut clock: crate::join::GameClock) {
    // Preserve the bootstrap's zero population target. Time must be the
    // current world date before ErosionMain starts loading the first grid.
    clock.target_zombies = 0;
    clock.encode_into(out, None);
}

/// Raw ErosionConfig.Season values. Each peer applies Sandbox Temperature once.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ErosionSeason {
    pub latitude: i32,
    pub maximum: i32,
    pub minimum: i32,
    pub difference: i32,
    pub lag: i32,
    pub noon: f32,
    pub seeds: [i32; 3],
    pub rain: [f32; 12],
}

impl Default for ErosionSeason {
    fn default() -> Self {
        Self {
            latitude: 38,
            maximum: 25,
            minimum: 0,
            difference: 7,
            lag: 31,
            noon: 12.5,
            seeds: [64, 128, 255],
            rain: [0.39, 0.35, 0.39, 0.40, 0.35, 0.37, 0.29, 0.26, 0.23, 0.23, 0.30, 0.32],
        }
    }
}

/// `ErosionConfig.save` (`codec-spec.csv`, 37 rows): 12 seeds, 4 time ints,
/// 5 season ints, `f32 noon`, 3 season seeds, 12 monthly `f32`.
fn encode_erosion_config(out: &mut Vec<u8>, season: &ErosionSeason, time: [i32; 4]) {
    // 1-12  seeds.seedMain/Moisture/Minerals/Kudzu x3 in ErosionConfig.Seeds order.
    for seed in [16, 32, 64, 96, 128, 144, 196, 255, 0, 200, 125, 50] {
        put_i32(out, seed);
    }
    // 13-16  time.tickunit, ticks, eticks, epoch.
    for value in time {
        put_i32(out, value);
    }
    // 17-21  season.lat, tempMax, tempMin, tempDiff, seasonLag
    for value in [season.latitude, season.maximum, season.minimum, season.difference, season.lag] {
        put_i32(out, value);
    }
    // 22  season.noon
    put_f32(out, season.noon);
    // 23-25  season.seedA/B/C
    for seed in season.seeds {
        put_i32(out, seed);
    }
    // 26-37  season.jan .. season.dec
    for rain in season.rain {
        put_f32(out, rain);
    }
}

#[cfg(test)]
mod mod_list_tests {
    use super::*;
    #[test]
    fn bootstrap_clock_has_the_saved_date_before_chunk_loading() {
        let clock = crate::join::GameClock {
            nights_survived: 12,
            day: 21,
            month: 11,
            year: 1994,
            last_time_of_day: 23.75,
            time_of_day: 23.8,
            ..crate::join::GameClock::START
        };
        let mut wire = Vec::new();
        encode_game_time(&mut wire, clock);
        assert_eq!(wire.len(), 45);
        assert_eq!(wire[4..12], [12_i32, 0].map(i32::to_be_bytes).concat());
        assert_eq!(wire[12..20], [23.75_f32, 23.8].map(f32::to_be_bytes).concat());
        assert_eq!(wire[20..32], [21_i32, 11, 1994].map(i32::to_be_bytes).concat());
    }

    #[test]
    fn login_erosion_writes_raw_season_in_stock_order() {
        let season = ErosionSeason {
            latitude: 45,
            maximum: 30,
            minimum: -12,
            difference: 11,
            lag: 5,
            noon: 11.75,
            seeds: [5, 99, 201],
            ..ErosionSeason::default()
        };
        let mut wire = Vec::new();
        encode_erosion_config(&mut wire, &season, [72, 9, 2, 1]);
        assert_eq!(wire.len(), 37 * 4);
        let mut seeds = wire.chunks_exact(4).map(|w| i32::from_be_bytes(w.try_into().unwrap()));
        for value in [16, 32, 64, 96, 128, 144, 196, 255, 0, 200, 125, 50] {
            assert_eq!(seeds.next(), Some(value));
        }
        assert_eq!(seeds.take(4).collect::<Vec<_>>(), [72, 9, 2, 1]);
        let mut words = wire[16 * 4..].chunks_exact(4).map(|w| i32::from_be_bytes(w.try_into().unwrap()));
        for value in [45, 30, -12, 11, 5, 11.75_f32.to_bits() as i32, 5, 99, 201] {
            assert_eq!(words.next(), Some(value));
        }
        for rain in season.rain {
            assert_eq!(words.next(), Some(rain.to_bits() as i32));
        }
    }

    #[test]
    fn advertised_local_mods_precede_spawn_coordinates() {
        let details=ConnectionDetailsBody { reset_id:0,max_players:32,role_name:"user".into(),role_description:String::new(),game_map:"Muldraugh, KY".into(),start:(1,2,0),poisonous_berry:String::new(),poisonous_mushroom:String::new(),world_dictionary:vec![] };
        let role=RoleWire { name:"user",description:"",colour:[1.0;4],position:0,capabilities:&[],read_only:false };
        let mut role_bytes=Vec::new(); role.write(&mut role_bytes);
        let offset=7+role_bytes.len()+2+details.game_map.len();
        let mods=vec!["ZombieBuddy".to_owned(),"NecrodMovementPacing".to_owned()];
        let bytes=details.encode_with_global_objects_and_mods(&[],&[],role,&[0],&mods);
        let mut reader=crate::Reader::new(&bytes[offset..]);
        assert_eq!(reader.i32().unwrap(),2);
        for id in mods {
            assert_eq!(reader.utf().unwrap(),id);
            assert_eq!(reader.utf().unwrap(),"");
            assert_eq!(reader.utf().unwrap(),id);
        }
        assert_eq!((reader.i32().unwrap(),reader.i32().unwrap(),reader.i32().unwrap()),(1,2,0));
    }
}
