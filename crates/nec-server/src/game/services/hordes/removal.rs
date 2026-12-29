use super::Game;

const SUCCESS: &str = "Zombies removed.";
const HELP: &str =
    "Use /removezombies -x x -y y -z z -radius n [-reanimated true] or /removezombies -remove true";

// Dedicated chunk grid plus two chunks, in tiles. Boundaries are exclusive.
const RANGE: f32 = (13 + 2) as f32 * 8.0;

impl Game {
    pub(super) fn remove_subsystem(&mut self, caller: Option<i16>, args: &[String]) -> String {
        let [name] = args else {
            return "UI_ServerOptionDesc_Remove".into();
        };
        match name.to_ascii_lowercase().as_str() {
            "zombies" => {
                let result =
                    self.remove_zombies_command(caller, &["-remove".into(), "true".into()]);
                if result != SUCCESS {
                    return result;
                }
                "Zombies removed".into()
            }
            "vehicles" => {
                if let Some(id) = caller {
                    if let Err(message) =
                        self.remove_local_vehicles(&self.removal_centers(id), RANGE)
                    {
                        return message.into();
                    }
                }
                "Vehicles removed".into()
            }
            "animals" => {
                if let Some(id) = caller {
                    if let Err(message) = self.remove_active_animals(&self.removal_centers(id)) {
                        return message.into();
                    }
                }
                "Animals removed".into()
            }
            "corpses" => {
                if let Some(id) = caller {
                    let centers = self.removal_centers(id);
                    if let Err(message) = self.remove_local_corpses(&centers, RANGE) {
                        return message.into();
                    }
                }
                "Corpses removed".into()
            }
            _ => format!("Subsystem error: {name}"),
        }
    }

    fn removal_centers(&self, id: i16) -> Vec<(f32, f32, f32)> {
        let owner = self.connection_owner(id);
        self.positions
            .iter()
            .filter_map(|(&player, &position)| {
                (self.connection_owner(player) == owner).then_some(position)
            })
            .collect()
    }

    pub(super) fn remove_zombies_command(
        &mut self,
        caller: Option<i16>,
        args: &[String],
    ) -> String {
        let (mut x, mut y, mut z, mut radius) = (-1, -1, -1, -1);
        let (mut reanimated, mut local) = (false, false);
        for pair in args.chunks_exact(2) {
            let value = pair[1].trim();
            let number = || value.parse::<i32>().unwrap_or(-1);
            let enabled = value.eq_ignore_ascii_case("true") || matches!(value, "1" | "1.0");
            match pair[0].as_str() {
                "-x" => x = number(),
                "-y" => y = number(),
                "-z" => z = number(),
                "-radius" => radius = number(),
                "-reanimated" => reanimated = enabled,
                "-remove" => local = enabled,
                _ => return HELP.into(),
            }
        }
        if !local && !(-31..=31).contains(&z) {
            return "invalid z".into();
        }
        // Stock schedules this mode on the connection. Console has no players.
        let mut centers = Vec::new();
        if local {
            let Some(id) = caller else {
                return SUCCESS.into();
            };
            centers = self.removal_centers(id);
        }
        // Scan live records once instead of iterating an unbounded square of tiles.
        let connections = self.zombie_connections();
        let mut ids = Vec::new();
        for (zombie, floor) in self.zombies.living() {
            let selected = if local {
                centers.iter().any(|&(px, py, _)| {
                    (px - zombie.x).abs() < RANGE && (py - zombie.y).abs() < RANGE
                })
            } else {
                radius >= 0
                    && (reanimated || !zombie.reanimated_player)
                    && i32::from(floor) == z
                    && x.abs_diff(zombie.x.floor() as i32) <= radius as u32
                    && y.abs_diff(zombie.y.floor() as i32) <= radius as u32
                    && connections
                        .iter()
                        .any(|c| c.in_range_of(zombie.x, zombie.y))
            };
            if selected && !self.zombie_death_pending(zombie.id) {
                ids.push(zombie.id);
            }
        }
        if ids.is_empty() {
            return SUCCESS.into();
        }
        ids.sort_unstable();
        if let Err(message) = self.retire_removed_ordinary_zombies(&ids) {
            return message.into();
        }
        let events = self.zombies.remove_many(&ids, &connections);
        for id in ids {
            self.zombie_appearances.remove(&id);
            self.zombie_keys.remove(&id);
            self.story_keys.remove(&id);
        }
        self.push_zombie_events(events);
        SUCCESS.into()
    }
}
