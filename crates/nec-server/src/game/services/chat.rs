use std::collections::{BTreeMap, BTreeSet};

use nec_proto::services::{put_i16, put_i32, put_utf, Reader};
use nec_proto::PacketType;

use super::{
    accounts::{valid_text, Ban},
    canonical, Game, Target,
};

const GENERAL: i32 = 0;
const SAY: i32 = 1;
const SHOUT: i32 = 2;
const RADIO: i32 = 3;
const ADMIN: i32 = 4;
const SERVER: i32 = 5;
const STOCK_ORDER: [i32; 6] = [RADIO, SERVER, SAY, SHOUT, GENERAL, ADMIN];

#[derive(Default)]
pub(super) struct Chats {
    known: BTreeMap<i16, BTreeMap<i32, i32>>,
    private: BTreeMap<(i16, i16), i32>,
    groups: BTreeMap<(i32, String), i32>,
    last_id: i32,
}

impl Chats {
    fn allocate(&mut self) -> i32 {
        self.last_id = self
            .last_id
            .max(SERVER)
            .checked_add(1)
            .expect("chat ID capacity");
        self.last_id
    }
}

fn type_id(id: i32) -> i32 {
    match id {
        GENERAL => 0,
        SAY => 2,
        SHOUT => 3,
        RADIO => 6,
        ADMIN => 7,
        SERVER => 8,
        _ => 1,
    }
}

fn tab_id(ty: i32) -> i16 {
    i16::from(ty == 7)
}

impl Game {
    pub(super) fn admin_chat_notice(&mut self, text: &str) {
        let body = nec_proto::command::encode_chat_message(ADMIN, "Server", text);
        let members: Vec<_> = self.services.chat.known.iter()
            .filter_map(|(&id, chats)| {
                (chats.contains_key(&ADMIN) && self.has_capability(id, "AdminChat")).then_some(id)
            }).collect();
        for id in members {
            // Stock AdminChat uses ChatBase, without the two ServerChat flags.
            self.push(Target::Player(id), PacketType::ChatMessageToPlayer, body.clone());
        }
    }

    pub(in crate::game) fn announce_player_death(&mut self, target: i16, killer: (i16, u8)) {
        let Some(victim) = self.services.online.get(&target) else { return };
        let text = match self.services.online.get(&killer.0) {
            Some(player) if killer.1 == crate::game::CHARACTER_PLAYER => {
                let message = format!("Kill: \"{}\" killed \"{}\"", player.username, victim.username);
                self.log_pvp_message(&message, &message);
                message
            }
            _ => format!("{} is dead.", victim.username),
        };
        if self.services.options.flag("AnnounceDeath") {
            self.broadcast_server_notice(&text);
        }
    }

    pub(in crate::game) fn announce_animal_death(&mut self, actor: i16, name: &str) {
        if !self.services.options.flag("AnnounceAnimalDeath") {
            return;
        }
        let Some(player) = self.services.online.get(&actor) else { return };
        let message = format!("Kill: \"{}\" killed \"{}\"", player.username, name);
        self.log_pvp_message(&message, &message);
        self.broadcast_server_notice(&message);
    }

    fn broadcast_server_notice(&mut self, text: &str) {
        for id in self.services.chat.known.keys().copied().collect::<Vec<_>>() {
            self.service_chat_notice(id, text);
        }
    }

    // GameClient checks the deck, dice and maximum roll before sending.
    // GameServer handles these client commands before its admin command list.
    pub(in crate::game) fn handle_chat_game(&mut self, id: i16, user: &str, line: &str) -> bool {
        let line = line.trim_start_matches('/');
        let Some(verb) = line.split_whitespace().next() else { return false };
        let text = if verb.eq_ignore_ascii_case("card") {
            const RANKS: [&str; 13] = [
                "the Ace", "a Two", "a Three", "a Four", "a Five", "a Six", "a Seven",
                "an Eight", "a Nine", "a Ten", "the Jack", "the Queen", "the King",
            ];
            const SUITS: [&str; 4] = ["Clubs", "Diamonds", "Hearts", "Spades"];
            self.emit_chat_audio(id, "ChatDrawCard");
            let card = self.chat_rng.below(52) as usize;
            format!("{user} drew {} of {}", RANKS[card % 13], SUITS[card / 13])
        } else if verb.eq_ignore_ascii_case("roll") {
            let words = nec_game::commands::split_words(line);
            let sides = match words.as_slice() {
                [_, n] => n.parse::<i32>().ok(),
                _ => None,
            };
            if let Some(sides) = sides {
                self.emit_chat_audio(id, "ChatRollDice");
                let result = self.chat_rng.below(sides.max(0) as u32);
                format!("{user} rolls a {sides}-sided dice and obtains {result}")
            } else {
                self.services.help.description("Roll")
            }
        } else {
            return false;
        };
        // Stock parses the verb case-insensitively but tests the raw prefix for broadcast.
        if line.starts_with("roll") || line.starts_with("card") {
            self.broadcast_server_notice(&text);
        } else {
            self.service_chat_notice(id, &text);
        }
        true
    }

    pub(in crate::game) fn chat_command(&mut self, caller: Option<i16>, line: &str) -> Option<String> {
        let line = line.trim().trim_start_matches('/');
        let verb = line.split_whitespace().next()?.to_ascii_lowercase();
        let capability = match verb.as_str() {
            "list" | "clear" => "LoginOnServer",
            "players" => "SeePlayersConnected",
            "servermsg" => "DisplayServerMessage",
            _ => return None,
        };
        let author = if let Some(id) = caller {
            let username = &self.services.online.get(&id)?.username;
            if !self.has_capability(id, capability) {
                // Leave room for the translated refusal in the signed-length chat field.
                let line = if line.len() > 4096 { verb.as_str() } else { line };
                return Some(format!("Player \"{username}\" has not right to execute \"{line}\" command"));
            }
            username.clone()
        } else {
            "Server".to_owned()
        };
        let words = nec_game::commands::split_words(line);
        if verb == "clear" {
            if caller.is_none() {
                print!("{}", "\n".repeat(100));
                return Some("Console cleared".into());
            }
            return Some(format!("{}Console cleared", "<LINE>".repeat(50)));
        }
        if verb == "list" {
            return Some(match words.as_slice() {
                [_, subsystem] if subsystem.eq_ignore_ascii_case("animals") => self.animal_list(),
                [_, subsystem] if subsystem.len() <= 4096 => format!("Subsystem error: {subsystem}"),
                _ => "UI_ServerOptionDesc_List".into(),
            });
        }
        if verb == "players" {
            if words.len() != 1 {
                return Some("List all connected players".into());
            }
            let nl = if caller.is_some() { " <LINE> " } else { "\n" };
            let online = &self.services.online;
            let names: Vec<_> = online.iter()
                .flat_map(|(&id, player)| self.roster_names(id, &player.username))
                .collect();
            let mut list = format!("Players connected ({}): {nl}", names.len());
            for name in names {
                list.push('-');
                list.push_str(name);
                list.push_str(nl);
            }
            return Some(list);
        }
        if words.len() != 2 || line.matches('"').count() % 2 != 0 || !valid_text(&words[1], 4096) {
            return Some("Broadcast a message to all connected players. Use: /servermsg \"My Message\"".into());
        }
        let mut alert = nec_proto::command::encode_chat_message(SERVER, &author, &words[1]);
        alert.extend([1, u8::from(caller.is_none())]);
        let recipients: Vec<_> = self.services.chat.known.iter()
            .filter_map(|(&id, chats)| chats.contains_key(&SERVER).then_some(id))
            .collect();
        for id in recipients {
            self.push(Target::Player(id), PacketType::ChatMessageToPlayer, alert.clone());
        }
        Some("Message sent.".into())
    }

    pub(in crate::game) fn service_chat_notice(&mut self, id: i16, text: &str) {
        if self
            .services
            .chat
            .known
            .get(&id)
            .is_some_and(|chats| chats.contains_key(&SERVER))
        {
            // Long animal lists can outgrow the signed UTF length. Prefer whole rows.
            let mut rest = text;
            loop {
                let mut end = rest.len().min(i16::MAX as usize);
                while !rest.is_char_boundary(end) { end -= 1; }
                if end < rest.len() {
                    if let Some(newline) = rest[..end].rfind('\n') { end = newline + 1; }
                }
                let mut body = nec_proto::command::encode_chat_message(SERVER, "Server", &rest[..end]);
                body.extend([0, 1]); // no alert, server author
                self.push(Target::Player(id), PacketType::ChatMessageToPlayer, body);
                rest = &rest[end..];
                if rest.is_empty() { break; }
            }
        }
    }

    fn chat_enabled(&self, ty: i32) -> bool {
        if ty == 0 && !self.services.options.flag("GlobalChat") {
            return false;
        }
        let stream = match ty {
            0 => "all",
            1 => "w",
            2 => "s",
            3 => "y",
            4 => "f",
            5 => "sh",
            6 => "r",
            7 => "a",
            _ => return true,
        };
        self.services
            .options
            .value("ChatStreams")
            .split(',')
            // ChatUtility removes double quotes but treats spaces as literal.
            .any(|opt| opt.chars().filter(|&c| c != '"').eq(stream.chars()))
    }

    fn desired_chats(&self, id: i16) -> BTreeMap<i32, i32> {
        let mut desired = BTreeMap::new();
        for chat in STOCK_ORDER {
            // ChatServer.addDefaultChats joins even disabled channels. Options
            // gate sending, whereas roles and group membership gate joining.
            if chat != ADMIN || self.has_capability(id, "AdminChat") {
                desired.insert(chat, type_id(chat));
            }
        }
        for (&(left, right), &chat) in &self.services.chat.private {
            if left == id || right == id {
                desired.insert(chat, 1);
            }
        }
        for ((ty, name), chat) in &self.services.chat.groups {
            if self.group_chat_member(id, *ty, name) {
                desired.insert(*chat, *ty);
            }
        }
        desired
    }

    fn join_chat_body(&self, chat: i32, ty: i32) -> Vec<u8> {
        if let Some((_, body)) = nec_proto::join::chat_setup()
            .into_iter()
            .find(|(kind, body)| {
                *kind == PacketType::PlayerJoinChat && body[6..10] == chat.to_be_bytes()
            })
        {
            return body;
        }
        let mut body = Vec::new();
        put_i32(&mut body, ty);
        put_i16(&mut body, tab_id(ty));
        put_i32(&mut body, chat);
        body.push(0); // stock defaults for customSettings = false
        if ty == 1 {
            if let Some((&(left, right), _)) = self
                .services
                .chat
                .private
                .iter()
                .find(|(_, &value)| value == chat)
            {
                put_utf(&mut body, &self.services.online[&left].username);
                put_utf(&mut body, &self.services.online[&right].username);
            }
        }
        body
    }

    pub(crate) fn initial_chat(&mut self, id: i16) -> Vec<(PacketType, Vec<u8>)> {
        if self.services.chat.known.contains_key(&id) {
            return Vec::new();
        }
        let desired = self.desired_chats(id);
        let mut packets = vec![nec_proto::join::chat_setup().remove(0)];
        for chat in STOCK_ORDER
            .into_iter()
            .chain(desired.keys().copied().filter(|chat| *chat > SERVER))
        {
            if let Some(&ty) = desired.get(&chat) {
                packets.push((PacketType::PlayerJoinChat, self.join_chat_body(chat, ty)));
                packets.push((PacketType::AddChatTab, tab_id(ty).to_be_bytes().to_vec()));
            }
        }
        packets.push((PacketType::PlayerConnectedToChat, Vec::new()));
        self.services.chat.known.insert(id, desired);
        packets
    }

    pub(super) fn reconcile_chats(&mut self) {
        let ids = self.services.chat.known.keys().copied().collect();
        self.reconcile_chat_members(ids);
    }

    fn reconcile_chat_members(&mut self, ids: Vec<i16>) {
        for id in ids {
            let desired = self.desired_chats(id);
            let previous = self
                .services
                .chat
                .known
                .insert(id, desired.clone())
                .unwrap_or_default();
            let previous_tabs: BTreeSet<_> = previous.values().map(|&ty| tab_id(ty)).collect();
            let desired_tabs: BTreeSet<_> = desired.values().map(|&ty| tab_id(ty)).collect();
            for (&chat, &ty) in &previous {
                if !desired.contains_key(&chat) {
                    let mut body = chat.to_be_bytes().to_vec();
                    put_i32(&mut body, ty);
                    self.push(Target::Player(id), PacketType::PlayerLeaveChat, body);
                }
            }
            for tab in previous_tabs.difference(&desired_tabs) {
                self.push(
                    Target::Player(id),
                    PacketType::RemoveChatTab,
                    tab.to_be_bytes().to_vec(),
                );
            }
            for (&chat, &ty) in &desired {
                if !previous.contains_key(&chat) {
                    self.push(
                        Target::Player(id),
                        PacketType::PlayerJoinChat,
                        self.join_chat_body(chat, ty),
                    );
                }
            }
            for tab in desired_tabs.difference(&previous_tabs) {
                self.push(
                    Target::Player(id),
                    PacketType::AddChatTab,
                    tab.to_be_bytes().to_vec(),
                );
            }
        }
    }

    pub(super) fn forget_chat_player(&mut self, id: i16) {
        self.services.chat.known.remove(&id);
        // A departure changes only the other ends of this player's whispers.
        // Rebuilding every user's channels for each exit stalls unrelated live
        // traffic during a mass disconnect. Group membership survives logout.
        let mut affected = Vec::new();
        let chats = &mut self.services.chat;
        chats.private.retain(|&(left, right), _| {
            let other = if left == id {
                right
            } else if right == id {
                left
            } else {
                return true;
            };
            if chats.known.contains_key(&other) {
                affected.push(other);
            }
            false
        });
        affected.sort_unstable();
        self.reconcile_chat_members(affected);
    }

    pub(super) fn new_group_chat(&mut self, ty: i32, name: String) {
        let chat = self.services.chat.allocate();
        self.services.chat.groups.insert((ty, name), chat);
    }

    pub(super) fn remove_group_chat(&mut self, ty: i32, name: String) -> Option<i32> {
        self.services.chat.groups.remove(&(ty, name))
    }

    pub(super) fn rename_group_chat(&mut self, ty: i32, old: String, new: String) {
        if let Some(chat) = self.remove_group_chat(ty, old) {
            self.services.chat.groups.insert((ty, new), chat);
        }
    }

    pub(crate) fn on_chat(&mut self, id: i16, kind: PacketType, bytes: &[u8]) {
        if !self.has_login(id) {
            return;
        }
        match kind {
            PacketType::ChatMessageFromPlayer => {
                self.chat_message(id, bytes);
            }
            PacketType::PlayerStartPMChat => {
                self.private_chat(id, bytes);
            }
            _ => {}
        }
    }

    fn private_chat(&mut self, id: i16, bytes: &[u8]) -> Option<()> {
        let mut read = Reader::new(bytes);
        let author = read.utf().ok()?;
        let destination = read.utf().ok()?;
        read.finish().ok()?;
        if !self.chat_enabled(1)
            || canonical(&author) != canonical(&self.services.online.get(&id)?.username)
            || !valid_text(&destination, 48)
        {
            return None;
        }
        let Some(other) = self
            .service_player(&destination)
            .filter(|&other| id != other)
        else {
            let mut body = Vec::new();
            put_utf(&mut body, &destination);
            self.push(Target::Player(id), PacketType::PlayerNotFound, body);
            return Some(());
        };
        let pair = (id.min(other), id.max(other));
        if !self.services.chat.private.contains_key(&pair) {
            let chat = self.services.chat.allocate();
            self.services.chat.private.insert(pair, chat);
        }
        self.reconcile_chats();
        Some(())
    }

    fn chat_message(&mut self, id: i16, bytes: &[u8]) -> Option<()> {
        let player = self.services.online.get(&id)?.username.clone();
        if self.services.online.get(&id)?.muted {
            return None;
        }
        let mut read = Reader::new(bytes);
        let chat = read.i32().ok()?;
        let ty = *self.services.chat.known.get(&id)?.get(&chat)?;
        if ty == 0 && self.services.online.get(&id)?.general_muted {
            return None;
        }
        let author = read.utf().ok()?;
        let text = read.utf().ok()?;
        if !self.chat_enabled(ty)
            || canonical(&player) != canonical(&author)
            || !valid_text(&text, 4096)
            // ISChat creates its text box with the configured limit once.
            // A live edit does not shrink existing boxes. Retain the stock
            // upper bound and the independent byte bound for incoming text.
            || text.encode_utf16().count() > 1024
        {
            return None;
        }
        // The server stream is server-authored. Hardware-backed radio is M8.
        if matches!(ty, 6 | 8) || (ty == 0 && read.bool().ok()?) {
            return None;
        }
        read.finish().ok()?;
        let options = &self.services.options;
        let filtered = options.words.filter(&text, options.value("BadWordReplacement"));
        let disconnect = if filtered.is_some() {
            self.apply_word_policy(id, &player, &text)?
        } else {
            None
        };
        let message = filtered.as_deref().unwrap_or(&text);
        let mut body = chat.to_be_bytes().to_vec();
        put_utf(&mut body, &player);
        // Never wrap a signed short or send the original on replacement overflow.
        put_utf(&mut body, if message.len() <= i16::MAX as usize { message } else { "[HIDDEN]" });
        if ty == 0 {
            body.push(0);
        }
        let peers: Vec<_> = self
            .services
            .chat
            .known
            .iter()
            .filter_map(|(&other, chats)| {
                (other != id && chats.contains_key(&chat) && self.chat_range(id, other, ty))
                    .then_some(other)
            })
            .collect();
        for other in peers {
            self.push(
                Target::Player(other),
                PacketType::ChatMessageToPlayer,
                body.clone(),
            );
        }
        // A kick/ban still delivers the censored chat to the original recipients.
        if let Some(policy) = disconnect {
            self.queue_service_disconnect(id, policy, "UI_ValidationFailed");
            self.session_gone(id);
        }
        Some(())
    }

    fn chat_range(&self, left: i16, right: i16, ty: i32) -> bool {
        let range = match ty {
            2 => 30.0,
            3 => 60.0,
            _ => return true,
        };
        let Some(&(a, b, az)) = self.positions.get(&left) else {
            return false;
        };
        let Some(&(x, y, bz)) = self.positions.get(&right) else {
            return false;
        };
        (a - x).powi(2) + (b - y).powi(2) + (az - bz).powi(2) < range * range
    }

    fn apply_word_policy(
        &mut self,
        id: i16,
        username: &str,
        original: &str,
    ) -> Option<Option<&'static str>> {
        const ISSUER: &str = "BadWordPolicy";
        let key = canonical(username);
        let policy = self.services.options.int(ISSUER);
        let now = self.now_ms();
        let (kind, disconnect) = match policy {
            1 if !self.has_capability(id, "CantBeBannedByAnticheat") => {
                ("Banned", Some("UI_Policy_Ban"))
            }
            2 if !self.has_capability(id, "CantBeKickedByAnticheat") => {
                ("Kicked", Some("UI_Policy_Kick"))
            }
            3 if self.services.online.get_mut(&id)?.validation.should_log(now) => {
                ("SuspiciousActivity", None)
            }
            _ => return Some(None),
        };
        let mut next = self.services.accounts.clone();
        next.log(&key, kind, original, ISSUER, 1);
        // AntiCheat.doBanUser delegates the account change to BanSystem,
        // which separately checks user-ban immunity and records its own row.
        let ban = policy == 1 && !self.has_capability(id, "CantBeBannedByUser");
        if ban {
            next.ban_account(key.clone(), Ban {
                username: username.to_owned(),
                reason: ISSUER.to_owned(),
            });
            next.log(&key, "Banned", ISSUER, "System", 1);
        } else if policy == 2 {
            if let Some(account) = next.users.get_mut(&key) {
                account.kicks = account.kicks.saturating_add(1);
            }
        }
        self.commit_accounts(next).ok()?;
        if ban {
            self.append_server_log("admin.log", &format!("System banned user {username}{ISSUER}"));
        }
        Some(disconnect)
    }
}
