use super::{
    canonical, invitation_body, Game, SafehouseInvite, SafehouseSync, Target, MAX_MEMBERS,
};

impl Game {
    pub(in crate::game) fn safehouse_command(
        &mut self,
        caller: Option<i16>,
        line: &str,
    ) -> Option<String> {
        let line = line.trim().trim_start_matches('/');
        let verb = line.split_whitespace().next()?.to_ascii_lowercase();
        let (argc, help) = match verb.as_str() {
            "addtosafehouse" => (
                3,
                r#"Adds player to a safehouse. Use /addtosafehouse "title" "username""#,
            ),
            "kickfromsafehouse" => (
                3,
                r#"Removes player from a safehouse. Use /kickfromsafehouse "title" "username""#,
            ),
            "releasesafehouse" => (2, r#"Release a safehouse. Use /releasesafehouse "title""#),
            _ => return None,
        };
        let host = match caller {
            Some(id) => {
                let name = &self.services.online.get(&id)?.username;
                if !self.has_capability(id, "CanSetupSafehouses") {
                    let line = if line.len() > 4096 {
                        verb.as_str()
                    } else {
                        line
                    };
                    return Some(format!(
                        "Player \"{name}\" has not right to execute \"{line}\" command"
                    ));
                }
                name.clone()
            }
            None => "admin".to_owned(),
        };
        let words = nec_game::commands::split_words(line);
        if words.len() != argc
            || line.matches('"').count() % 2 != 0
            || words
                .iter()
                .any(|w| w.is_empty() || w.len() > 4096 || w.chars().any(char::is_control))
        {
            return Some(help.into());
        }
        let title = &words[1];
        let Some((&key, house)) = self
            .services
            .groups
            .houses
            .iter()
            .find(|(_, house)| house.roster.title == *title)
        else {
            return Some(format!("Safehouse {title} not found"));
        };
        let failed = || "Unable to save safehouse.".to_owned();
        let reply = if verb == "releasesafehouse" {
            if self.release_house(key).is_none() {
                return Some(failed());
            }
            format!("Safehouse {title} released")
        } else if verb == "kickfromsafehouse" {
            let username = &words[2];
            let member = canonical(username);
            if house.roster.members.get(&member) != Some(username) {
                return Some(format!(
                    "Player {username} not a member of safehouse {title}"
                ));
            }
            let rect = house.rect;
            let mut next = self.services.groups.clone();
            let updated = next.houses.get_mut(&key)?;
            updated.roster.members.remove(&member);
            updated.respawn.remove(&member);
            let body = updated.live();
            if self.commit_groups(next).is_none() {
                return Some(failed());
            }
            self.push(Target::Near, SafehouseSync, body);
            self.reconcile_chats();
            if !self.safehouse_trespass_enabled() {
                if let Some(id) = self.service_player(username).filter(|id| {
                    !self.delayed_exits.contains_key(id)
                        && self
                            .positions
                            .get(id)
                            .is_some_and(|&p| rect.contains_position(p))
                }) {
                    self.teleport_service_player(
                        id,
                        ((rect.x - 1) as f32, (rect.y - 1) as f32, 0.0),
                    );
                    self.wake_player(id, Target::Near);
                }
            }
            format!("Player {username} kicked from a safehouse {title}")
        } else {
            let username = &words[2];
            if self.belongs(5, &canonical(username), "") {
                return Some(format!(
                    "Player {username} is already a member of safehouse"
                ));
            }
            let Some((&id, player)) = self.services.online.iter().find(|(_, p)| {
                p.joined
                    && (p.username == *username
                        || self.player_display_name(&p.username) == username)
            }) else {
                return Some(format!("Cannot find player with username {username}"));
            };
            if self.delayed_exits.contains_key(&id) {
                return Some(format!("Cannot find connection for player {username}"));
            }
            let member = canonical(&player.username);
            if self.belongs(5, &member, "") || house.roster.members.len() >= MAX_MEMBERS {
                return Some(format!("Cannot invite player {username}"));
            }
            let body = invitation_body(5, &key.to_string(), &host, &player.username, None);
            let expires = self.now_ms().saturating_add(300_000);
            self.services
                .group_sessions
                .invitations
                .insert((5, key.to_string(), member), (caller, expires));
            self.push(Target::Player(id), SafehouseInvite, body);
            format!("Player {username} invited to safehouse {title}")
        };
        eprintln!("safehouse: {host:?} {reply:?}");
        Some(reply)
    }
}
