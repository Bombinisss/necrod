//! Console and player commands that modify the live ExtraInfo flags.
use super::{put_i16, Game, PacketType, Target};

const GOD: usize = 3;
const INVISIBLE: usize = 4;
const NO_CLIP: usize = 17;

impl Game {
    pub(in crate::game) fn saved_admin_overrides(&self, id: i16) -> [bool; 3] {
        self.services.online.get(&id).map_or([false; 3], |player| {
            [GOD, INVISIBLE, NO_CLIP].map(|index| player.admin_flags[index] != 0)
        })
    }

    pub(in crate::game) fn restore_admin_overrides(
        &mut self,
        id: i16,
        flags: [bool; 3],
    ) -> nec_proto::join::PlayerCheats {
        let Some(player) = self.services.online.get_mut(&id) else {
            return Default::default();
        };
        for (index, enabled) in [GOD, INVISIBLE, NO_CLIP].into_iter().zip(flags) {
            player.admin_flags[index] = u8::from(enabled);
        }
        super::player_cheats(&player.admin_flags)
    }

    pub(in crate::game) fn staff_mode_command(
        &mut self,
        caller: Option<i16>,
        line: &str,
    ) -> Option<String> {
        let line = line.trim().trim_start_matches('/');
        let verb = line.split_whitespace().next()?.to_ascii_lowercase();
        let (flag, capability, suffix) = match verb.as_str() {
            "godmod" | "godmode" => (GOD, "ToggleGodModHimself", "GodMod"),
            "godmodplayer" | "godmodeplayer" => (GOD, "ToggleGodModEveryone", "GodModPlayer"),
            "invisible" => (INVISIBLE, "ToggleInvisibleHimself", "Invisible"),
            "invisibleplayer" => (INVISIBLE, "ToggleInvisibleEveryone", "InvisiblePlayer"),
            "noclip" => (NO_CLIP, "ToggleNoclipHimself", "NoClip"),
            "noclipplayer" => (NO_CLIP, "ToggleNoclipEveryone", "NoClipPlayer"),
            _ => return None,
        };
        let words = nec_game::commands::split_words(line);
        let args = &words[1..];
        let value = |word: &str| match word {
            "-true" => Some(true),
            "-false" => Some(false),
            _ => None,
        };
        // CommandBase parses the annotated arguments before checking rights.
        // In 42.23 only the *player commands accept a target name.
        let named = verb.ends_with("player");
        if line.matches('"').count() % 2 != 0
            || args.iter().any(|s| s.is_empty() || s.len() > 4096 || s.chars().any(char::is_control))
            || (named && args.is_empty())
        {
            return Some(self.services.help.description(suffix));
        }
        let explicit = match args.get(usize::from(named)) {
            Some(word) => match value(word) {
                Some(setting) => Some(setting),
                None => return Some(self.services.help.description(suffix)),
            },
            None => None,
        };
        let executor = match caller {
            Some(id) => {
                let player = self.services.online.get(&id)?;
                if !self.has_capability(id, capability) {
                    let line = if line.len() > 4096 {
                        verb.as_str()
                    } else {
                        line
                    };
                    return Some(format!(
                        "Player \"{}\" has not right to execute \"{line}\" command",
                        player.username
                    ));
                }
                player.username.clone()
            }
            None => "admin".to_owned(),
        };
        let name = if named { &args[0] } else { &executor };
        if named && explicit.is_none() && value(name).is_some() {
            return Some("Wrong arguments!".into());
        }
        let Some(id) = self.service_player(name) else {
            return Some(format!("User {name} not found."));
        };
        let player = &self.services.online[&id];
        let username = player.username.clone();
        let mut flags = if named { player.admin_flags } else { player.extra };
        let previous = flags;
        let other = if named { player.extra } else { player.admin_flags };
        let enabled = explicit.unwrap_or(flags[flag] == 0);
        let was_god = self.player_god_mode(id);
        if flag == GOD && was_god != (enabled || other[GOD] != 0) && !self.settle_player_fire(id) {
            return Some("Unable to update player.".into());
        }
        if flag != GOD || !self.dead.contains(&id) {
            flags[flag] = u8::from(enabled);
        }
        let enabled = flags[flag] != 0 || other[flag] != 0;
        let mut body = Vec::new();
        put_i16(&mut body, id);
        super::player_cheats(&flags).write(&mut body);
        let player = self.services.online.get_mut(&id)?;
        let kind = if named {
            player.admin_flags = flags;
            PacketType::ExtraInfo
        } else {
            player.extra = flags;
            PacketType::Cheats
        };
        if previous != flags && !self.commit_power_profile(id, flag == GOD && enabled, false) {
            let player = self.services.online.get_mut(&id)?;
            if named {
                player.admin_flags = previous;
            } else {
                player.extra = previous;
            }
            return Some("Unable to update player.".into());
        }
        self.push(Target::Near, kind, body);
        if flag == GOD && was_god && !enabled {
            self.god_disabled(id);
        }
        let status = match (flag, enabled) {
            (GOD, true) => "is now invincible",
            (GOD, false) => "is no longer invincible",
            (INVISIBLE, true) => "is now invisible",
            (INVISIBLE, false) => "is no longer invisible",
            (_, true) => "won't collide",
            (_, false) => "will collide",
        };
        eprintln!("staff: {executor:?} {verb} {username:?} {enabled}");
        Some(format!("User {username} {status}."))
    }
}
