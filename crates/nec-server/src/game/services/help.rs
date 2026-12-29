//! Stock 42.23.0 HelpCommand uses enabled annotations, independently of
//! the requester's permission to execute the described commands.
use super::Game;
use std::{collections::BTreeMap, path::Path};

// Primary name (Java TreeMap order), aliases, UI_ServerOptionDesc_ suffix.
// An empty suffix means an enabled command has no CommandHelp annotation.
const COMMANDS: &[(&str, &[&str], &str)] = &[
    ("additem", &[], "AddItem"),
    ("addkey", &[], "AddKey"),
    ("addsteamid", &[], "AddSteamID"),
    ("addtosafehouse", &[], "AddToSafehouse"),
    ("adduser", &[], "AddUser"),
    ("addvehicle", &[], "AddVehicle"),
    ("addxp", &[], "AddXp"),
    ("alarm", &[], "Alarm"),
    ("banid", &[], "BanSteamId"),
    ("banip", &[], "BanIp"),
    ("banuser", &[], "BanUser"),
    ("changeoption", &[], "ChangeOptions"),
    ("checkModsNeedUpdate", &[], "CheckModsNeedUpdate"),
    ("chopper", &[], "Chopper"),
    ("clear", &[], ""),
    ("createhorde", &[], "CreateHorde"),
    ("createhorde2", &[], "CreateHorde2"),
    ("debugplayer", &[], ""),
    ("godmod", &["godmode"], "GodMod"),
    ("godmodplayer", &["godmodeplayer"], "GodModPlayer"),
    ("grantadmin", &[], ""),
    ("gunshot", &[], "Gunshot"),
    ("help", &[], "Help"),
    ("invisible", &[], "Invisible"),
    ("invisibleplayer", &[], "InvisiblePlayer"),
    ("kick", &["kickuser"], "Kick"),
    ("kickfromsafehouse", &[], "KickFromSafehouse"),
    ("lightning", &[], "Lightning"),
    ("list", &[], "List"),
    ("log", &[], "SetLogLevel"),
    ("noclip", &[], "NoClip"),
    ("noclipplayer", &[], "NoClipPlayer"),
    ("players", &[], "Players"),
    ("quit", &[], "Quit"),
    ("releasesafehouse", &[], "ReleaseSafeHouse"),
    ("reloadalllua", &["reloadluaall"], "ReloadLua"),
    ("reloadlua", &[], "ReloadLua"),
    ("reloadoptions", &[], "ReloadOptions"),
    ("remove", &[], "Remove"),
    ("removeadmin", &[], ""),
    ("removeitem", &[], "RemoveItem"),
    ("removemapsymbolsforuser", &[], "RemoveMapSymbolsForUser"),
    ("removesteamid", &[], "RemoveSteamID"),
    ("removeuserfromwhitelist", &[], "RemoveWhitelist"),
    ("removezombies", &[], "RemoveZombies"),
    ("save", &[], "Save"),
    ("servermsg", &[], "ServerMsg"),
    ("setTimeSpeed", &["sts"], "SetTimeSpeed"),
    ("setaccesslevel", &[], "SetAccessLevel"),
    ("setpassword", &[], "SetPassword"),
    ("showoptions", &[], "ShowOptions"),
    ("startrain", &[], "StartRain"),
    ("startstorm", &[], "StartStorm"),
    ("stats", &[], "Statistics"),
    ("stoprain", &[], "StopRain"),
    ("stopweather", &[], "StopWeather"),
    ("teleport", &["tp"], "Teleport"),
    ("teleportplayer", &["tpp"], "TeleportPlayer"),
    ("teleportto", &["tpto"], "TeleportTo"),
    ("thunder", &[], "Thunder"),
    ("unbanid", &[], "UnBanSteamId"),
    ("unbanip", &[], "UnBanIp"),
    ("unbanuser", &[], "UnBanUser"),
    ("voiceban", &[], "VoiceBan"),
    ("worldgen", &[], "Worldgen"),
];

#[derive(Default)]
pub(super) struct Help(BTreeMap<String, String>);

impl Help {
    pub(super) fn load(media: Option<&Path>) -> Self {
        let mut texts: BTreeMap<String, String> = media
            .and_then(|root| nec_game::language::read(root, "UI.json").ok())
            .unwrap_or_default()
            .into_iter()
            .collect();
        texts.retain(|key, _| key.starts_with("UI_ServerOptionDesc_"));
        Self(texts)
    }

    pub(super) fn description(&self, suffix: &str) -> String {
        let key = format!("UI_ServerOptionDesc_{suffix}");
        self.0.get(&key).cloned().unwrap_or(key)
    }

    fn render(&self, line: &str, client: bool) -> String {
        let words = nec_game::commands::split_words(line);
        if let Some(name) = words.get(1) {
            if name.is_empty() || !name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_') {
                return self.description("Help");
            }
            return match COMMANDS.iter().find(|(primary, aliases, _)| {
                primary.eq_ignore_ascii_case(name)
                    || aliases.iter().any(|alias| alias.eq_ignore_ascii_case(name))
            }) {
                Some((_, _, "")) if client => format!("Unknown command /{line}"),
                Some((_, _, "")) => "null".into(),
                Some((_, _, suffix)) => self.description(suffix),
                None => format!("Unknown command /{name}"),
            };
        }
        let separator = if client { " <LINE> " } else { "\n" };
        let mut out = String::from("List of server commands : ");
        for &(name, _, suffix) in COMMANDS {
            if !suffix.is_empty() {
                out.push_str(separator);
                out.push_str(&format!("* {name} : {}", self.description(suffix)));
            }
        }
        out
    }
}

impl Game {
    pub(in crate::game) fn help_command(&self, caller: Option<i16>, line: &str) -> Option<String> {
        let line = line.trim().trim_start_matches('/');
        if !line.split_whitespace().next()?.eq_ignore_ascii_case("help") {
            return None;
        }
        if let Some(id) = caller {
            if !self.has_capability(id, "LoginOnServer") {
                return None;
            }
        }
        Some(self.services.help.render(line, caller.is_some()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn help_uses_stock_primary_names_aliases_and_fallbacks() {
        let media = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
        let help = Help::load(Some(&media));
        let client = help.render("help", true);
        assert_eq!(COMMANDS.len(), 65);
        assert_eq!(client.matches(" <LINE> * ").count(), 61);
        assert!(help.render("help noclip", true).contains("/noclip -value"));
        assert!(help.render("help noclipplayer", true).contains("/noclipplayer \"username\""));
        assert_eq!(client.replace(" <LINE> ", "\n"), help.render("help", false));
        assert_eq!(client.matches("UI_ServerOptionDesc_").count(), 4);
        assert!(COMMANDS.windows(2).all(|pair| pair[0].0 < pair[1].0));
        for &(name, aliases, suffix) in COMMANDS {
            assert_eq!(client.contains(&format!("* {name} : ")), !suffix.is_empty());
            for alias in aliases {
                assert!(!client.contains(&format!("* {alias} : ")));
                assert_eq!(
                    help.render(&format!("help {}", alias.to_uppercase()), true),
                    help.render(&format!("help {name}"), true)
                );
            }
        }
        assert_eq!(help.render("help /stats", true), "Help");
        assert_eq!(
            help.render("help stats extra", true),
            help.description("Statistics")
        );
        assert_eq!(
            help.render("help connections", true),
            "Unknown command /connections"
        );
        assert_eq!(
            help.render("help debugplayer", true),
            "Unknown command /help debugplayer"
        );
        assert_eq!(help.render("help debugplayer", false), "null");
    }
}
