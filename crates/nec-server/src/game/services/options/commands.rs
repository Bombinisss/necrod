//! Public server-option commands. A single option edit does not reload the INI.
use std::fs;
use std::io::{self, Write};
use std::path::Path;

use super::{Game, Options, INTS};

fn normalized(key: &str, value: &str) -> Option<String> {
    if value.len() > 4096 || value.chars().any(char::is_control) {
        return None;
    }
    let integer = |min: i32, max: i32| {
        let n = value.parse::<f64>().ok()?;
        (n.is_finite() && (min..=max).contains(&(n as i32))).then(|| (n as i32).to_string())
    };
    let decimal = |min: f64, max: f64| {
        let n = value.parse::<f64>().ok()?;
        (min..=max).contains(&n).then(|| super::decimal_string(n))
    };
    match key {
        "SafetyToggleTimer" | "SafetyCooldownTimer" => integer(0, 1000),
        "SafetyDisconnectDelay" => integer(0, 60),
        "BadWordPolicy" => integer(1, 3),
        "MaxPlayers" => integer(1, super::MAX_PLAYERS),
        "ResetID" | "PingLimit" | "SaveWorldEveryMinutes" | "WarSafehouseHitPoints" | "MaxAccountsPerUser" => {
            integer(0, i32::MAX)
        }
        "WarStartDelay" | "WarDuration" => integer(60, i32::MAX),
        "LoginQueueConnectTimeout" => integer(20, 1200),
        "BloodSplatLifespanDays" => integer(0, 365),
        "BackupsCount" => integer(1, 300),
        "BackupsPeriod" => integer(0, 1500),
        "MultiplayerStatisticsPeriod" => integer(0, 10),
        "MaxPacketsPerSecond" => integer(100, 1000),
        "VoiceMinDistance" | "VoiceMaxDistance" => decimal(0., 100000.),
        "SpeedLimit" => decimal(10., 150.),
        "FastForwardMultiplier" => decimal(1., 100.),
        "PVPMeleeDamageModifier" | "PVPFirearmDamageModifier" => decimal(0., 500.),
        "CarEngineAttractionModifier" => decimal(0., 10.),
        "ChatStreams"
        | "SpawnPoint"
        | "SpawnItems"
        | "Mods"
        | "Map"
        | "ServerPlayerID"
        | "PublicName"
        | "WorkshopItems"
        | "BadWordReplacement"
        | "ServerWelcomeMessage"
        | "PublicDescription"
        | "ClientCommandFilter"
        | "ClientActionLogs" => Some(value.trim().to_owned()),
        _ if key.starts_with("AntiCheat") => integer(1, 4),
        _ => {
            if let Some(&(_, _, min, max)) = INTS.iter().find(|row| row.0 == key) {
                return integer(min, max);
            }
            match value.to_ascii_lowercase().as_str() {
                "true" | "1" => Some("true".into()),
                "false" | "0" => Some("false".into()),
                _ => None,
            }
        }
    }
}

fn save_option(path: &Path, key: &str, setting: &str) -> io::Result<()> {
    let source = match fs::read_to_string(path) {
        Ok(source) => source,
        Err(e) if e.kind() == io::ErrorKind::NotFound => String::new(),
        Err(e) => return Err(e),
    };
    let eol = if source.contains("\r\n") {
        "\r\n"
    } else {
        "\n"
    };
    let mut updated = String::new();
    let mut replaced = false;
    for line in source.split_inclusive('\n') {
        if line.split_once('=').is_some_and(|(k, _)| k.trim() == key) {
            if !replaced {
                updated.push_str(setting);
                updated.push_str(eol);
                replaced = true;
            }
        } else {
            updated.push_str(line);
        }
    }
    if !replaced {
        if !updated.is_empty() && !updated.ends_with('\n') {
            updated.push_str(eol);
        }
        updated.push_str(setting);
        updated.push_str(eol);
    }
    let temp = path.with_extension(format!("ini.{}.tmp", std::process::id()));
    let mut file = fs::OpenOptions::new()
        .create_new(true)
        .write(true)
        .open(&temp)?;
    let result = (|| {
        if let Ok(metadata) = path.metadata() {
            file.set_permissions(metadata.permissions())?;
        }
        file.write_all(updated.as_bytes())?;
        file.sync_all()?;
        drop(file);
        fs::rename(&temp, path)
    })();
    if result.is_err() {
        let _ = fs::remove_file(temp);
    }
    result
}

impl Game {
    pub(in crate::game) fn option_command(
        &mut self,
        caller: Option<i16>,
        line: &str,
    ) -> Option<String> {
        let line = line.trim().trim_start_matches('/');
        let verb = line.split_whitespace().next()?.to_ascii_lowercase();
        let capability = match verb.as_str() {
            "showoptions" => "SeePublicServerOptions",
            "changeoption" | "reloadoptions" => "ChangeAndReloadServerOptions",
            _ => return None,
        };
        if caller.is_some_and(|id| !self.has_capability(id, capability)) {
            return Some("Permission denied.".into());
        }
        let args = nec_game::commands::split_words(line);
        let reply = match (verb.as_str(), &args[1..]) {
            ("showoptions", []) => {
                let nl = if caller.is_some() { " <LINE> " } else { "\n" };
                let mut result = String::from("List of Server Options:");
                for (key, value) in self.public_options() {
                    if key != "ServerWelcomeMessage" {
                        result.push_str(&format!("{nl}* {key}={value}"));
                    }
                }
                result.push_str(&format!(
                    "{nl}* ServerWelcomeMessage={}",
                    self.services.options.value("ServerWelcomeMessage")
                ));
                if caller.is_some() && result.len() > i16::MAX as usize {
                    return Some("Option list too long for chat. Use the console.".into());
                }
                result
            }
            ("reloadoptions", []) => match self.reload_m7_options() {
                Ok(()) => "Options reloaded".into(),
                Err(error) if caller.is_none() => {
                    format!("Server options could not be reloaded: {error}")
                }
                Err(_) => "Server options could not be reloaded.".into(),
            },
            ("changeoption", [key, value]) if line.matches('"').count() % 2 == 0 => {
                self.change_option(key, value)
            }
            ("changeoption", _) => "Usage: changeoption name \"value\"".into(),
            _ => format!("Usage: {verb}"),
        };
        Some(reply)
    }

    fn change_option(&mut self, key: &str, value: &str) -> String {
        if key.len() > 128 || !key.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'_') {
            return "Invalid option name.".into();
        }
        if !include_str!("../public_options.txt")
                .lines()
                .any(|k| k == key)
        {
            return format!("Option {key} doesn't exist.");
        }
        let unchanged = || {
            let current = self.services.options.value(key);
            if current.is_empty() {
                format!("Invalid value for {key}.")
            } else {
                format!("Option : {key} is now : {current}")
            }
        };
        let Some(value) = normalized(key, value) else {
            return unchanged();
        };
        let setting = format!("{key}={value}");
        if Options::parse(&setting, None, None).is_err() {
            return unchanged();
        }
        let Some(path) = self.services.options.path.as_deref() else {
            return "No local options path.".into();
        };
        if let Err(error) = save_option(path, key, &setting) {
            eprintln!("options: unable to save {key}: {error}");
            return "Unable to save option.".into();
        }
        self.services.options.set(key, value.clone());
        let mut rules = self.health_rules.clone();
        rules.apply_server_options(&setting);
        self.set_health_rules(rules);
        if matches!(key, "GlobalChat" | "ChatStreams") {
            self.reconcile_chats();
        }
        format!("Option : {key} is now : {value}")
    }
}
