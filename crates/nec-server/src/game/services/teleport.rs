use super::Game;

const HELP: &str = r#"Teleport to a player. Once teleported, wait for the map to appear. Use /teleport "playername" or /teleport "player1" "player2". Example /teleport "rj" or /teleport "rj" "toUser""#;
const NAMED_HELP: &str = r#"Teleport a player to another player. Use /teleportplayer "player1" "player2". Example /teleportplayer "rj" "toUser""#;

impl Game {
    pub(super) fn live_teleport_player(&self, id: i16) -> bool {
        self.services.online.get(&id).is_some_and(|p| p.joined)
            && self.positions.contains_key(&id)
            && !self.delayed_exits.contains_key(&id)
            && !self.dead.contains(&id)
            && !self.pending_player_deaths.contains_key(&id)
    }

    pub(in crate::game) fn player_teleport_command(
        &mut self,
        caller: Option<i16>,
        line: &str,
    ) -> Option<String> {
        let line = line.trim().trim_start_matches('/');
        let verb = line.split_whitespace().next()?.to_ascii_lowercase();
        let named_only = match verb.as_str() {
            "tp" | "teleport" => false,
            "tpp" | "teleportplayer" => true,
            _ => return None,
        };
        let words = nec_game::commands::split_words(line);
        let (subject, destination) = match words.as_slice() {
            [_, dest] if !named_only => (None, dest),
            [_, who, dest] => (Some(who), dest),
            _ => return Some(if named_only { NAMED_HELP } else { HELP }.into()),
        };
        // Stock checks the two-name capability even when the subject is the caller.
        let capability = if subject.is_some() {
            "TeleportPlayerToAnotherPlayer"
        } else {
            "TeleportToPlayer"
        };
        if let Some(id) = caller {
            if !self.has_capability(id, capability) {
                let name = &self.services.online.get(&id)?.username;
                let line = if line.len() > 4096 { &verb } else { line };
                return Some(format!(
                    "Player \"{name}\" has not right to execute \"{line}\" command"
                ));
            }
        }
        let resolve = |name: &str| {
            self.service_player(name).filter(|&id| self.live_teleport_player(id))
        };
        if caller.is_some_and(|id| !self.live_teleport_player(id)) {
            return Some("Unable to teleport player.".into());
        }
        let who = match subject {
            Some(name) => match resolve(name) {
                Some(id) => id,
                None => return Some(format!("Can't find player {name}")),
            },
            None => match caller {
                Some(id) => id,
                None => return Some("Need player to teleport to, ex /teleport user1 user2".into()),
            },
        };
        let Some(dest) = resolve(destination) else {
            return Some(format!("Can't find player {destination}"));
        };
        if !self.teleport_service_player(who, self.positions[&dest]) {
            return Some("Unable to teleport player.".into());
        }
        let target = &self.services.online[&dest].username;
        let actor = caller.map_or("admin", |id| self.services.online[&id].username.as_str());
        Some(if subject.is_some() {
            let name = &self.services.online[&who].username;
            self.append_server_log("admin.log", &format!("{actor} teleported {name} to {target}"));
            format!("teleported {name} to {target}")
        } else {
            self.append_server_log("admin.log", &format!("{actor} teleport to {target}"));
            format!("teleported to {target} please wait two seconds to show the map around you.")
        })
    }
}
