//! Apply only codes from the installed broadcast and recording tables.
use super::*;
use nec_proto::health::{BOREDOM, FATIGUE, PANIC, STRESS, UNHAPPINESS};

impl Game {
    pub(super) fn listeners(&self, at: Square) -> Vec<i16> {
        let Some(source) = self.site(at) else {
            return vec![];
        };
        self.positions
            .iter()
            .filter_map(|(&id, &(x, y, z))| {
                if (x - at.0 as f32).abs() > 5.0
                    || (y - at.1 as f32).abs() > 5.0
                    || z.floor() as i32 != at.2
                {
                    return None;
                }
                let dest = self.site((x.floor() as i32, y.floor() as i32, at.2))?;
                (source.room.is_some() == dest.room.is_some()).then_some(id)
            })
            .collect()
    }

    pub(super) fn media_effects(&mut self, actor: i16, guid: Option<&str>, codes: &str, now: u64) {
        if self.dead.contains(&actor) {
            return;
        }
        let Some(mut body) = self
            .bodies
            .get(&actor)
            .filter(|b| !b.condition.asleep)
            .cloned()
        else {
            return;
        };
        let Some(Key::Meta(profile)) = self.inventory.loaded_player_profile_key(actor) else {
            return;
        };
        let mut writes = Vec::new();
        if let Some(guid) = guid {
            let key = Key::Meta(format!("radio:heard:{profile}:{guid}"));
            if self.inventory.store().get(&key).is_some() {
                return;
            }
            writes.push(StoreWrite::put(key, vec![1]));
        }
        let mut recipes = vec![];
        let mut applied = vec![];
        for entry in codes.split(',') {
            let Some(code) = entry.get(..3) else { continue };
            let Some(value) = entry.get(4..) else {
                continue;
            };
            if code == "RCP" {
                recipes.push(value);
                continue;
            }
            let Ok(amount) = value.parse::<f32>() else {
                continue;
            };
            let amount = if entry.as_bytes()[3] == b'-' { -amount } else { amount };
            let key = (actor, code.to_string());
            if self.radios.cooldown.get(&key).is_some_and(|t| *t > now) || applied.contains(&key) {
                continue;
            }
            let c = &mut body.condition;
            if let Some(skill) = self.radio.recordings.skill(code) {
                if amount <= 0.0 || c.skill_level(skill) >= self.experience.media_cutoff {
                    continue;
                }
                self.award_xp(actor, c, skill, amount * 50.0);
            } else {
                let (i, scale, max) = match code {
                    "BOR" => (BOREDOM, 5.0, 100.0),
                    "UHP" => (UNHAPPINESS, 5.0, 100.0),
                    "PAN" => (PANIC, 5.0, 100.0),
                    "STS" => (STRESS, 0.05, 1.0),
                    "FAT" => (FATIGUE, 0.05, 1.0),
                    _ => continue,
                };
                let delta = if entry.as_bytes()[3] == b'=' {
                    amount
                } else {
                    amount * scale
                };
                c.stats[i] = if entry.as_bytes()[3] == b'=' && !matches!(code, "BOR" | "UHP") {
                    delta
                } else {
                    c.stats[i] + delta
                }
                .clamp(0.0, max);
            }
            applied.push(key);
        }
        if let Some(write) = self.media_recipe_write(actor, &recipes) {
            writes.push(write);
        }
        if !applied.is_empty() {
            let Some(write) = self.profile_write(actor, &body) else {
                return;
            };
            writes.push(write);
        }
        if writes.is_empty() || self.inventory.store_mut().commit(&writes).is_err() {
            return;
        }
        if !applied.is_empty() {
            for key in applied {
                self.radios.cooldown.insert(key, now + 500);
            }
            self.bodies.insert(actor, body);
            self.send_condition(actor);
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn listening_once_respects_sleep_range_and_media_cutoff() {
        let assets = nec_game::find_media_dir().unwrap();
        let data = nec_game::GameData::load(&assets, "Muldraugh, KY").unwrap();
        let mut game = Game::new(data.inventory(Box::new(nec_persist::MemoryStore::new()), 42));
        game.radio.recordings = data.items.recordings.clone();
        game.set_world(data.world.clone());
        game.inventory.player_joined(0, "listener", 0);
        game.descriptors.insert(0, vec![]);
        game.positions.insert(0, (10638.5, 10270.5, 0.0));
        game.positions.insert(1, (10644.1, 10270.5, 0.0));
        game.positions.insert(2, (10638.5, 10270.5, 1.0));
        assert_eq!(game.listeners((10639, 10270, 0)), vec![0]);
        let mut body = nec_game::body_damage::BodyHealth::default();
        body.condition.stats[BOREDOM] = 50.0;
        body.condition.asleep = true;
        game.bodies.insert(0, body);
        let table = game.radio.recordings.clone();
        let (guid, codes, _) = table.line(3, 0).unwrap();
        game.media_effects(0, Some(guid), codes, 500);
        game.bodies.get_mut(&0).unwrap().condition.asleep = false;
        for t in [1000, 2500] {
            game.media_effects(0, Some(guid), codes, t);
        }
        assert_eq!(game.bodies[&0].condition.stats[BOREDOM], 45.0);
        game.media_effects(0, None, "COO+1", 3000);
        let xp = game.bodies[&0].condition.skill_xp("Cooking");
        assert!(xp > 0.0);
        game.experience.media_cutoff = 0;
        game.media_effects(0, None, "COO+1", 5000);
        assert_eq!(game.bodies[&0].condition.skill_xp("Cooking"), xp);
    }
}
