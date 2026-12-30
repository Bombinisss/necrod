use super::{Game, PacketType, Target};
use nec_proto::health::FITNESS;

// PerkFactory.PerkList in stock command order, using IDs rather than localized names.
pub(super) const PERKS: &str = "Combat Axe Blunt SmallBlunt LongBlade SmallBlade Spear Maintenance \
    Firearm Aiming Reloading Crafting Woodwork Carving Cooking Electricity Doctor Glassmaking \
    FlintKnapping Masonry Blacksmith Mechanics Pottery Tailoring MetalWelding Survivalist \
    Fishing PlantScavenging Tracking Trapping PhysicalCategory Fitness Strength Agility \
    Lightfoot Nimble Sprinting Sneak FarmingCategory Farming Husbandry Butchering";
const HELP: &str = r#"Give XP to a player. Use /addxp "playername" perkname=xp -true. Example /addxp "rj" Woodwork=2 -true. The last argument is optional and is used to take xp multiplier into account"#;

impl Game {
    pub(in crate::game) fn xp_command(
        &mut self,
        caller: Option<i16>,
        line: &str,
    ) -> Option<String> {
        let line = line.trim().trim_start_matches('/');
        if !line
            .split_whitespace()
            .next()?
            .eq_ignore_ascii_case("addxp")
        {
            return None;
        }
        if let Some(id) = caller {
            if !self.has_capability(id, "AddXP") {
                let name = &self.services.online.get(&id)?.username;
                let line = if line.len() > 4096 { "addxp" } else { line };
                return Some(format!(
                    "Player \"{name}\" has not right to execute \"{line}\" command"
                ));
            }
        }
        let words = nec_game::commands::split_words(line);
        let (name, award, boost) = match words.as_slice() {
            [_, name, award] => (name, award, false),
            [_, name, award, flag] if matches!(flag.as_str(), "-true" | "-false") => {
                (name, award, flag == "-true")
            }
            _ => return Some(HELP.into()),
        };
        let Some((id, username)) = self
            .service_player(name)
            .map(|id| (id, self.services.online[&id].username.as_str()))
            .or_else(|| self.local_command_target(name))
            .filter(|(id, _)| !self.delayed_exits.contains_key(id))
        else {
            return Some("No such user".into());
        };
        let username = username.to_owned();
        let Some((skill, value)) = award.split_once('=') else {
            return Some(HELP.into());
        };
        if !PERKS.split_whitespace().any(|perk| perk == skill) {
            let nl = if caller.is_some() { " LINE " } else { "\n" };
            let list = PERKS.replace(' ', nl);
            return Some(format!("List of available perks :{nl}{list}{nl}"));
        }
        let Some(amount) = value.parse::<f32>().ok().filter(|v| v.is_finite()) else {
            return Some(HELP.into());
        };
        let Some(mut body) = self.bodies.get(&id).cloned() else {
            return Some("No such user".into());
        };
        let condition = &mut body.condition;
        if !condition.asleep {
            if boost {
                self.award_xp(id, condition, skill, amount);
            } else {
                self.experience.award_unscaled(condition, skill, amount);
            }
        }
        let after = condition.skill_level(skill);
        if skill == "Fitness" {
            condition.stats[FITNESS] = f32::from(after) / 5.0 - 1.0;
        }
        let Some(write) = self.profile_write(id, &body) else {
            return Some("Unable to update player.".into());
        };
        let mut writes = vec![write];
        let Ok(changes) = self.stage_skill_unlocks(id, &body.condition, &mut writes) else {
            return Some("Unable to update player.".into());
        };
        if self.inventory.store_mut().commit(&writes).is_err() {
            return Some("Unable to update player.".into());
        }
        self.publish_skill_unlocks(id, changes);
        let owner = Target::Player(id);
        self.push(owner, PacketType::PlayerXp, body.condition.player_xp(id));
        if skill == "Fitness" {
            self.push(
                owner,
                PacketType::PlayerStats,
                body.condition.player_stats(id),
            );
        }
        self.bodies.insert(id, body);
        self.sync_validation_xp(id);
        let actor = caller.and_then(|id| self.services.online.get(&id))
            .map_or("admin", |p| p.username.as_str());
        self.append_server_log("admin.log", &format!("{actor} added {amount:?} {skill} xp's to {username}"));
        Some(format!("Added {amount:?} {skill} xp's to {username}"))
    }
}
