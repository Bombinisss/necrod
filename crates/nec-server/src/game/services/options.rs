use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::path::{Path, PathBuf};

use nec_proto::services::{put_i32, put_utf, Reader};
use nec_proto::PacketType;

use super::{Game, Target};

mod commands;

// The public field is an integer. The separate per-connection startup
// byte is not the character's online ID or a count of admitted players.
const MAX_PLAYERS: i32 = 1_000;

// DoubleConfigOption.getValueAsString uses Java's decimal notation for
// the bounded server options, switching to scientific below 0.001.
fn decimal_string(number: f64) -> String {
    if number != 0.0 && number.abs() < 0.001 {
        let value = format!("{number:E}");
        if !value.contains('.') {
            return value.replace('E', ".0E");
        }
        return value;
    }
    format!("{number:?}")
}

const BOOLS: &[(&str, bool)] = &[
    ("SteamScoreboard", false),
    ("SteamVAC", true),
    ("UPnP", true),
    ("War", false),
    ("VoiceEnable", true),
    ("Voice3D", true),
    ("DoLuaChecksum", true),
    ("DenyLoginOnOverloadedServer", true),
    ("PerkLogs", true),
    ("BackupsOnStart", true),
    ("BackupsOnVersionChange", true),
    ("Open", true),
    ("Public", false),
    ("AllowNonAsciiUsername", false),
    ("LoginQueueEnabled", false),
    ("SwitchZombiesOwnershipEachUpdate", false),
    ("AnnounceDeath", false),
    ("AnnounceAnimalDeath", false),
    ("BanKickGlobalSound", true),
    ("DisableScoreboard", false),
    ("HideAdminsInPlayerList", false),
    ("DisplayUserName", true),
    ("ShowFirstAndLastName", false),
    ("MouseOverToSeeDisplayName", true),
    ("HidePlayersBehindYou", true),
    ("SneakModeHideFromOtherPlayers", true),
    ("ShowSafety", true),
    ("ShowCoordinates", false),
    ("TrashDeleteAll", false),
    ("RemovePlayerCorpsesOnCorpseRemoval", false),
    ("UsernameDisguises", false),
    ("HideDisguisedUserName", false),
    ("DropOffWhiteListAfterDeath", false),
    ("PlayerRespawnWithSelf", false),
    ("AllowCoop", true),
    ("UltraSpeedDoesnotAffectToAnimals", false),
    ("PlayerRespawnWithOther", false),
    ("PVP", true),
    ("SafetySystem", true),
    ("Faction", true),
    ("GlobalChat", true),
    ("PlayerSafehouse", false),
    ("AdminSafehouse", false),
    ("SafehouseAllowTrepass", true),
    ("SafehouseAllowLoot", true),
    ("SafehousePreventsLootRespawn", true),
    ("SafehouseAllowFire", true),
    ("NoFire", false),
    ("SafehouseDisableDisguises", true),
    ("PlayerBumpPlayer", false),
    ("KnockedDownAllowed", false),
    ("PVPMeleeWhileHitReaction", false),
    ("UsePhysicsHitReaction", false),
    ("AllowDestructionBySledgehammer", true),
    ("SledgehammerOnlyInSafehouse", false),
    ("DisableBurntTowing", false),
    ("DisableTrailerTowing", false),
    ("DisableVehicleTowing", false),
    ("DisableRadioStaff", false),
    ("DisableRadioAdmin", true),
    ("DisableRadioGM", true),
    ("DisableRadioOverseer", false),
    ("DisableRadioModerator", false),
    ("DisableRadioInvisible", true),
    ("SafehouseAllowRespawn", false),
    ("SafehouseAllowNonResidential", false),
    ("DisableSafehouseWhenOwnerConnected", false),
    ("PVPLogToolChat", true),
    ("PVPLogToolFile", true),
    ("PauseEmpty", true),
    ("SleepAllowed", false),
    ("SleepNeeded", false),
];
const INTS: &[(&str, i32, i32, i32)] = &[
    ("MultiplayerStatisticsPeriod", 1, 0, 10),
    ("MaxPacketsPerSecond", 300, 100, 1000),
    ("BackupsCount", 5, 1, 300),
    ("BackupsPeriod", 0, 0, 1500),
    ("MaxPlayers", 32, 1, MAX_PLAYERS),
    ("LoginQueueConnectTimeout", 60, 20, 1200),
    ("PingLimit", 0, 0, i32::MAX),
    ("SaveWorldEveryMinutes", 0, 0, i32::MAX),
    // Stock publishes this separately from the sandbox value used at chunk load.
    ("BloodSplatLifespanDays", 0, 0, 365),
    ("MaxAccountsPerUser", 0, 0, i32::MAX),
    ("MapRemotePlayerVisibility", 1, 1, 4),
    ("AntiCheatChecksum", 2, 1, 4),
    ("AntiCheatHit", 2, 1, 4),
    ("AntiCheatNoClip", 4, 1, 4),
    ("AntiCheatPacketException", 4, 1, 4),
    ("AntiCheatPacketRate", 3, 1, 4),
    ("AntiCheatPlayer", 2, 1, 4),
    ("AntiCheatSafeHouse", 2, 1, 4),
    ("AntiCheatSafety", 2, 1, 4),
    ("AntiCheatSpeed", 2, 1, 4),
    ("AntiCheatXP", 2, 1, 4),
    ("WarDuration", 3600, 60, i32::MAX),
    ("WarSafehouseHitPoints", 3, 0, i32::MAX),
    ("WarStartDelay", 600, 60, i32::MAX),
    ("AntiCheatPermission", 2, 1, 4),
    ("FactionDaySurvivedToCreate", 0, 0, i32::MAX),
    ("FactionPlayersRequiredForTag", 1, 1, i32::MAX),
    ("SafehouseDaySurvivedToClaim", 0, 0, i32::MAX),
    ("SafeHouseRemovalTime", 144, 0, i32::MAX),
    ("MaxSafezoneSize", 20_000, 0, i32::MAX),
    ("BadWordPolicy", 3, 1, 4),
    ("SafetyToggleTimer", 2, 0, 3600),
    ("SafetyCooldownTimer", 3, 0, 3600),
    ("SafetyDisconnectDelay", 60, 0, 60),
    ("ChatMessageCharacterLimit", 200, 64, 1024),
    ("ChatMessageSlowModeTime", 3, 1, 30),
    ("ItemNumbersLimitPerContainer", 0, 0, 9000),
];

#[derive(Clone)]
pub(super) struct Options {
    values: BTreeMap<String, String>,
    pub path: Option<PathBuf>,
    startup_reset: i32,
    pub rcon_port: u16,
    pub rcon_password: String,
    pub rcon_address: std::net::IpAddr,
    movement_bytes_per_second: f64,
    pub words: Words,
}

impl Default for Options {
    fn default() -> Self {
        let mut values: BTreeMap<_, _> = BOOLS
            .iter()
            .map(|&(name, value)| (name.to_owned(), value.to_string()))
            .collect();
        values.extend(
            INTS.iter()
                .map(|&(name, value, _, _)| (name.to_owned(), value.to_string())),
        );
        values.insert("ChatStreams".to_owned(), "s,r,a,w,y,sh,f,all".to_owned());
        values.insert("ClientCommandFilter".to_owned(),
            "-vehicle.*;+vehicle.damageWindow;+vehicle.fixPart;+vehicle.installPart;+vehicle.uninstallPart".to_owned());
        values.insert("ClientActionLogs".to_owned(),
            "ISEnterVehicle;ISExitVehicle;ISTakeEngineParts;".to_owned());
        values.insert("BadWordReplacement".to_owned(), "[HIDDEN]".to_owned());
        values.insert("FastForwardMultiplier".to_owned(), "40.0".to_owned());
        values.insert("VoiceMinDistance".to_owned(), "10.0".to_owned());
        values.insert("VoiceMaxDistance".to_owned(), "100.0".to_owned());
        values.insert("SpeedLimit".to_owned(), "70.0".to_owned());
        values.insert("PVPMeleeDamageModifier".to_owned(), "30.0".to_owned());
        values.insert("PVPFirearmDamageModifier".to_owned(), "50.0".to_owned());
        values.insert("CarEngineAttractionModifier".to_owned(), "0.5".to_owned());
        values.insert("SpawnPoint".to_owned(), "0,0,0".to_owned());
        values.insert("SpawnItems".to_owned(), String::new());
        values.insert("PublicName".to_owned(), "My PZ Server".to_owned());
        values.insert("PublicDescription".to_owned(), String::new());
        values.insert("Map".to_owned(), crate::DEFAULT_GAME_MAP.to_owned());
        values.insert("Mods".to_owned(), String::new());
        values.insert("WorkshopItems".to_owned(), String::new());
        // ConnectedPacket displays the public stock greeting once per local join.
        values.insert("ServerWelcomeMessage".to_owned(), "Welcome to Project Zomboid Multiplayer! <LINE> <LINE> To interact with the Chat panel: press Tab, T, or Enter. <LINE> <LINE> The Tab key will change the target stream of the message. <LINE> <LINE> Global Streams: /all <LINE> Local Streams: /say, /yell <LINE> Special Steams: /whisper, /safehouse, /faction. <LINE> <LINE> Press the Up arrow to cycle through your message history. Click the Gear icon to customize chat. <LINE> <LINE> Happy surviving!".to_owned());
        Self {
            values,
            path: None,
            startup_reset: 0,
            rcon_port: 0,
            rcon_password: String::new(),
            rcon_address: std::net::Ipv4Addr::LOCALHOST.into(),
            movement_bytes_per_second: 0.0,
            words: Words::default(),
        }
    }
}

impl Options {
    pub(super) fn flag(&self, name: &str) -> bool {
        self.values.get(name).is_some_and(|v| v == "true")
    }
    pub(super) fn int(&self, name: &str) -> i32 {
        self.values
            .get(name)
            .and_then(|v| v.parse().ok())
            .unwrap_or(0)
    }
    pub(super) fn value(&self, name: &str) -> &str {
        self.values.get(name).map_or("", String::as_str)
    }
    pub(super) fn set(&mut self, name: &str, value: String) {
        self.values.insert(name.to_owned(), value);
    }
    pub(super) fn pairs(&self) -> Vec<(&str, &str)> {
        self.values
            .iter()
            .map(|(k, v)| (k.as_str(), v.as_str()))
            .collect()
    }

    pub(super) fn parse(ini: &str, path: Option<&Path>, media: Option<&Path>) -> io::Result<Self> {
        let mut result = Self {
            path: path.map(Path::to_owned),
            ..Self::default()
        };
        let mut bad_file = None;
        let mut good_file = None;
        for line in ini.lines().map(str::trim) {
            if line.is_empty() || line.starts_with(['#', ';']) {
                continue;
            }
            let (name, value) = line
                .split_once('=')
                .ok_or_else(|| invalid("missing '=' in ServerOptions.ini"))?;
            let (name, value) = (name.trim(), value.trim());
            let bad = || invalid(&format!("invalid {name} option"));
            if BOOLS.iter().any(|(k, _)| name == *k) {
                if !matches!(value.to_ascii_lowercase().as_str(), "true" | "false") {
                    return Err(bad());
                }
                result.set(name, value.to_ascii_lowercase());
                continue;
            }
            if let Some((_, _, min, max)) = INTS.iter().find(|(k, ..)| name == *k) {
                let number: i32 = value.parse().map_err(|_| bad())?;
                if !(*min..=*max).contains(&number) {
                    return Err(bad());
                }
                result.set(name, number.to_string());
                continue;
            }
            match name {
                "RCONPort" => result.rcon_port = value.parse().map_err(|_| bad())?,
                "RCONPassword" if value.len() <= 256 && !value.chars().any(char::is_control) => {
                    result.rcon_password = value.to_owned()
                }
                "RCONPassword" => return Err(bad()),
                "RCONBind" => result.rcon_address = value.parse().map_err(|_| bad())?,
                "UploadMbps" => {
                    result.movement_bytes_per_second =
                        crate::movement_egress::bytes_per_second(value.parse().map_err(|_| bad())?)
                            .ok_or_else(bad)?;
                }
                "CarEngineAttractionModifier" => {
                    let number: f64 = value.parse().map_err(|_| bad())?;
                    if !(0.0..=10.0).contains(&number) {
                        return Err(bad());
                    }
                    result.set(name, decimal_string(number));
                }
                "VoiceMinDistance" | "VoiceMaxDistance" => {
                    let distance = value.parse::<f64>().map_err(|_| bad())?;
                    if !(0.0..=100000.0).contains(&distance) {
                        return Err(bad());
                    }
                    result.set(name, decimal_string(distance));
                }
                "SpeedLimit" => {
                    let number: f64 = value.parse().map_err(|_| bad())?;
                    if !(10.0..=150.0).contains(&number) {
                        return Err(bad());
                    }
                    result.set(name, decimal_string(number));
                }
                "FastForwardMultiplier" => {
                    let number: f64 = value.parse().map_err(|_| bad())?;
                    if !(1.0..=100.0).contains(&number) {
                        return Err(bad());
                    }
                    result.set(name, decimal_string(number));
                }
                "ChatStreams" => {
                    if value.split(',').map(str::trim).any(|entry| {
                        !matches!(entry, "" | "s" | "r" | "a" | "w" | "y" | "sh" | "f" | "all")
                    }) {
                        return Err(bad());
                    }
                    result.set(name, value.to_owned());
                }
                "BadWordListFile" => bad_file = (!value.is_empty()).then_some(value),
                "GoodWordListFile" => good_file = (!value.is_empty()).then_some(value),
                "ResetID" => {
                    let reset = value.parse::<i32>().map_err(|_| bad())?;
                    if reset < 0 { return Err(bad()); }
                    result.set(name, reset.to_string());
                }
                "Seed"
                | "ServerPlayerID"
                | "BadWordReplacement"
                | "ServerWelcomeMessage"
                | "PublicName"
                | "PublicDescription" => {
                    if value.len() > 4096 || value.chars().any(char::is_control) {
                        return Err(bad());
                    }
                    result.set(name, value.to_owned());
                }
                "PVPMeleeDamageModifier" | "PVPFirearmDamageModifier" => {
                    let number: f64 = value.parse().map_err(|_| bad())?;
                    if !(0.0..=500.0).contains(&number) {
                        return Err(bad());
                    }
                    result.set(name, decimal_string(number));
                }
                name if include_str!("public_options.txt")
                    .lines()
                    .any(|public| public == name) =>
                {
                    if value.len() > 4096 || value.chars().any(char::is_control) {
                        return Err(bad());
                    }
                    result.set(name, value.to_owned());
                }
                _ => {}
            }
        }
        result.words = Words::load(media, path.and_then(Path::parent), bad_file, good_file)?;
        Ok(result)
    }
}

fn invalid(message: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

#[derive(Clone, Default)]
pub(super) struct Words {
    bad: BTreeSet<String>,
    good: BTreeSet<String>,
    contains: BTreeSet<String>,
    replace: BTreeMap<char, char>,
}

impl Words {
    fn load(
        media: Option<&Path>,
        directory: Option<&Path>,
        bad: Option<&str>,
        good: Option<&str>,
    ) -> io::Result<Self> {
        let mut result = Self::default();
        let entries = |text: String| -> BTreeSet<String> {
            text.lines()
                .map(str::trim)
                .filter(|v| !v.is_empty() && !v.starts_with('#'))
                .map(str::to_lowercase)
                .collect()
        };
        if let Some(media) = media {
            let root = media.join("profanity");
            if let Ok(list) = std::fs::read_to_string(root.join("replacements.txt")) {
                for (left, right) in list.lines().filter_map(|line| line.split_once('=')) {
                    if let (Some(left), Some(right)) = (left.chars().next(), right.chars().next()) {
                        result.replace.insert(left, right);
                    }
                }
            }
            for culture in ["EN", "GER", "CHIN"] {
                if let Ok(list) = std::fs::read_to_string(
                    root.join("locales")
                        .join(format!("blacklist_{culture}.txt")),
                ) {
                    result.bad.extend(entries(list));
                }
                if let Ok(list) = std::fs::read_to_string(
                    root.join("locales")
                        .join(format!("blacklist_contains_{culture}.txt")),
                ) {
                    result.contains.extend(entries(list));
                }
                if let Ok(list) = std::fs::read_to_string(
                    root.join("locales")
                        .join(format!("whitelist_{culture}.txt")),
                ) {
                    result.good.extend(entries(list));
                }
            }
        }
        let read = |name: &str| {
            std::fs::read_to_string(directory.unwrap_or(Path::new(".")).join(name)).map(entries)
        };
        if let Some(bad) = bad {
            result.bad.extend(read(bad)?);
        }
        if let Some(good) = good {
            result.good.extend(read(good)?);
        }
        Ok(result)
    }

    pub(super) fn filter(&self, text: &str, replacement: &str) -> (String, bool) {
        let mut out = String::new();
        let mut found = false;
        for (index, token) in text.split_whitespace().enumerate() {
            if index != 0 {
                out.push(' ');
            }
            let key: String = token
                .to_lowercase()
                .chars()
                .map(|c| self.replace.get(&c).copied().unwrap_or(c))
                .filter(|c| c.is_alphanumeric())
                .collect();
            if !self.good.contains(&key)
                && (self.bad.contains(&key) || self.contains.iter().any(|word| key.contains(word)))
            {
                found = true;
                out.push_str(replacement);
            } else {
                out.push_str(token);
            }
        }
        (out, found)
    }
}

impl Game {
    pub(in crate::game) fn sledgehammer_enabled(&self) -> bool {
        self.services.options.flag("AllowDestructionBySledgehammer")
    }

    pub(crate) fn replacement_spawn(&self, id: i16, slot: u8, region: &str) -> Option<(i32, i32, i32)> {
        let [digit] = region.strip_prefix("WithPlayer")?.as_bytes() else { return None };
        let index = digit.checked_sub(b'1')?;
        if index >= 4 { return None; }
        let player = self.local_player(id, index)?;
        let square = if index == slot {
            if !self.can_respawn(player, slot) || !self.services.options.flag("PlayerRespawnWithSelf") {
                return None;
            }
            *self.death_squares.get(&player)?
        } else {
            if !self.services.options.flag("PlayerRespawnWithOther") { return None; }
            let &(x,y,z) = self.positions.get(&player)?;
            (x as i32, y as i32, z as i32)
        };
        (square.0 != 0 || square.1 != 0).then_some(square)
    }

    pub(crate) fn configured_spawn(&self) -> Option<(i32, i32, i32)> {
        let mut parts = self.services.options.value("SpawnPoint").split(',');
        let mut coordinate = || parts.next()?.trim().parse::<i32>().ok();
        let point = (coordinate()?, coordinate()?, coordinate()?);
        (parts.next().is_none() && (point.0 != 0 || point.1 != 0)).then_some(point)
    }

    pub(in crate::game) fn spawn_items(&self) -> &str {
        self.services.options.value("SpawnItems")
    }

    pub(in crate::game) fn sledgehammer_safehouse_only(&self) -> bool {
        self.services.options.flag("SledgehammerOnlyInSafehouse")
    }

    pub(in crate::game) fn towing_enabled_for(&self, script: &str) -> bool {
        // ISVehicleMenu.TowMenu checks burnt vehicles before trailers.
        let option = if script.contains("Burnt") {
            "DisableBurntTowing"
        } else if script.contains("Trailer") {
            "DisableTrailerTowing"
        } else {
            "DisableVehicleTowing"
        };
        !self.services.options.flag(option)
    }

    pub(crate) fn setup_m7_options(
        &mut self,
        ini: &str,
        path: Option<&Path>,
        media: Option<&Path>,
    ) -> io::Result<()> {
        let mut options = Options::parse(ini, path, media)?;
        // IsoWorld.init reads Seed from the public options on the client.
        // Generate it once for a fresh save without publishing the loot seed.
        const KEY: &str = "terrain:seed";
        let requested = options.value("Seed");
        let saved = self.inventory.store().try_meta(KEY)?;
        let seed = if !requested.is_empty() {
            requested.to_owned()
        } else if let Some(bytes) = &saved {
            std::str::from_utf8(bytes).map_err(|_| invalid("invalid saved terrain seed"))?.to_owned()
        } else {
            format!("{:016x}", OsRng.next_u64())
        };
        // A changed ResetID invalidates the client's cached world. Preserve
        // legacy identities on upgrade, including the empty player ID.
        use nec_persist::{Key, StoreWrite};
        use rand_core::{OsRng, RngCore};
        let mut writes = Vec::new();
        if saved.as_deref() != Some(seed.as_bytes()) {
            writes.push(StoreWrite::put(Key::Meta(KEY.into()), seed.as_bytes().to_vec()));
        }
        let legacy = saved.is_some() || self.inventory.store()
            .try_meta(nec_game::inventory::WORLD_AGE_KEY)?.is_some();
        for (name, key, fallback, limit) in [
            ("ResetID", "world:reset_id", "0", 100_000_000u32),
            ("ServerPlayerID", "world:player_id", "", i32::MAX as u32),
        ] {
            let previous = self.inventory.store().try_meta(key)?;
            let value = match (options.values.get(name), previous.as_deref()) {
                (Some(explicit), _) => explicit.clone(),
                (_, Some(bytes)) => std::str::from_utf8(bytes)
                    .map_err(|_| invalid("invalid saved world identity"))?.to_owned(),
                _ if legacy => fallback.to_owned(),
                _ => (1 + OsRng.next_u32() % (limit - 1)).to_string(),
            };
            if value.len() > 4096 || value.chars().any(char::is_control)
                || (name == "ResetID" && !value.parse::<i32>().is_ok_and(|id| id >= 0))
            {
                return Err(invalid("invalid saved world identity"));
            }
            if previous.as_deref() != Some(value.as_bytes()) {
                writes.push(StoreWrite::put(Key::Meta(key.into()), value.as_bytes().to_vec()));
            }
            options.set(name, value);
        }
        if !writes.is_empty() { self.inventory.store_mut().commit(&writes)?; }
        options.set("Seed", seed);
        options.startup_reset = options.int("ResetID");
        if path.is_none() && ini.is_empty() {
            options.set("PVP", self.health_rules.pvp.to_string());
            options.set("SafetySystem", self.health_rules.safety.to_string());
            options.set("SleepAllowed", self.health_rules.sleep_allowed.to_string());
            options.set("SleepNeeded", self.health_rules.sleep_needed.to_string());
        }
        self.health_rules.pvp = options.flag("PVP");
        self.health_rules.safety = options.flag("SafetySystem");
        self.health_rules.pause_empty = options.flag("PauseEmpty");
        self.health_rules.sleep_allowed = options.flag("SleepAllowed");
        self.health_rules.sleep_needed = options.flag("SleepNeeded");
        self.services.map_scripts = media.map(nec_game::map_scripts::MapScripts::installed)
            .transpose()?.unwrap_or_default();
        self.services.media = media.map(Path::to_owned);
        self.services.help = super::help::Help::load(media);
        // Stock initializes RakVoice once at UdpEngine startup.
        self.services.voice = super::voice::Settings::from_options(&options);
        self.services.options = options;
        Ok(())
    }

    pub(crate) fn backup_policy(ini: &str, path: &Path, media: &Path) -> io::Result<crate::backups::Policy> {
        let options = Options::parse(ini, Some(path), Some(media))?;
        Ok(crate::backups::Policy {
            startup: options.flag("BackupsOnStart"),
            version: options.flag("BackupsOnVersionChange"),
            count: options.int("BackupsCount") as usize,
        })
    }

    pub(crate) fn backup_schedule(&self) -> (u64, usize) {
        let opts = &self.services.options;
        (opts.int("BackupsPeriod") as u64, opts.int("BackupsCount") as usize)
    }

    pub(crate) fn reset_id(&self) -> i32 {
        self.services.options.startup_reset
    }

    pub(crate) fn publish_loaded_map(&mut self, map: &str) {
        self.services.options.set("Map", map.to_owned());
    }

    pub(crate) fn map_seed(&self) -> &str {
        self.services.options.value("Seed")
    }

    pub(crate) fn public_options(&self) -> Vec<(&str, &str)> {
        self.services.options.pairs()
    }

    /// The connection header carries the full i32 capacity used by getMaxPlayers().
    /// The separate 42.23 ServerOptions integer cannot parse a value over 254.
    /// Project only this legacy field, never the configured or advertised limit.
    pub(crate) fn client_options(&self) -> Vec<(&str, &str)> {
        let mut pairs = self.public_options();
        if self.max_players() > 254 {
            for (name, value) in &mut pairs {
                if *name == "MaxPlayers" {
                    *value = "254";
                }
            }
        }
        pairs
    }

    pub(crate) fn public_population_options(&self) -> (String, String) {
        let (selection, multiplier) = self.sandbox.zombies.stock_options();
        (selection.to_string(), decimal_string(multiplier))
    }

    pub(crate) fn max_players(&self) -> i32 {
        self.services.options.int("MaxPlayers")
    }

    pub(in crate::game) fn rotate_zombie_owners(&self) -> bool {
        self.services.options.flag("SwitchZombiesOwnershipEachUpdate")
            && self.services.online.keys()
                .filter(|&&id| !self.has_capability(id, "HideFromSteamUserList"))
                .nth(1).is_some()
    }

    pub(in crate::game) fn remove_player_corpses(&self) -> bool {
        self.services.options.flag("RemovePlayerCorpsesOnCorpseRemoval")
    }

    pub(in crate::game) fn protect_safehouse_loot(&self) -> bool {
        self.services.options.flag("SafehousePreventsLootRespawn")
    }

    pub(in crate::game) fn fire_policy_allows(&self, x: i32, y: i32) -> bool {
        let options = &self.services.options;
        !options.flag("NoFire")
            && (options.flag("SafehouseAllowFire") || !self.services.has_safehouse_at(x, y))
    }

    pub(crate) fn movement_egress_bytes_per_second(&self) -> f64 {
        self.services.options.movement_bytes_per_second
    }

    pub(in crate::game) fn engine_attraction_modifier(&self) -> f64 {
        self.services.options.value("CarEngineAttractionModifier")
            .parse().expect("validated engine attraction modifier")
    }

    pub(in crate::game) fn animal_speed_exemption(&self) -> bool {
        self.services.options.flag("UltraSpeedDoesnotAffectToAnimals")
    }

    pub(in crate::game) fn sleep_fast_forward_multiplier(&self) -> f64 {
        self.services
            .options
            .value("FastForwardMultiplier")
            .parse()
            .expect("validated multiplier")
    }

    pub(crate) fn rcon_config(&self) -> Option<(std::net::SocketAddr, String)> {
        let options = &self.services.options;
        if options.rcon_port == 0 || options.rcon_password.is_empty() {
            return None;
        }
        Some((
            (options.rcon_address, options.rcon_port).into(),
            options.rcon_password.clone(),
        ))
    }

    pub(in crate::game) fn reload_m7_options(&mut self) -> io::Result<()> {
        let path = self
            .services
            .options
            .path
            .clone()
            .ok_or_else(|| invalid("no local options path"))?;
        let ini = std::fs::read_to_string(&path)?;
        let mut next = Options::parse(&ini, Some(&path), self.services.media.as_deref())?;
        // Reload publishes the edited IDs. Stock still sends the startup
        // reset ID in the dedicated cache field until the next restart.
        next.startup_reset = self.reset_id();
        for key in ["Seed", "Map"] {
            next.set(key, self.services.options.value(key).to_owned());
        }
        for key in ["ResetID", "ServerPlayerID"] {
            if !next.values.contains_key(key) {
                next.set(key, self.services.options.value(key).to_owned());
            }
        }
        let mut rules = self.health_rules.clone();
        let defaults = nec_game::condition::Rules::default();
        rules.pvp_melee = defaults.pvp_melee;
        rules.pvp_firearm = defaults.pvp_firearm;
        rules.apply_server_options(&ini);
        rules.pvp = next.flag("PVP");
        rules.safety = next.flag("SafetySystem");
        rules.pause_empty = next.flag("PauseEmpty");
        rules.sleep_allowed = next.flag("SleepAllowed");
        rules.sleep_needed = next.flag("SleepNeeded");
        self.set_health_rules(rules);
        self.reload_player_safety();
        self.services.options = next;
        let options = self.client_options();
        let mut body = Vec::new();
        put_i32(&mut body, options.len() as i32);
        for (key, value) in options {
            put_utf(&mut body, key);
            put_utf(&mut body, value);
        }
        let now = self.now_ms();
        for player in self.services.online.values_mut() {
            player.validation.options_reloaded(now);
        }
        // Stock sends the new options to loading connections too. Near only
        // reaches joined players, so include authenticated arrivals separately.
        let loading: Vec<_> = self.services.online.iter()
            .filter_map(|(&id, player)| (!player.joined).then_some(id))
            .collect();
        for id in loading {
            self.push(Target::Connection(id), PacketType::ReloadOptions, body.clone());
        }
        self.push(Target::Near, PacketType::ReloadOptions, body);
        self.reconcile_chats();
        Ok(())
    }

    pub(crate) fn on_sandbox_options(&mut self, id: i16, payload: &[u8]) -> Option<()> {
        if !self.has_capability(id, "SandboxOptions") {
            return None;
        }
        let (mut changes, preset) = decode_sandbox(payload)?;
        let population = self.sandbox.zombies;
        if matches!(population, nec_game::population::ZombiePopulation::Legacy(multiplier) if multiplier > 4)
        {
            // A full stock form echoes our capped display value even if the admin
            // changed a different option. Only a changed control replaces the legacy value.
            let (selection, multiplier) = population.stock_options();
            let echoed_selection = changes.get("Zombies").and_then(|value| value.parse().ok());
            let echoed_multiplier = changes
                .get("ZombieConfig.PopulationMultiplier")
                .and_then(|value| value.parse().ok());
            if echoed_selection == Some(selection) && echoed_multiplier == Some(multiplier) {
                changes.remove("Zombies");
                changes.remove("ZombieConfig.PopulationMultiplier");
                if changes.is_empty() {
                    return Some(());
                }
            }
        }
        let merged = self.sandbox.clone().with_options(&changes);
        let mut options = self.services.sandbox_wire.clone().unwrap_or_default();
        // A partial selector edit keeps the previously saved advanced value.
        options.extend(changes);
        if options.len() > 4096 {
            return None;
        }
        let saved = sandbox_snapshot(&options, &preset);
        let writes = vec![nec_persist::StoreWrite::put(
            nec_persist::Key::Meta("m7:sandbox:v1".into()),
            saved.clone(),
        )];
        if self.sandbox.generator != merged.generator
            || self.sandbox.pump.electricity_shut != merged.pump.electricity_shut
            || self.sandbox.time_since_apocalypse != merged.time_since_apocalypse
        {
            let mut writes = writes;
            super::super::generators::ensure_clock_write(self, &mut writes);
            let coverage = super::super::generators::generator_coverage(
                merged.generator,
                self.active_generator_sites(),
            );
            self.inventory
                .save_food_storage_settings_with_generator_power(&merged, writes, &coverage)
                .ok()?;
        } else {
            self.inventory
                .save_food_storage_settings(&merged, writes)
                .ok()?;
        }
        let body = if options.contains_key("Zombies")
            || options.contains_key("ZombieConfig.PopulationMultiplier")
        {
            let (selection, multiplier) = merged.zombies.stock_options();
            let mut published = options.clone();
            published.insert("Zombies".to_owned(), selection.to_string());
            published.insert(
                "ZombieConfig.PopulationMultiplier".to_owned(),
                decimal_string(multiplier),
            );
            sandbox_snapshot(&published, &preset)
        } else {
            saved
        };
        if let Some(value) = options
            .get("FishAbundance")
            .and_then(|value| value.parse().ok())
        {
            self.configure_fish_abundance(value);
        }
        self.services.sandbox_wire = Some(options);
        // Stock applies the temperature setting when ErosionSeason is initialized.
        self.apply_sandbox(merged, false);
        self.push(Target::Near, PacketType::SandboxOptions, body);
        Some(())
    }

    pub(crate) fn sandbox_wire(&self) -> Option<Vec<(&str, &str)>> {
        self.services.sandbox_wire.as_ref().map(|values| {
            values
                .iter()
                .map(|(k, v)| (k.as_str(), v.as_str()))
                .collect()
        })
    }

    pub(crate) fn spawn_removal(&self) -> u8 {
        self.sandbox.player_spawn_removal
    }
}

fn sandbox_snapshot(values: &BTreeMap<String, String>, preset: &str) -> Vec<u8> {
    let pairs: Vec<_> = values
        .iter()
        .map(|(name, value)| (name.as_str(), value.as_str()))
        .collect();
    let mut body = Vec::new();
    nec_proto::connection::write_sandbox_options(&mut body, &pairs, preset);
    body
}

pub(super) fn decode_saved_sandbox(payload: &[u8]) -> Option<(BTreeMap<String, String>, String)> {
    // The option block stayed at schema 6 across world versions 251–253.
    if payload.get(4..8) == Some(&251_i32.to_be_bytes()) {
        let mut current = payload.to_vec();
        current[4..8].copy_from_slice(&nec_proto::WORLD_VERSION.to_be_bytes());
        return decode_sandbox(&current);
    }
    decode_sandbox(payload)
}

pub(super) fn decode_sandbox(payload: &[u8]) -> Option<(BTreeMap<String, String>, String)> {
    let mut reader = Reader::new(payload);
    if reader.take(4).ok()? != b"SAND" || reader.i32().ok()? != nec_proto::WORLD_VERSION || reader.i32().ok()? != 6 {
        return None;
    }
    let count = reader.i32().ok()?;
    if !(1..=4096).contains(&count) {
        return None;
    }
    let mut values = BTreeMap::new();
    for _ in 0..count {
        let name = reader.utf().ok()?;
        let value = reader.utf().ok()?;
        if !(1..=128).contains(&name.len())
            || !name
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"._".contains(&b))
            || value.len() > 4096
            || !sandbox_value_valid(&name, &value)
            || values.insert(name, value).is_some()
        {
            return None;
        }
    }
    let preset = reader.utf().ok()?;
    reader.finish().ok()?;
    Some((values, preset))
}

fn sandbox_value_valid(name: &str, value: &str) -> bool {
    if let Some((min, max)) = nec_game::loot::rates::Rates::bounds(name) {
        return value.parse::<f64>().is_ok_and(|n| (min..=max).contains(&n));
    }
    if let Some(valid) = name.strip_prefix("ZombieConfig.").and_then(|key| {
        nec_game::population::PopulationTiming::default().set(key, value)
    }) {
        return valid;
    }
    let range = match name {
        "ZombiePopLootEffect" => 0..=20,
        "MaximumDiminishedLoot" => 0..=100,
        "DaysUntilMaximumDiminishedLoot" => 0..=3650,
        "RuralLooted" => return value.parse::<f64>().is_ok_and(|n| (0.0..=2.0).contains(&n)),
        "BloodSplatLifespanDays" => 0..=365,
        "ClothingDegradation" => 1..=4,
        "DayLength" => 1..=27,
        "MinutesPerPage" => return value.parse::<f64>().is_ok_and(|n| (0.0..=60.0).contains(&n)),
        "TimeSinceApo" => 1..=13,
        "ErosionSpeed" => 1..=5,
        "ErosionDays" => -1..=36500,
        "AnimalRanchChance" | "ZoneStoryChance" | "SurvivorHouseChance" => 1..=7,
        "AnnotatedMapChance" => 1..=6,
        "MaximumLooted" | "MaximumLootedBuildingRooms" => 0..=200,
        "DaysUntilMaximumLooted" => 0..=3650,
        "MaximumRatIndex" => 0..=50,
        "DaysUntilMaximumRatIndex" => 0..=365,
        "ZombieLore.DisableFakeDead" => 1..=3,
        "HoursForLootRespawn" | "MaxItemsForLootRespawn" | "SeenHoursPreventLootRespawn" => 0..=i32::MAX,
        "HoursForWorldItemRemoval" => return value.parse::<f64>().is_ok_and(|n| (0.0..=i32::MAX as f64).contains(&n)),
        "ItemRemovalListBlacklistToggle" | "RemoveStoryLoot" | "ConstructionPreventsLootRespawn" => return value.parse::<bool>().is_ok(),
        "InjurySeverity" | "FirearmUseDamageChance" => 1..=3,
        "FirearmHeadGearEffect" => return value.parse::<bool>().is_ok(),
        "FirearmMoodleMultiplier" | "FirearmWeatherMultiplier" => {
            return value.parse::<f32>().is_ok_and(|number| (0.0..=10.0).contains(&number));
        }
        "FoodRotSpeed" | "Temperature" | "Rain" => 1..=5,
        "LevelForDismantleXPCutoff" => 0..=10,
        "FridgeFactor" | "Alarm" | "AlarmDecay" | "LockedHouses" => 1..=6,
        "MaximumFireFuelHours" => 1..=168,
        "ZombieLore.Speed" | "ZombieLore.Toughness" | "ZombieLore.Transmission" => 1..=4,
        "ZombieLore.ActiveOnly" => 1..=3,
        "ZombieLore.Mortality" => 1..=7,
        "ZombieLore.Reanimate" => 1..=6,
        "ZombieLore.SprinterPercentage" | "ZombieLore.ChanceOfAttachedWeapon" => 0..=100,
        "RearVulnerability"
        | "ZombieLore.Strength"
        | "ZombieLore.PlayerSpawnZombieRemoval" => 1..=255,
        "Zombies" => 0..=1000,
        "ZombieConfig.PopulationMultiplier" => {
            return value
                .parse::<f64>()
                .is_ok_and(|number| (0.0..=4.0).contains(&number));
        }
        "WaterShutModifier" => return value.parse::<i32>().is_ok(),
        "ElecShutModifier" | "DaysForRottenFoodRemoval" => {
            return value.parse::<i32>().is_ok_and(|n| n >= -1);
        }
        "FuelStationGasEmptyChance" => 0..=100,
        "AnimalGrassRegrowTime" => 1..=9999,
        "AnimalPregnancyTime" | "AnimalEggHatch" | "AnimalWoolIncModifier" | "AnimalMilkIncModifier" => 1..=6,
        "FuelStationGasMin" | "FuelStationGasMax" => {
            return value.parse::<f32>().is_ok_and(|n| (0.0..=1.0).contains(&n));
        }
        "FuelStationGasInfinite" | "BoneFracture" | "EasyClimbing" => return value.parse::<bool>().is_ok(),
        "RollsMultiplier" => {
            return value.parse::<f64>().is_ok_and(|n| (0.1..=100.0).contains(&n))
        }
        "GeneratorSpawning" => 1..=7,
        "ZombieLore.ZombiesDragDown" => return value.parse::<bool>().is_ok(),
        _ => return true,
    };
    value.parse().is_ok_and(|number| range.contains(&number))
}
