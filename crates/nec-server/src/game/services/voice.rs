//! RakVoice uses connected messages 44–47 outside the game packet envelope.
//! Clients encode and play audio. The server forwards admitted frames unchanged.
use super::{options::Options, Game, PacketType, Target};

pub(super) struct Settings {
    enabled: bool,
    min: f32,
    max: f32,
    spatial: bool,
}

impl Default for Settings {
    fn default() -> Self {
        Self::from_options(&Options::default())
    }
}

impl Settings {
    pub(super) fn from_options(opts: &Options) -> Self {
        Self {
            enabled: opts.flag("VoiceEnable"),
            min: opts.value("VoiceMinDistance").parse().unwrap_or(10.),
            max: opts.value("VoiceMaxDistance").parse().unwrap_or(100.),
            spatial: opts.flag("Voice3D"),
        }
    }
}

#[derive(Default)]
pub(super) struct Channel {
    banned: bool,
    hear_all: bool,
    radios: Vec<[i32; 4]>,
}

impl Game {
    pub(crate) fn voice_open_reply(&self) -> Vec<u8> {
        let settings = &self.services.voice;
        let mut bytes = vec![45];
        for value in [
            settings.enabled as u32,
            24000,
            20,
            5,
            8000,
            settings.min.to_bits(),
            settings.max.to_bits(),
            settings.spatial as u32,
        ] {
            bytes.extend(value.to_be_bytes());
        }
        bytes
    }

    pub(in crate::game) fn voice_ban_command(
        &mut self,
        caller: Option<i16>,
        line: &str,
    ) -> Option<String> {
        let line = line.trim().trim_start_matches('/');
        if !line
            .split_whitespace()
            .next()?
            .eq_ignore_ascii_case("voiceban")
        {
            return None;
        }
        let actor = if let Some(id) = caller {
            let name = &self.services.online.get(&id)?.username;
            if !self.has_capability(id, "BanUnbanUser") {
                let cmd = if line.len() > 4096 { "voiceban" } else { line };
                return Some(format!(
                    "Player \"{name}\" has not right to execute \"{cmd}\" command"
                ));
            }
            name.clone()
        } else {
            "admin".to_owned()
        };
        let words = nec_game::commands::split_words(line);
        let (name, ban) = match &words[1..] {
            [] => (&actor, true),
            [flag] if flag == "-true" || flag == "-false" => (&actor, flag == "-true"),
            [name] => (name, true),
            [name, flag] if flag == "-true" || flag == "-false" => (name, flag == "-true"),
            _ => return Some(self.services.help.description("VoiceBan")),
        };
        let Some(id) = self.service_player(name) else {
            return Some(format!("User {name} not found."));
        };
        let player = self.services.online.get_mut(&id)?;
        player.voice.banned = ban;
        let username = player.username.clone();
        let action = if ban { "ban" } else { "unban" };
        self.append_server_log("admin.log", &format!("{actor} {action} voice {username}"));
        Some(format!("User {username} voice is {action}ned."))
    }

    pub(crate) fn sync_voice_routes(&mut self, sender: i16, body: &[u8]) {
        let Some((&hear_all, tail)) = body.split_first() else {
            return;
        };
        let Some((count, entries)) = tail.split_first_chunk::<4>() else {
            return;
        };
        let count = u32::from_be_bytes(*count);
        if count > 32767 || count % 4 != 0 || entries.len() != count as usize * 4 {
            return;
        }
        let hear_all = hear_all != 0 && self.has_capability(sender, "CanHearAll");
        let Some(player) = self.services.online.get_mut(&sender).filter(|p| p.joined) else {
            return;
        };
        let mut relay = sender.to_be_bytes().to_vec();
        relay.extend(body);
        relay[2] = u8::from(hear_all);
        player.voice.hear_all = hear_all;
        player.voice.radios.clear();
        // Index zero is direct speech. Never use a client-supplied range for that.
        for radio in entries.chunks_exact(16).skip(1) {
            let fields = std::array::from_fn(|i| {
                i32::from_be_bytes(radio[4 * i..4 * i + 4].try_into().unwrap())
            });
            if fields[0] > 0 && fields[1] >= 0 {
                player.voice.radios.push(fields)
            }
        }
        self.push(
            Target::OthersOfPlayer(sender),
            PacketType::SyncRadioData,
            relay,
        );
    }

    pub(crate) fn accept_voice_frame(&self, sender: i16, frame: &[u8]) -> bool {
        // Native header is 47, little-endian sequence, little-endian speaker ID.
        self.services.voice.enabled
            && (8..=1282).contains(&frame.len())
            && frame[0] == 47
            && frame[3..7] == i32::from(sender).to_le_bytes()
            && self
                .services
                .online
                .get(&sender)
                .is_some_and(|p| p.joined && !p.voice.banned)
            && !(self.services.voice.spatial && self.dead.contains(&sender))
    }

    pub(crate) fn voice_audible(&self, sender: i16, listener: i16) -> bool {
        if sender == listener {
            return false;
        }
        let (Some(a), Some(b)) = (
            self.services.online.get(&sender),
            self.services.online.get(&listener),
        ) else {
            return false;
        };
        if !b.joined {
            return false;
        }
        if b.voice.hear_all && self.has_capability(listener, "CanHearAll") {
            return true;
        }
        let (Some(&(x, y, _)), Some(&(u, v, _))) =
            (self.positions.get(&sender), self.positions.get(&listener))
        else {
            return false;
        };
        if (x.trunc() - u.trunc()).hypot(y.trunc() - v.trunc()) < self.services.voice.max {
            return true;
        }
        a.voice.radios.iter().any(|&[freq, range, sx, sy]| {
            range > 0
                && b.voice.radios.iter().any(|&[other, _, lx, ly]| {
                    freq == other
                        && (sx as f64 - lx as f64).hypot(sy as f64 - ly as f64) < f64::from(range)
                })
        })
    }
}
