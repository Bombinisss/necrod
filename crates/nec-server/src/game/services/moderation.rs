use super::{
    Game,
    accounts::{Ban, valid_text, valid_username},
    canonical,
};

impl Game {
    pub(in crate::game) fn moderation_command(
        &mut self,
        caller: Option<i16>,
        line: &str,
    ) -> Option<String> {
        let mut removed = None;
        let reply = self.apply_moderation(caller, line, &mut removed)?;
        // Stock sends the private result before disconnect processing
        // publishes Safety storage to the staff channel.
        if let Some(id) = caller {
            self.service_chat_notice(id, &reply);
        }
        if let Some(id) = removed {
            self.session_gone(id);
        }
        Some(reply)
    }

    fn apply_moderation(
        &mut self,
        caller: Option<i16>,
        line: &str,
        removed: &mut Option<i16>,
    ) -> Option<String> {
        let line = line.trim().trim_start_matches('/');
        let verb = line.split_whitespace().next()?.to_ascii_lowercase();
        let kick = matches!(verb.as_str(), "kick" | "kickuser");
        let ban = verb == "banuser";
        let capability = match verb.as_str() {
            "kick" | "kickuser" => "KickUser",
            "banuser" | "unbanuser" | "banip" | "unbanip" | "banid" | "unbanid" => "BanUnbanUser",
            "addsteamid" | "removesteamid" => "ModifyNetworkUsers",
            _ => return None,
        };
        let actor = if let Some(id) = caller {
            let name = &self.services.online.get(&id)?.username;
            if !self.has_capability(id, capability) {
                let command = if line.len() > 4096 { &verb } else { line };
                return Some(format!(
                    "Player \"{name}\" has not right to execute \"{command}\" command"
                ));
            }
            name.clone()
        } else {
            "System".into()
        };
        if !kick && !ban && verb != "unbanuser" {
            let args = nec_game::commands::split_words(line);
            let arg = match args.as_slice() {
                [_, arg] if line.matches('"').count() % 2 == 0 && valid_text(arg, 4096) => Some(arg.as_str()),
                _ => None,
            };
            return Some(self.address_command(&actor, &verb, arg));
        }
        let usage = || {
            Some(format!(
                "Usage: {verb} username{}",
                if kick {
                    " [-r reason]"
                } else if ban {
                    " [-ip] [-r reason]"
                } else {
                    ""
                }
            ))
        };
        let args = nec_game::commands::split_words(line);
        let [_, name, flags @ ..] = args.as_slice() else {
            return usage();
        };
        if !valid_username(name) || line.matches('"').count() % 2 != 0 {
            return usage();
        }
        let ip = ban && flags.first().is_some_and(|s| s == "-ip");
        let reason = match &flags[usize::from(ip)..] {
            [] => "",
            [flag, reason] if (kick || ban) && flag == "-r" && valid_text(reason, 512) => reason,
            _ => return usage(),
        };
        let key = canonical(name);
        let target = self
            .service_connection(name)
            .filter(|id| !kick || self.services.online[id].username == *name);
        let mut next = self.services.accounts.clone();
        if kick {
            next.log(&key, "Kicked", reason, &actor, 1);
            let protected = target.is_some_and(|id| self.has_capability(id, "CantBeKickedByUser"));
            if target.is_some() && !protected {
                if let Some(user) = next.users.get_mut(&key) {
                    user.kicks = user.kicks.saturating_add(1);
                }
            }
            if self.commit_accounts(next).is_err() {
                return Some("Could not save user log.".into());
            }
            self.append_server_log("admin.log", &format!("{actor} kicked user {name}"));
            let Some(id) = target else {
                return Some(format!("User {name} doesn't exist."));
            };
            if protected {
                return Some("This user can't be kicked.".into());
            }
            let policy = if reason.is_empty() {
                "UI_Policy_Kick"
            } else {
                "UI_Policy_KickReason"
            };
            self.queue_service_disconnect(id, policy, reason);
            *removed = Some(id);
            if self.services.options.flag("BanKickGlobalSound") {
                self.play_at_every_player("RumbleThunder", Some(id));
            }
            return Some(format!("User {name} kicked."));
        }
        if next.role_for(name).has("CantBeBannedByUser") {
            return Some("This user can't be banned.".into());
        }
        if ban {
            let entry = Ban {
                username: name.clone(),
                reason: reason.into(),
            };
            if ip {
                let Some(id) = target.filter(|id| self.services.online[id].joined) else {
                    return Some(String::new());
                };
                next.banned_ips
                    .insert(self.services.online[&id].address, entry.clone());
            }
            next.ban_account(key.clone(), entry);
        } else {
            if caller.is_some_and(|id| !self.effective_role(id).may_release_to(next.default_user())) {
                return Some("You do not have sufficient rights to set this access level.".into());
            }
            next.unban_account(&key);
            if let Some(address) = next.banned_ips.iter().find_map(|(&address, entry)| {
                (canonical(&entry.username) == key).then_some(address)
            }) {
                next.banned_ips.remove(&address);
            }
        }
        next.log(&key, "Banned", reason, &actor, 1);
        if self.commit_accounts(next).is_err() {
            return Some("Could not save ban state.".into());
        }
        if let Some(id) = target.filter(|_| ban) {
            self.queue_service_disconnect(id, "You were banned", "");
            *removed = Some(id);
            if self.services.options.flag("BanKickGlobalSound") {
                self.play_at_every_player("Thunder", Some(id));
            }
        }
        let action = if ban { "banned" } else { "unbanned" };
        let message = format!("{actor} {action} user {name}");
        self.append_server_log("admin.log", &message);
        Some(message)
    }

    fn address_command(&mut self, actor: &str, verb: &str, arg: Option<&str>) -> String {
        if matches!(verb, "banid" | "unbanid") {
            return match (arg, verb) {
                (Some(_), _) => "Server is not in Steam mode",
                (None, "banid") => "Ban a SteamID. Use /banid SteamID",
                _ => "Unban a SteamID. Use /unbanid SteamID",
            }.into();
        }
        if matches!(verb, "banip" | "unbanip") {
            let ban = verb == "banip";
            let Some(ip) = arg.and_then(|s| s.parse::<std::net::Ipv4Addr>().ok()) else {
                return if ban { "Ban IP. Use /banip IP" } else { "Unban IP. Use /unbanip IP" }.into();
            };
            let address = std::net::IpAddr::V4(ip);
            let mut next = self.services.accounts.clone();
            // The address command affects future admission only. Existing users stay connected.
            if ban {
                next.banned_ips.entry(address).or_insert_with(|| Ban {
                    username: String::new(),
                    reason: String::new(),
                });
            } else {
                next.banned_ips.remove(&address);
            }
            if self.commit_accounts(next).is_err() {
                return "Could not save ban state.".into();
            }
            let note = if self.services.online.values().any(|p| p.address == address) {
                " (connection-type=UDPRakNet)"
            } else { "" };
            let action = if ban { "banned" } else { "unbanned" };
            let message = format!("{actor} {action} IP {ip}{note}");
            self.append_server_log("admin.log", &message);
            return message;
        }
        // Allowed IDs are persisted even on stock direct-IP servers. This does
        // not change the authentication mechanism of the current transport.
        let add = verb == "addsteamid";
        let Some(raw) = arg else {
            return if add {
                r#"Use this command to add a SteamID to a list of allowed SteamIDs on server. Use: /addSteamID "steamid""#
            } else {
                r#"Use this command to remove a SteamID from a list of allowed SteamIDs on server. Use: /removeSteamID "steamid""#
            }.into();
        };
        let id = raw.trim();
        if id.encode_utf16().count() < 2 || raw.encode_utf16().count() > 32
            || raw.contains([';', '@', '$', ',', '\\', '/', '.', '\'', '?', '"'])
            || (id != "admin" && (id.to_lowercase().starts_with("admin")
                || self.services.options.words.filter(id, "").1))
        {
            return format!(r#"Invalid steamID "{raw}""#);
        }
        let mut next = self.services.accounts.clone();
        let action = if add {
            if !next.allowed_steam_ids.insert(id.to_owned()) {
                return format!("SteamID {id} already exists in allowed SteamIDs");
            }
            "added to"
        } else {
            if !next.allowed_steam_ids.remove(id) {
                return format!("SteamID {id} doesn't exists in allowed SteamIDs");
            }
            "removed from"
        };
        if self.commit_accounts(next).is_err() {
            return "Could not save allowed SteamIDs.".into();
        }
        format!("SteamID {id} {action} allowed SteamIDs")
    }
}
