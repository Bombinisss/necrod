//! ChangePlayerStats (227). Account identity remains the login name.
use nec_persist::{Key, StoreWrite};
use nec_proto::services::{put_utf, Reader};
use nec_proto::{join::ConnectedPlayer, PacketType};

use super::{
    accounts::{valid_text, Ban},
    canonical, Game, Target, ACCOUNTS_KEY,
};

impl Game {
    pub(super) fn player_display_name<'a>(&'a self, username: &'a str) -> &'a str {
        self.services
            .accounts
            .users
            .get(&canonical(username))
            .and_then(|a| a.display_name.as_deref())
            .unwrap_or(username)
    }

    pub(crate) fn apply_player_identity(&self, id: i16, profile: &mut ConnectedPlayer) {
        if let Some(body) = self.bodies.get(&id) {
            profile.hours_survived = body.condition.hours_survived;
            profile.zombie_kills = body.condition.zombie_kills;
        }
        if let Some(player) = self.services.online.get(&id) {
            profile.cheats = super::player_cheats(&player.extra);
            profile.extra_info_flags = super::player_cheats(&player.admin_flags);
        }
        if let Some(colour) = self.speak_colours.get(&id) {
            profile.speak_colour = *colour;
        }
        profile.display_name = self.player_display_name(&profile.username).to_owned();
        if let Some((tag, colour)) = self.services.online.get(&id).and_then(|p| p.tag.as_ref()) {
            profile.tag_prefix.clone_from(tag);
            profile.tag_colour = *colour;
        }
        if let Some(&[show, pvp]) = self.services.group_sessions.faction_stats.get(&id) {
            profile.show_tag = show;
            profile.faction_pvp = pvp;
        }
    }

    pub(crate) fn authorize_packet(&mut self, id: i16, ordinal: u16) -> bool {
        let Some((name, required)) = crate::packet_checks::privileged_packet(ordinal) else {
            return true;
        };
        if self.has_capability(id, required) {
            return true;
        }
        if let Some(player) = self.services.online.get(&id).filter(|p| p.joined) {
            let actor = player.username.clone();
            self.validation_failure(id, &actor, "AntiCheatPermission", "Capability",
                &format!("{name}: no capability"));
        }
        false
    }

    pub(super) fn deny_player_stats(&mut self, id: i16, actor: &str) {
        self.validation_failure(id, actor, "AntiCheatPermission", "Capability", "ChangePlayerStats: no capability");
    }

    pub(crate) fn bypass_checksum(&self, id: i16) -> bool {
        !self.services.options.flag("DoLuaChecksum") || self.has_capability(id, "BypassLuaChecksum")
    }

    pub(crate) fn checksum_policy_enabled(&self) -> bool {
        self.services.options.int("AntiCheatChecksum") != 4
    }

    pub(crate) fn record_checksum_difference(&mut self, id: i16, flags: &[u8]) {
        let Some(player) = self.services.online.get(&id) else { return };
        let reason: String = ["Lua", "Script", "Anim"].into_iter().zip(flags)
            .filter_map(|(name, &ok)| (ok == 0).then_some(name)).collect();
        let mut next = self.services.accounts.clone();
        next.log(&canonical(&player.username), "LuaChecksum", &reason, "ChecksumPacket", 1);
        if let Err(e) = self.commit_accounts(next) {
            eprintln!("could not save checksum difference: {e}");
        }
    }

    pub(crate) fn checksum_timeout(&mut self, id: i16) {
        if let Some(player) = self.services.online.get(&id).filter(|p| p.joined) {
            let actor = player.username.clone();
            self.validation_failure(id, &actor, "AntiCheatChecksum", "ChecksumUpdate", "Different checksum");
        }
    }

    pub(super) fn validation_failure(&mut self, id: i16, actor: &str, option: &'static str, check: &'static str, reason: &str) {
        let policy = self.services.options.int(option);
        if policy == 4 || self.has_capability(id, "CantBeKickedByAnticheat") {
            return;
        }
        let action = match policy {
            1 => "Ban",
            2 => "Kick",
            _ => "Log",
        };
        let now = self.now_ms();
        let Some(player) = self.services.online.get_mut(&id).filter(|p| p.joined) else { return };
        let log_activity = player.validation.should_log(now);
        let (counter, threshold) = player.validation.report(option, check);
        let ping = player.latency;
        self.admin_chat_notice(&format!("Anti-cheat=\"{check}\" is triggered for connection=\"{actor}\" server-option=\"{option}\" reason=\"{reason}\" counter={counter}/{threshold} action=\"{action}\" ping={ping}"));
        let ban = counter >= threshold && policy == 1 && !self.has_capability(id, "CantBeBannedByAnticheat");
        let kick = counter >= threshold && policy == 2;
        if !log_activity && !ban && !kick {
            return;
        }
        let key = canonical(actor);
        let mut next = self.services.accounts.clone();
        if log_activity {
            next.log(&key, "SuspiciousActivity", reason, option, 1);
        }
        if ban {
            next.ban_account(
                key.clone(),
                Ban {
                    username: actor.to_owned(),
                    reason: reason.into(),
                },
            );
            next.log(&key, "Banned", reason, option, 1);
        } else if kick {
            if let Some(user) = next.users.get_mut(&key) {
                user.kicks = user.kicks.saturating_add(1);
            }
            next.log(&key, "Kicked", reason, option, 1);
        }
        if let Err(e) = self.commit_accounts(next) {
            eprintln!("could not save validation failure: {e}");
        }
        if kick || ban {
            self.kick_service_player(id, "UI_ValidationFailed");
        }
    }

    pub(super) fn change_player_stats(
        &mut self,
        sender: i16,
        bytes: &[u8],
    ) -> Option<()> {
        let mut r = Reader::new(bytes);
        let id = r.i16().ok()?;
        let target = self.services.online.get(&id).filter(|p| p.joined)?;
        let key = canonical(&target.username);
        if !self.has_capability(sender, "CanModifyPlayerStatsInThePlayerStatsUI")
            || self.effective_role(id).position > self.effective_role(sender).position
        {
            return None;
        }
        let display = r.utf().ok()?;
        let first = r.utf().ok()?;
        let last = r.utf().ok()?;
        let profession = r.utf().ok()?;
        let tag = r.utf().ok()?;
        let packed = r.u8().ok()?;
        let muted = packed & 1 != 0;
        let flags = [packed & 2 != 0, packed & 4 != 0];
        let [red, green, blue, _alpha] = r.i32().ok()?.to_le_bytes();
        let colour = [red, green, blue].map(|channel| f32::from(channel) / 255.0);
        r.finish().ok()?;
        if self.dead.contains(&id)
            || [&display, &first, &last, &tag]
                .iter()
                .any(|s| !s.is_empty() && !valid_text(s, 128))
            || !self.experience.has_profession(&profession)
        {
            return None;
        }
        // Keep the descriptor's gender, torso, skill boosts and voice intact.
        let old = self.descriptors.get(&id)?;
        let mut desc = Reader::new(old);
        let mut updated = desc.take(4).ok()?.to_vec();
        let old_first = desc.utf().ok()?;
        let old_last = desc.utf().ok()?;
        put_utf(&mut updated, &first);
        put_utf(&mut updated, &last);
        let torso = desc.utf().ok()?;
        put_utf(&mut updated, &torso);
        updated.extend_from_slice(desc.take(4).ok()?);
        let old_profession = desc.utf().ok()?;
        put_utf(&mut updated, &profession);
        updated.extend_from_slice(desc.take(desc.remaining()).ok()?);

        // ChangePlayerStatsPacket.processStats reports only the last changed
        // field in its order. Record success only after the linked write.
        let actor = &self.services.online.get(&sender)?.username;
        let old_display = self.player_display_name(&target.username);
        let audit = if muted != target.general_muted {
            let action = if muted { "Banned" } else { "Allowed" };
            Some(format!("{actor} {action} {display} from using /all chat"))
        } else if display != old_display {
            Some(format!(r#"{actor} Changed display name "{old_display}" to "{display}""#))
        } else if old_profession.strip_prefix("base:").unwrap_or(&old_profession)
            != profession.strip_prefix("base:").unwrap_or(&profession)
        {
            let label = self.experience.profession_label(&profession);
            Some(format!("{actor} Changed {display} profession to {label}"))
        } else if last != old_last {
            Some(format!("{actor} Changed {display} surname in {last}"))
        } else if first != old_first {
            Some(format!("{actor} Changed {display} forename in {first}"))
        } else {
            None
        };
        let mut accounts = self.services.accounts.clone();
        accounts.users.get_mut(&key)?.display_name =
            (!display.is_empty() && display != target.username).then_some(display);
        accounts.validate().ok()?;
        let account_write = StoreWrite::put(
            Key::Meta(ACCOUNTS_KEY.into()),
            serde_json::to_vec(&accounts).ok()?,
        );
        let body = self.bodies.get(&id)?;
        let old = self.descriptors.insert(id, updated)?;
        let profile = self.profile_write(id, body);
        if !profile.is_some_and(|p| {
            self.inventory
                .store_mut()
                .commit(&[account_write, p])
                .is_ok()
        }) {
            self.descriptors.insert(id, old);
            return None;
        }
        self.services.accounts = accounts;
        if let Some(message) = audit {
            self.append_server_log("admin.log", &message);
        }
        let online = self.services.online.get_mut(&id)?;
        online.tag = Some((tag, colour));
        online.general_muted = muted;
        self.services.group_sessions.faction_stats.insert(id, flags);
        let recipients: Vec<_> = self
            .services
            .online
            .iter()
            .filter_map(|(&other, p)| (other != sender && p.joined).then_some(other))
            .collect();
        for other in recipients {
            self.push(
                Target::Player(other),
                PacketType::ChangePlayerStats,
                bytes.to_vec(),
            );
        }
        Some(())
    }
}
