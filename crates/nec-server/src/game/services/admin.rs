use std::collections::{BTreeMap, VecDeque};
use std::io::Write;
use std::net::IpAddr;

use nec_proto::services::{put_f32, put_i16, put_i32, put_utf, Reader};
use nec_proto::PacketType::{self, *};
use serde::{Deserialize, Serialize};

use super::{
    accounts::{stock_token, timestamp, valid_text, Ban},
    canonical, save, Game, Target,
};

pub(super) const TICKETS_KEY: &str = "m7:tickets:v1";
const LOG_KINDS: &[&str] = &[
    "AdminLog",
    "Kicked",
    "Banned",
    "DupeItem",
    "LuaChecksum",
    "WarningPoint",
    "UnauthorizedPacket",
    "SuspiciousActivity",
];

#[derive(Default)]
pub(super) struct PvpEvents(VecDeque<PvpEvent>);

const PVP_SLOTS: usize = 10;

// PVPEventsPacket.write includes the client's display rows even on a request.
// Validate the shape, but only the clear flag can affect server history.
fn pvp_request(payload: &[u8]) -> Option<bool> {
    let mut read = Reader::new(payload);
    let clear = match read.u8().ok()? {
        0 => false,
        1 => true,
        _ => return None,
    };
    if payload.len() > 1 {
        if read.i32().ok()? != PVP_SLOTS as i32 {
            return None;
        }
        for _ in 0..PVP_SLOTS {
            for _ in 0..3 {
                read.utf().ok()?;
            }
            read.take(12).ok()?;
        }
    }
    read.finish().ok()?;
    Some(clear)
}

struct PvpEvent {
    at: String,
    attacker: String,
    target: String,
    position: (f32, f32, f32),
}

#[derive(Default, Clone, Deserialize, Serialize)]
pub(super) struct Tickets {
    roots: BTreeMap<i32, Ticket>,
    last_id: i32,
}

#[derive(Clone, Deserialize, Serialize)]
struct Ticket {
    author: String,
    message: String,
    id: i32,
    viewed: bool,
    answer: Option<Box<Ticket>>,
}

impl Ticket {
    fn write(&self, body: &mut Vec<u8>) {
        put_utf(body, &self.author);
        put_utf(body, &self.message);
        put_i32(body, self.id);
        body.push(u8::from(self.viewed));
    }
}

// GameServer.initClientCommandFilter prepends each rule. The last matching
// command or wildcard wins and filtering only affects the audit line.
fn log_command(filter: &str, module: &str, verb: &str) -> bool {
    filter.rsplit(';').find_map(|rule| {
        let allow = match rule.as_bytes().first()? {
            b'+' => true,
            b'-' => false,
            _ => return None,
        };
        let (name, action) = rule[1..].trim_end_matches('.').split_once('.')?;
        (name == module && !action.contains('.') && (action == "*" || action == verb))
            .then_some(allow)
    }).unwrap_or(true)
}

impl Game {
    pub(in crate::game) fn append_server_log(&self, file: &str, message: &str) {
        let Some(path) = self.services.options.path.as_ref() else { return };
        if message.len() > 4096 || message.chars().any(char::is_control) { return; }
        let result = std::fs::OpenOptions::new().create(true).append(true)
            .open(path.with_file_name(file))
            .and_then(|mut log| writeln!(log, "{} {message}", format_timestamp(timestamp())));
        if let Err(error) = result {
            eprintln!("m7: {file} write: {error}");
        }
    }

    pub(in crate::game) fn log_client_command(&self, actor: i16, command: &nec_proto::table::Command) {
        let Some(player) = self.services.online.get(&actor).filter(|p| p.joined) else { return };
        let Some(&(x, y, z)) = self.positions.get(&actor) else { return };
        let module = command.module.as_str();
        let verb = command.verb.as_str();
        if log_command(self.services.options.value("ClientCommandFilter"), module, verb) {
            self.append_server_log("cmd.log", &format!("{actor} \"{}\" {module}.{verb} @ {},{},{}",
                player.username, x.floor(), y.floor(), z.floor()));
        }
        if (module, verb) == ("ISLogSystem", "writeLog") {
            // Only the two stock Lua sinks are client writable. Never use a
            // client-provided filename or allow additional lines in a record.
            let file = match command.text("loggerName") {
                Some("PerkLog") => "PerkLog.log",
                Some("ClientActionLog") => "ClientActionLog.log",
                _ => return,
            };
            if let Some(message) = command.text("logText") {
                self.append_server_log(file, message);
            }
        }
    }

    pub(in crate::game) fn key_command(&mut self, caller: Option<i16>, line: &str) -> Option<String> {
        use nec_game::inventory::ItemEdit;
        use nec_proto::inventory::ContainerId;

        let line = line.trim().trim_start_matches('/');
        if !line.split_whitespace().next()?.eq_ignore_ascii_case("addkey") {
            return None;
        }
        if let Some(id) = caller {
            if !self.has_capability(id, "AddItem") {
                let actor = &self.services.online.get(&id)?.username;
                let command = if line.len() > 4096 { "addkey" } else { line };
                return Some(format!("Player \"{actor}\" has not right to execute \"{command}\" command"));
            }
        }
        let usage = || Some("Usage: /addkey [username] keyID [name]".to_owned());
        if line.matches('"').count() % 2 != 0 {
            return usage();
        }
        let args = nec_game::commands::split_words(line);
        let digits = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
        let (user, number, label) = match &args[1..] {
            [user, number, labels @ ..] if digits(number) && labels.len() <= 1 =>
                (Some(user), number, labels.first()),
            [number, labels @ ..] if digits(number) && labels.len() <= 1 =>
                (None, number, labels.first()),
            _ => return usage(),
        };
        let Ok(lock) = number.parse::<i32>() else { return usage() };
        let target = match user {
            Some(name) => self.service_player(name),
            None if caller.is_none() => return Some("Pass username".into()),
            None => caller,
        };
        let Some(target) = target else { return Some("No such user".into()) };
        let name = self.services.online.get(&target)?.username.clone();
        if self.dead.contains(&target) || self.pending_player_deaths.contains_key(&target) {
            return Some(format!("User {name} not found."));
        }
        let id = self.inventory.allocate_container_id();
        let key = self.inventory.catalog().lookup("Base.Key1")
            .and_then(|registry| self.inventory.build_item(registry, id))
            .and_then(|item| item.with_key_id(lock));
        let Some(mut key) = key else { return Some("Could not construct Base.Key1.".into()) };
        if let Some(label) = label.filter(|label| !label.trim().is_empty()) {
            if label.chars().any(char::is_control) { return usage() }
            let mut units = 0;
            let label: String = label.chars().take_while(|ch| {
                units += ch.len_utf16();
                units <= 256
            }).collect();
            key = key.with_display_name(&label)?;
        }
        let edit = ItemEdit {
            container: ContainerId::PlayerInventory { player: target },
            remove: None,
            insert: Some(key),
        };
        let Ok(committed) = self.inventory.commit_item_edits(&[edit], Vec::new()) else {
            return Some("Could not save inventory.".into());
        };
        self.send_medical_edits(target, committed);
        eprintln!("admin: {caller:?} granted key {lock} to {name}");
        Some(format!("Key Base.Key1:zombie.inventory.types.Key@{id:x} Added in {name}'s inventory."))
    }

    pub(in crate::game) fn item_command(&mut self, caller: Option<i16>, line: &str) -> Option<String> {
        use nec_game::inventory::ItemEdit;
        use nec_proto::inventory::ContainerId;

        let line = line.trim().trim_start_matches('/');
        if !line.split_whitespace().next()?.eq_ignore_ascii_case("additem") {
            return None;
        }
        if let Some(id) = caller.filter(|&id| !self.has_capability(id, "AddItem")) {
            let name = &self.services.online.get(&id)?.username;
            let command = if line.len() > 4096 { "additem" } else { line };
            return Some(format!(r#"Player "{name}" has not right to execute "{command}" command"#));
        }
        let args = nec_game::commands::split_words(line);
        let usage = "Usage: additem [username] item [count]";
        let (target, item, count) = match &args[1..] {
            [item] => (caller, item, 1),
            [item, count] if count.bytes().all(|c| c.is_ascii_digit()) => {
                let Ok(count) = count.parse::<u32>() else { return Some(usage.into()) };
                (caller, item, count)
            }
            [name, item] => (self.service_player(name), item, 1),
            [name, item, count] => {
                let Ok(count) = count.parse::<u32>() else { return Some(usage.into()) };
                (self.service_player(name), item, count)
            }
            _ => return Some(usage.into()),
        };
        let Some(target) = target else {
            let implicit = args.len() == 2 || (args.len() == 3 && args[2].parse::<u32>().is_ok());
            return Some(if implicit { "Pass username" } else { "No such user" }.into());
        };
        let name = self.services.online.get(&target)?.username.clone();
        if self.dead.contains(&target) || self.pending_player_deaths.contains_key(&target) {
            return Some(format!("User {name} not found."));
        }
        let Some(registry) = self.inventory.catalog().lookup(item) else {
            return Some(format!("Item {item} doesn't exist."));
        };
        let mut edits = Vec::new();
        for _ in 0..count.min(100) {
            let id = self.inventory.allocate_container_id();
            let Some(record) = self.inventory.build_item(registry, id) else {
                return Some(format!("Could not construct {item}."));
            };
            edits.push(ItemEdit {
                container: ContainerId::PlayerInventory { player: target },
                remove: None,
                insert: Some(record),
            });
        }
        let Ok(committed) = self.inventory.commit_item_edits(&edits, Vec::new()) else {
            return Some("Could not save inventory.".into());
        };
        // AddItemInInventory writes the online ID and unsized item records.
        let mut packet = Vec::new();
        put_i16(&mut packet, target);
        put_i16(&mut packet, committed.len() as i16);
        for edit in committed {
            packet.extend_from_slice(edit.insert.as_ref().expect("insert-only grant").as_bytes());
        }
        self.push(Target::Player(target), AddItemInInventory, packet);
        let actor = caller.and_then(|id| self.services.online.get(&id))
            .map_or("admin", |p| p.username.as_str());
        self.append_server_log("admin.log", &format!("{actor} added item {item} in {name}'s inventory"));
        eprintln!("admin: {caller:?} granted {} {item} to {name}", edits.len());
        Some(format!("Item {item} Added in {name}'s inventory."))
    }

    pub(crate) fn on_admin_packet(&mut self, id: i16, kind: PacketType, payload: &[u8]) {
        let Some(actor) = self
            .services
            .online
            .get(&id)
            .filter(|p| p.joined || kind == ScoreboardUpdate)
            .map(|p| p.username.clone())
        else {
            return;
        };
        let required = match kind {
            ChangePlayerStats => "CanSeePlayersStats",
            PlayerXp => "CanModifyPlayerStatsInThePlayerStatsUI",
            SyncPlayerStats => "CanModifyBodyStats",
            RequestNetworkUsers => "SeeNetworkUsers",
            NetworkUserAction => "ModifyNetworkUsers",
            BanUnbanUserAction | ViewBannedIPs | ViewBannedSteamIDs => "BanUnbanUser",
            TeleportUserAction => "TeleportPlayerToAnotherPlayer",
            TeleportToHimUserAction => "TeleportToPlayer",
            RequestUserLog => "ReadUserLog",
            AddUserlog | AddWarningPoint => "AddUserlog",
            RemoveUserlog => "WorkWithUserlog",
            PVPEvents => "PVPLogTool",
            ViewedTicket | RemoveTicket => "AnswerTickets",
            AddTicket | ViewTickets | ScoreboardUpdate => "LoginOnServer",
            _ => return,
        };
        if !self.has_capability(id, required) {
            if kind == ChangePlayerStats {
                self.deny_player_stats(id, &actor);
            }
            return;
        }
        match kind {
            SyncPlayerStats => {
                self.edit_body_stats(id, payload);
            }
            PlayerXp => {
                self.edit_player_trait(id, payload);
            }
            ChangePlayerStats => {
                self.change_player_stats(id, payload);
            }
            ScoreboardUpdate if payload.is_empty() => self.send_scoreboard(id),
            RequestNetworkUsers if payload.is_empty() => self.send_network_users(id),
            ViewBannedIPs | ViewBannedSteamIDs if payload.is_empty() => self.send_bans(id, kind),
            NetworkUserAction => {
                self.network_user_action(id, &actor, payload);
            }
            BanUnbanUserAction => {
                self.ban_action(id, &actor, payload);
            }
            TeleportUserAction | TeleportToHimUserAction => {
                self.admin_teleport(id, kind, payload);
            }
            RequestUserLog | AddUserlog | RemoveUserlog | AddWarningPoint => {
                self.user_log_action(id, &actor, kind, payload);
            }
            PVPEvents => {
                if let Some(clear) = pvp_request(payload) {
                    if clear {
                        self.services.pvp_events.0.clear();
                    }
                    self.send_pvp_events(id);
                }
            }
            AddTicket | ViewedTicket | ViewTickets | RemoveTicket => {
                self.ticket_action(id, &actor, kind, payload);
            }
            _ => {}
        }
    }

    pub(crate) fn set_services_world_name(&mut self, name: String) {
        self.services.world_name = name;
    }

    pub(crate) fn record_latency(&mut self, id: i16, milliseconds: i16) {
        if let Some(player) = self.services.online.get_mut(&id) {
            player.latency = milliseconds;
        }
    }

    fn send_scoreboard(&mut self, id: i16) {
        let see_all = self.has_capability(id, "SeePlayersConnected");
        let own_only = !see_all && self.services.options.flag("DisableScoreboard");
        let hide_admins = !see_all && self.services.options.flag("HideAdminsInPlayerList");
        let mut body = vec![0; 4];
        let mut count = 0i32;
        for (&other, player) in &self.services.online {
            if !player.joined || (own_only && other != id)
                || (hide_admins && self.has_capability(other, "HideFromSteamUserList"))
            {
                continue;
            }
            for (slot, name) in self.roster_names(other, &player.username).enumerate() {
                // A local alias is not an account lookup key.
                let display = if slot == 0 { self.player_display_name(name) } else { name };
                put_utf(&mut body, if see_all { name } else { display });
                put_utf(&mut body, display);
                put_i16(&mut body, player.latency);
                count += 1;
            }
        }
        body[..4].copy_from_slice(&count.to_be_bytes());
        let target = if self.services.online[&id].joined {
            Target::Player(id)
        } else {
            Target::Connection(id)
        };
        self.push(target, ScoreboardUpdate, body);
    }

    fn send_network_users(&mut self, id: i16) {
        if !self.has_capability(id, "SeeNetworkUsers") {
            return;
        }
        let state = &self.services.accounts;
        // The stock NetworkUsersPacket extends RolesPacket and writes its body first.
        let mut body = state.snapshot();
        put_i32(&mut body, state.users.len() as i32);
        for (key, account) in &state.users {
            let online = self
                .service_connection(&account.username)
                .and_then(|player| self.services.online.get(&player));
            let connected = online.is_some();
            // NetworkUser.getFirstBannedIPForUser looks up the named account,
            // even after disconnect. Other users may share its last address.
            let ip = state.banned_ips.iter().find_map(|(&address, ban)| {
                (canonical(&ban.username) == *key).then_some(address)
            });
            put_utf(&mut body, &self.services.world_name);
            put_utf(&mut body, &account.username);
            let last = format_timestamp(account.last_connection);
            put_utf(&mut body, &last);
            put_utf(&mut body, &state.role_for(key).name);
            body.push(0); // NetworkUser.AuthType.password (not Login authType)
            put_utf(&mut body, ""); // Steam admission is deferred
            put_utf(&mut body, account.display_name.as_deref().unwrap_or(&account.username));
            body.extend([u8::from(connected), u8::from(connected)]); // UDPRakNet = 1
            for total in state.user_counters(key) {
                put_i32(&mut body, total);
            }
            body.push(1);
            put_utf(&mut body, &ip.map(|ip| ip.to_string()).unwrap_or_default());
            put_utf(&mut body, "");
            put_i16(&mut body, online.map_or(0, |p| p.latency));
        }
        self.push(Target::Player(id), NetworkUsers, body);
    }

    pub(in crate::game) fn access_level_command(
        &mut self,
        caller: Option<i16>,
        line: &str,
    ) -> Option<String> {
        let line = line.trim().trim_start_matches('/');
        let verb = line.split_whitespace().next()?.to_ascii_lowercase();
        if !matches!(verb.as_str(), "grantadmin" | "removeadmin" | "setaccesslevel") {
            return None;
        }
        if let Some(id) = caller {
            if !self.has_capability(id, "ChangeAccessLevel") {
                let actor = &self.services.online.get(&id)?.username;
                let command = if line.len() > 4096 { &verb } else { line };
                return Some(format!("Player \"{actor}\" has not right to execute \"{command}\" command"));
            }
        }
        let args = nec_game::commands::split_words(line);
        let usage = || Some(format!("Usage: /{verb} username{}",
            if verb == "setaccesslevel" { " role" } else { "" }));
        // Stock 42.22.2 looks up the empty string for both legacy forms.
        // No stock role has that name. Explicit "user" demotes successfully.
        let (name, requested) = match (verb.as_str(), args.as_slice()) {
            ("grantadmin", [_, name]) => (name, "admin"),
            ("removeadmin", [_, name]) => (name, ""),
            ("setaccesslevel", [_, name, role]) => (name, if role == "none" { "" } else { role.trim() }),
            _ => return usage(),
        };
        if !super::accounts::valid_username(name) || line.matches('"').count() % 2 != 0
            || requested.len() > 64 || requested.chars().any(char::is_control)
        {
            return usage();
        }
        let accounts = &self.services.accounts;
        let Some(role) = accounts.role(requested).filter(|r| r.name == requested) else {
            return Some(format!("Access Level '{requested}' unknown, list of access level: {}", accounts.role_names()));
        };
        let key = super::canonical(name);
        // Role changes cannot provision an identity or reclaim a removed user.
        if !accounts.users.get(&key).is_some_and(|user| user.username == *name) {
            return Some(format!("User \"{name}\" is not in the whitelist, use /adduser first"));
        }
        if caller.is_some_and(|id| !self.may_administer(id, &key)
            || !self.effective_role(id).may_delegate(role))
        {
            return Some("You do not have sufficient rights to set this access level.".into());
        }
        let previous = accounts.clone();
        let mut next = previous.clone();
        next.users.get_mut(&key)?.role = requested.to_owned();
        if self.commit_accounts(next).is_err() {
            return Some("Account change failed.".into());
        }
        let actor = caller.and_then(|id| self.services.online.get(&id))
            .map_or_else(|| "admin".to_owned(), |p| p.username.clone());
        self.finish_role_grant(&previous, &actor, name);
        Some(format!("User {name} is now {requested}"))
    }

    // Both /setaccesslevel and the Users list call GameServer.changeRole.
    // Log the operator action, not an incident against the target's account.
    fn finish_role_grant(&mut self, previous: &super::accounts::Accounts, actor: &str, name: &str) {
        let role = self.services.accounts.role_for(name);
        let same = role == previous.role_for(name);
        self.append_server_log("admin.log", &format!(
            "{actor} granted {} access level on {name}", role.name
        ));
        self.role_updates(previous);
        // Even a repeat assignment refreshes the delay and both snapshots.
        // Never re-grant powers the player has turned off in this role.
        if same {
            if let Some(id) = self.service_player(name) {
                self.role_changed_at(id, self.now_ms());
                self.publish_role_state(id, true);
            }
        }
    }

    fn may_administer(&self, actor: i16, key: &str) -> bool {
        let Some(account) = self.services.accounts.users.get(key) else {
            return false;
        };
        self.services
            .accounts
            .role(&account.role)
            .is_some_and(|role| self.effective_role(actor).position >= role.position)
    }

    fn network_user_action(&mut self, id: i16, actor: &str, payload: &[u8]) -> Option<()> {
        let (action, username, argument) = decode_action(payload)?;
        let key = canonical(&username);
        if action != 0 && !self.may_administer(id, &key) {
            return None;
        }
        let previous = self.services.accounts.clone();
        let mut next = previous.clone();
        let reason = match action {
            0 => {
                let token = (!argument.is_empty())
                    .then(|| stock_token(&argument))
                    .transpose()
                    .ok()?;
                next.add_remote_account(&username, token.as_deref()).ok()?;
                None
            }
            1 if argument.is_empty() && key != canonical(actor) => {
                next.users.remove(&key)?;
                next.logs.remove(&key);
                next.retired.insert(key.clone());
                Some("Your account was removed.")
            }
            2 if argument.is_empty() => {
                next.users.get_mut(&key)?.totp_secret = None;
                None
            }
            3 if argument.is_empty() => {
                next.users.get_mut(&key)?.reset_password();
                Some("Your password was reset.")
            }
            4 => {
                let user = next.users.get_mut(&key)?;
                // Explicit recovery state can only be cleared by trusted provisioning.
                if user.requires_recovery() {
                    return None;
                }
                user.set_password(Some(&argument)).ok()?;
                Some("Your password changed.")
            }
            5 if self.has_capability(id, "ChangeAccessLevel") => {
                let role = next.role(&argument)?;
                if !self.effective_role(id).may_delegate(role) {
                    return None;
                }
                let role = role.name.clone();
                next.users.get_mut(&key)?.role = role;
                None
            }
            _ => return None,
        };
        if action == 1 {
            self.commit_account_removal(next, &previous.users.get(&key)?.username).ok()?;
        } else {
            self.commit_accounts(next).ok()?;
        }
        // NetworkUserActionPacket does not add incidents to the user's
        // history. Audit the operation separately, never its credential.
        if let Some(operation) = [
            "created account",
            "deleted account",
            "reset TOTP secret for",
            "reset password for",
            "changed password for",
        ].get(usize::from(action)) {
            self.append_server_log("admin.log", &format!("{actor} {operation} {username}"));
        }
        if let Some(reason) = reason {
            if let Some(target) = self.service_connection(&key) {
                self.kick_service_player(target, reason);
            }
        }
        if action == 5 {
            self.finish_role_grant(&previous, actor, &username);
        } else {
            self.role_updates(&previous);
        }
        self.send_network_users(id);
        Some(())
    }

    fn ban_action(&mut self, id: i16, actor: &str, payload: &[u8]) -> Option<()> {
        let (action, username, reason) = decode_action(payload)?;
        if !reason.is_empty() && !valid_text(&reason, 512) {
            return None;
        }
        let key = canonical(&username);
        let target = self.service_connection(&username);
        let mut next = self.services.accounts.clone();
        let actor_key = canonical(actor);
        let account_action = matches!(action, 0..=4);
        if account_action && (key == actor_key || !self.may_administer(id, &key)) {
            return None;
        }
        let target_name = next
            .users
            .get(&key)
            .map_or_else(|| username.clone(), |user| user.username.clone());
        if action == 0 && !self.has_capability(id, "KickUser") {
            return None;
        }
        let ban = Ban {
            username: target_name,
            reason: reason.clone(),
        };
        let mut disconnect = None;
        let mut list = None;
        let result = match action {
            0 => {
                let player = target?;
                let user = next.users.get_mut(&key)?;
                user.kicks = user.kicks.saturating_add(1);
                let policy = if reason.is_empty() { "UI_Policy_Kick" } else { "UI_Policy_KickReason" };
                disconnect = Some((player, policy, reason.as_str()));
                "Kicked"
            }
            1 | 3 => {
                if next.role_for(&username).has("CantBeBannedByUser") {
                    return None;
                }
                if action == 3 {
                    // BanUserByIP ties future address admission to the selected
                    // account. Other already connected users keep their sessions.
                    let player = self.services.online.get(&target?)?;
                    if !player.joined {
                        return None;
                    }
                    next.banned_ips.entry(player.address).or_insert_with(|| ban.clone());
                }
                next.ban_account(key.clone(), ban);
                disconnect = target.map(|player| (player, "You were banned", ""));
                "Account banned"
            }
            2 | 4 => {
                if !self.effective_role(id).may_release_to(next.default_user()) {
                    return None;
                }
                // Both unban buttons operate after the target has disconnected.
                let count = next.banned_ips.len();
                next.banned_ips.retain(|_, entry| canonical(&entry.username) != key);
                if !next.unban_account(&key) && next.banned_ips.len() == count {
                    return None;
                }
                "Account unbanned"
            }
            5 => {
                next.banned_ips.remove(&username.parse::<IpAddr>().ok()?)?;
                list = Some(ViewBannedIPs);
                "IP unbanned"
            }
            6 | 7 => {
                let steam_id = username.parse::<u64>().ok()?;
                if !valid_steam_id(steam_id) {
                    return None;
                }
                if action == 6 {
                    next.banned_steam_ids.insert(steam_id, ban);
                } else {
                    next.banned_steam_ids.remove(&steam_id)?;
                }
                list = Some(ViewBannedSteamIDs);
                if action == 6 {
                    "Steam ID banned"
                } else {
                    "Steam ID unbanned"
                }
            }
            _ => return None,
        };
        // A standalone IP can also be the literal name of a different
        // account. Never attach address maintenance to its user history.
        if account_action {
            let kind = if action == 0 { "Kicked" } else { "Banned" };
            next.log(&key, kind, &reason, actor, 1);
        } else if action != 5 {
            let detail = format!("{result} {reason}").trim_end().to_owned();
            let kind = if action == 6 { "Banned" } else { "AdminLog" };
            next.log(&key, kind, &detail, actor, 1);
        }
        self.commit_accounts(next).ok()?;
        if account_action {
            let operation = match action {
                0 => "kicked",
                1 | 3 => "banned",
                _ => "unbanned",
            };
            self.append_server_log("admin.log", &format!("{actor} {operation} user {username}"));
        } else if action == 5 {
            self.append_server_log("admin.log", &format!("{actor} unbanned IP {username}"));
        }
        if let Some((player, description, message)) = disconnect {
            self.queue_service_disconnect(player, description, message);
            self.session_gone(player);
        }
        if let Some(list) = list {
            self.send_bans(id, list);
        }
        self.send_network_users(id);
        Some(())
    }

    fn send_bans(&mut self, id: i16, kind: PacketType) {
        if !self.has_capability(id, "BanUnbanUser") {
            return;
        }
        let mut body = Vec::new();
        if kind == ViewBannedIPs {
            put_i32(&mut body, self.services.accounts.banned_ips.len() as i32);
            for (ip, ban) in &self.services.accounts.banned_ips {
                put_utf(&mut body, &ban.username);
                put_utf(&mut body, &ip.to_string());
                put_utf(&mut body, &ban.reason);
            }
        } else {
            put_i32(
                &mut body,
                self.services.accounts.banned_steam_ids.len() as i32,
            );
            for (steam, ban) in &self.services.accounts.banned_steam_ids {
                put_utf(&mut body, &steam.to_string());
                put_utf(&mut body, &ban.reason);
            }
        }
        self.push(Target::Player(id), kind, body);
    }

    fn admin_teleport(&mut self, id: i16, kind: PacketType, payload: &[u8]) -> Option<()> {
        let (action, username, arg) = decode_action(payload)?;
        if action != 0 || !arg.is_empty() {
            return None;
        }
        // GameServer.getPlayerByUserName is exact for panel actions. Resolve
        // actual accounts first and never choose between duplicate labels.
        let target = self.services.online.iter().find_map(|(&other, p)| {
            (p.username == username).then_some(other)
        }).or_else(|| {
            let mut matches = self.services.online.iter().filter_map(|(&other, p)| {
                (self.live_teleport_player(other) && self.player_display_name(&p.username) == username)
                    .then_some(other)
            });
            let one = matches.next()?;
            matches.next().is_none().then_some(one)
        })?;
        if !self.live_teleport_player(target) || !self.live_teleport_player(id) {
            return None;
        }
        let (subject, destination) = if kind == TeleportUserAction {
            (target, id)
        } else {
            (id, target)
        };
        let position = *self.positions.get(&destination)?;
        if self.teleport_service_player(subject, position) {
            // Both stock user-panel actions refresh the caller's roster.
            self.send_network_users(id);
        }
        Some(())
    }

    fn user_log_action(
        &mut self,
        id: i16,
        actor: &str,
        kind: PacketType,
        payload: &[u8],
    ) -> Option<()> {
        let mut read = Reader::new(payload);
        let key = canonical(&read.utf().ok()?);
        let account = self.services.accounts.users.get(&key)?;
        let username = account.username.clone();
        let mut next = self.services.accounts.clone();
        let mut warning = None;
        match kind {
            RequestUserLog => {}
            AddWarningPoint => {
                let reason = read.utf().ok()?;
                let points = read.i32().ok()?;
                if !valid_text(&reason, 1024)
                    || !(1..=1000).contains(&points)
                    || !self.may_administer(id, &key)
                {
                    return None;
                }
                next.log(&key, "WarningPoint", &reason, actor, points);
                warning = Some((points, reason));
            }
            AddUserlog | RemoveUserlog => {
                let ty = read.utf().ok()?;
                let message = read.utf().ok()?;
                if !LOG_KINDS.contains(&ty.as_str())
                    || !valid_text(&message, 1024)
                    || !self.may_administer(id, &key)
                {
                    return None;
                }
                if kind == AddUserlog {
                    next.log(&key, &ty, &message, actor, 1);
                } else {
                    next.logs
                        .get_mut(&key)?
                        .retain(|entry| entry.kind != ty || entry.text != message);
                }
            }
            _ => return None,
        }
        read.finish().ok()?;
        if kind == RequestUserLog {
            self.send_user_log(id, &username);
            return Some(());
        }
        let [warnings, _, kicks] = next.user_counters(&key);
        let target = next.users.get_mut(&key)?;
        target.warnings = warnings;
        target.kicks = kicks;
        self.commit_accounts(next).ok()?;
        if let Some((points, reason)) = warning {
            self.append_server_log("admin.log", &format!(
                "{actor} added {points} warning point(s) on {username}, reason:{reason}"
            ));
            if let Some(target) = self.service_player(&username) {
                let mut body = Vec::new();
                put_utf(&mut body, actor);
                put_utf(&mut body, &format!(" gave you {points} warning point(s), reason: {reason} "));
                self.push(Target::Player(target), WorldMessage, body);
            }
        }
        Some(())
    }

    fn send_user_log(&mut self, id: i16, username: &str) {
        let mut body = Vec::new();
        put_utf(&mut body, username);
        let entries = self
            .services
            .accounts
            .logs
            .get(&canonical(username))
            .map_or(&[][..], Vec::as_slice);
        put_i32(&mut body, entries.len() as i32);
        // RequestUserLogPacket preserves database order, including merged rows.
        for log in entries {
            for value in [
                username,
                &log.kind,
                &log.text,
                &log.actor,
                &format_timestamp(log.at),
            ] {
                put_utf(&mut body, value);
            }
            put_i32(&mut body, log.amount);
        }
        let counters = self.service_player(username)
            .and_then(|target| self.services.online.get(&target))
            .map(|peer| peer.validation.user_log_counters())
            .unwrap_or_default();
        put_i32(&mut body, counters.len() as i32);
        for (name, value) in counters {
            put_utf(&mut body, name);
            put_i32(&mut body, value);
        }
        self.push(Target::Player(id), RequestUserLog, body);
    }

    fn ticket_action(
        &mut self,
        id: i16,
        actor: &str,
        kind: PacketType,
        payload: &[u8],
    ) -> Option<()> {
        let mut read = Reader::new(payload);
        let staff = self.has_capability(id, "AnswerTickets");
        if kind == ViewTickets {
            let filter = read.utf().ok()?;
            read.finish().ok()?;
            self.send_tickets(id, if staff { &filter } else { actor });
            return Some(());
        }
        let mut next = self.services.tickets.clone();
        let mut notice = None;
        match kind {
            AddTicket => {
                // 42.23 always takes the author from the connection, including replies.
                let _claimed_author = read.utf().ok()?;
                let message = read.utf().ok()?;
                if !valid_text(&message, 4096) {
                    return None;
                }
                let parent = read.i32().ok()?;
                next.last_id = next.last_id.checked_add(1)?;
                let ticket = Ticket {
                    author: actor.to_owned(),
                    message,
                    id: next.last_id,
                    viewed: false,
                    answer: None,
                };
                if parent == -1 {
                    notice = Some(format!("user {actor} added a ticket <LINE> <LINE> {}", ticket.message));
                    next.roots.insert(ticket.id, ticket);
                } else if staff {
                    let root = next.roots.get_mut(&parent)?;
                    if root.answer.is_some() {
                        return None;
                    }
                    root.answer = Some(Box::new(ticket));
                } else {
                    return None;
                }
            }
            ViewedTicket if staff => {
                let author = read.utf().ok()?;
                let root = next.roots.get_mut(&read.i32().ok()?)?;
                if canonical(&author) != canonical(actor) {
                    return None;
                }
                root.viewed = true;
            }
            RemoveTicket if staff => {
                next.roots.remove(&read.i32().ok()?)?;
            }
            _ => return None,
        }
        read.finish().ok()?;
        save(self.inventory.store_mut(), TICKETS_KEY, &next).ok()?;
        self.services.tickets = next;
        if let Some(message) = &notice {
            let mut body = Vec::new();
            put_utf(&mut body, message);
            for _ in 0..3 {
                put_i32(&mut body, -1);
            }
            for recipient in self.staff_recipients(&["CanSeeMessageForAdmin", "AnswerTickets"]) {
                self.push(Target::Player(recipient), MessageForAdmin, body.clone());
            }
        }
        self.send_tickets(id, if notice.is_some() { actor } else { "" });
        Some(())
    }

    fn send_tickets(&mut self, id: i16, filter: &str) {
        let key = canonical(filter);
        let rows: Vec<_> = self
            .services
            .tickets
            .roots
            .values()
            .filter(|ticket| key.is_empty() || canonical(&ticket.author) == key)
            .collect();
        let mut body = Vec::new();
        put_i32(&mut body, rows.len() as i32);
        for ticket in rows {
            ticket.write(&mut body);
            body.push(u8::from(ticket.answer.is_some()));
            if let Some(answer) = &ticket.answer {
                answer.write(&mut body);
            }
        }
        self.push(Target::Player(id), ViewTickets, body);
    }

    fn staff_recipients(&self, caps: &[&str]) -> Vec<i16> {
        self.services
            .online
            .iter()
            .filter_map(|(&id, p)| (p.joined && caps.iter().any(|cap| self.has_capability(id, cap))).then_some(id))
            .collect()
    }

    pub(in crate::game) fn record_pvp(&mut self, attacker: i16, victim: i16) {
        let (Some(attacker), Some(target), Some(&position)) = (
            self.services.online.get(&attacker),
            self.services.online.get(&victim),
            self.positions.get(&attacker),
        ) else {
            return;
        };
        let event = PvpEvent {
            at: chrono::Local::now().format("%d-%m-%y %H:%M:%S%.3f").to_string(),
            attacker: attacker.username.clone(),
            target: target.username.clone(),
            position,
        };
        let summary = format!(
            "{} attacked {} at ({:.1}, {:.1}, {:.1})",
            event.attacker, event.target, position.0, position.1, position.2
        );
        self.log_pvp_message(&summary, &summary);
        let history = &mut self.services.pvp_events.0;
        history.push_front(event);
        history.truncate(PVP_SLOTS);
        for recipient in self.staff_recipients(&["PVPLogTool"]) {
            self.send_pvp_events(recipient);
        }
    }

    pub(in crate::game) fn log_safety(&mut self, id: i16, event: &str) {
        let Some(player) = self.services.online.get(&id).filter(|p| p.joined) else { return };
        let Some(&(x, y, z)) = self.positions.get(&id) else { return };
        let enabled = self.safety_state(id).enabled;
        let name = &player.username;
        self.log_pvp_message(
            &format!("Safety: \"{name}\" {event} {enabled}"),
            &format!("Safety: \"{name}\" ({},{},{}) {event} {enabled}", x.floor(), y.floor(), z.floor()),
        );
    }

    pub(super) fn log_pvp_message(&mut self, message: &str, detail: &str) {
        if self.services.options.flag("PVPLogToolChat") {
            self.admin_chat_notice(message);
        }
        if self.services.options.flag("PVPLogToolFile") {
            if let Some(path) = self
                .services
                .options
                .path
                .as_ref()
                .map(|p| p.with_file_name("pvp.log"))
            {
                let result = std::fs::OpenOptions::new()
                    .create(true)
                    .append(true)
                    .open(path)
                    .and_then(|mut log| writeln!(log, "{} {detail}", format_timestamp(timestamp())));
                if let Err(error) = result {
                    eprintln!("m7: PvP log write: {error}");
                }
            }
        }
    }

    fn send_pvp_events(&mut self, id: i16) {
        let events = &self.services.pvp_events.0;
        let mut body = vec![0];
        put_i32(&mut body, PVP_SLOTS as i32);
        for event in events {
            for text in [&event.at, &event.attacker, &event.target] {
                put_utf(&mut body, text);
            }
            let (x, y, z) = event.position;
            for value in [x, y, z] {
                put_f32(&mut body, value);
            }
        }
        // The client replaces rows in place. Empty rows clear stale entries.
        for _ in events.len()..PVP_SLOTS {
            body.extend_from_slice(&[0; 18]);
        }
        self.push(Target::Player(id), PVPEvents, body);
    }
}

fn decode_action(bytes: &[u8]) -> Option<(u8, String, String)> {
    let mut reader = Reader::new(bytes);
    let action = reader.u8().ok()?;
    let username = reader.utf().ok()?;
    let argument = reader.utf().ok()?;
    reader.finish().ok()?;
    valid_text(&username, 64).then_some((action, username, argument))
}

fn valid_steam_id(id: u64) -> bool {
    let universe = id >> 56;
    let account_type = (id >> 52) & 0x0f;
    let instance = (id >> 32) & 0x000f_ffff;
    universe == 1 && account_type == 1 && instance == 1 && id as u32 != 0
}

fn format_timestamp(timestamp: u64) -> String {
    if timestamp == 0 {
        return String::new();
    }
    chrono::DateTime::from_timestamp_millis(timestamp as i64).map_or_else(String::new, |time| {
        time.format("%Y-%m-%d %H:%M:%S").to_string()
    })
}
