//! Dedicated XpUpdate.levelPerk and onLoad lessons. The live client gets
//! HaloText, while the actual recipe list travels with the saved character.
use super::{refused, skill_books::PERKS, Game, PacketType, Reject, StoreWrite, Target};
use nec_game::condition::has_trait;
use nec_proto::{health::Condition, services::put_utf};

pub(in crate::game) type SkillLevels = [u8; PERKS.len()];

fn levels(c: &Condition) -> SkillLevels {
    std::array::from_fn(|i| c.skill_level(PERKS[i]))
}

pub(in crate::game) struct Changes {
    levels: SkillLevels,
    lines: Vec<String>,
    sounds: usize,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn skill_unlocks_survive_rejoin_without_reading_or_repeated_messages() {
        let media = nec_game::find_media_dir().unwrap();
        let data = nec_game::GameData::load(&media, "Muldraugh, KY").unwrap();
        let mut game = Game::new(data.inventory(Box::new(nec_persist::MemoryStore::new()), 19));
        game.set_world(data.world.clone());
        game.load_topology(Some(&media)).unwrap();
        game.replace_crop_definitions(nec_game::crops::load(&media));
        let desc = nec_proto::player::default_survivor_desc("Skill", "Test");
        game.prepare_character(1, "reader", 0, &[], &desc, &[])
            .unwrap();
        assert!(game.player_ready(1, (10745.5, 9412.5, 0.0)));
        game.outbox.clear();
        for (skill, level) in [
            ("Electricity", 3),
            ("Mechanics", 10),
            ("Cooking", 10),
            ("Farming", 10),
        ] {
            let c = &mut game.bodies.get_mut(&1).unwrap().condition;
            c.hours_survived = 1.0;
            c.set_skill_level(skill, level);
            game.sync_skill_unlocks(1);
        }
        let known = game.craft_knowledge(1);
        assert_eq!(
            known
                .recipes
                .iter()
                .filter(|n| n.ends_with(" growing season"))
                .count(),
            55
        );
        assert_eq!(known.recipes.len(), 89, "{:?}", known.recipes);
        assert!(known.books.is_empty());
        for name in [
            "MakeImprovisedFlashlight",
            "Generator",
            "Basic Mechanics",
            "Intermediate Mechanics",
            "Advanced Mechanics",
            "Nutritionist",
            "base:carrot growing season",
            "MakeScarecrow",
        ] {
            assert!(known.recipes.contains(name), "{name}");
        }
        assert_eq!(
            game.outbox
                .iter()
                .filter(|e| e.kind == PacketType::HaloText)
                .count(),
            64
        );
        game.outbox.clear();
        game.sync_skill_unlocks(1);
        assert!(game.outbox.is_empty());
        game.resume_profile(2, "reader", 0).unwrap();
        assert_eq!(known.recipes, game.craft_knowledge(2).recipes);

        // Disconnect after XP was saved but before the regular XP publication.
        game.prepare_character(3, "early", 0, &[], &desc, &[])
            .unwrap();
        assert!(game.player_ready(3, (10745.5, 9412.5, 0.0)));
        game.bodies
            .get_mut(&3)
            .unwrap()
            .condition
            .set_skill_level("Electricity", 3);
        let write = game.profile_write(3, &game.bodies[&3]).unwrap();
        game.inventory.store_mut().commit(&[write]).unwrap();
        assert!(!game.knows_literal_recipe(3, "Generator"));
        game.resume_profile(4, "early", 0).unwrap();
        assert!(game.knows_literal_recipe(4, "Generator"));
        assert!(game.knows_literal_recipe(4, "MakeImprovisedFlashlight"));
        assert!(game.read_generator_manual(4).is_none());
    }

    #[test]
    fn inventive_reduces_lesson_thresholds_by_one() {
        let game = Game::new(nec_game::fixtures::World::new().inventory);
        for name in ["inventive", "inventive_prof"] {
            let mut c = Condition::default();
            c.traits.push(format!("base:{name}"));
            for (perk, level, recipe) in [
                ("Electricity", 2, "Generator"),
                ("Cooking", 9, "Nutritionist"),
                ("Mechanics", 7, "Basic Mechanics"),
                ("Mechanics", 8, "Intermediate Mechanics"),
                ("Mechanics", 9, "Advanced Mechanics"),
            ] {
                for rank in [level - 1, level] {
                    c.set_skill_level(perk, rank);
                    let mut learned = false;
                    game.skill_lessons(&c, perk, |value| learned |= value == recipe);
                    assert_eq!(learned, rank == level);
                }
            }
        }
    }
}

impl Game {
    fn perk_name(&self, skill: &str) -> String {
        let translation = match skill {
            "Woodwork" => "Carpentry",
            "Combat" => "CombatMelee",
            "Firearm" => "CombatFirearms",
            "Lightfoot" => "Lightfooted",
            "Sneak" => "Sneaking",
            "PlantScavenging" => "Foraging",
            name => name,
        };
        self.inventory
            .catalog()
            .skill_label(&format!("IGUI_perks_{translation}"))
            .unwrap_or(translation)
            .to_owned()
    }

    pub(in crate::game) fn craft_xp_notice(&self, skill: &str, gain: f32) -> Option<String> {
        let shown = (gain * 10.0).round() / 10.0;
        if shown <= 0.0 || !nec_game::language::show_crafting_xp() {
            return None;
        }
        Some(format!(
            "[col=0,255,0]{} XP: {shown:.1}[/]",
            self.perk_name(skill)
        ))
    }

    pub(in crate::game) fn skill_notice(&mut self, actor: i16, line: &str) {
        let mut out = actor.to_be_bytes().to_vec();
        put_utf(&mut out, line);
        put_utf(&mut out, "[br/]");
        self.push(Target::Player(actor), PacketType::HaloText, out);
    }

    // ScriptManager.checkAutoLearn runs silently for every LevelPerk event.
    pub(super) fn auto_learn(&self, c: &Condition, known: &mut super::BTreeSet<String>) {
        let boost = u8::from(has_trait(c, "inventive") || has_trait(c, "inventive_prof"));
        let meets =
            |(skill, min): &(String, u8)| c.skill_level(skill) >= min.saturating_sub(boost).max(1);
        for (key, recipe) in &self.craft_catalog.automatic {
            if !recipe.auto_learn_any.iter().any(meets)
                && (recipe.auto_learn_all.is_empty() || !recipe.auto_learn_all.iter().all(meets))
            {
                continue;
            }
            let name = key.rsplit('.').next().unwrap_or(key);
            if !known.contains(key)
                && !known.contains(name)
                && !recipe
                    .meta_recipe
                    .as_ref()
                    .is_some_and(|meta| known.contains(meta))
                && !self
                    .inventory
                    .catalog()
                    .recipe_display_name(name)
                    .is_some_and(|s| known.contains(s))
            {
                known.insert(name.to_owned());
            }
        }
    }

    pub(super) fn skill_lessons(&self, c: &Condition, skill: &str, mut grant: impl FnMut(&str)) {
        let inventive = has_trait(c, "inventive") || has_trait(c, "inventive_prof");
        let level = c.skill_level(skill) + u8::from(inventive);
        match skill {
            "Electricity" if level >= 3 => grant("Generator"),
            "Cooking" if level >= 10 => grant("Nutritionist"),
            "Mechanics" => {
                for (min, recipe) in [
                    (10, "Advanced Mechanics"),
                    (9, "Intermediate Mechanics"),
                    (8, "Basic Mechanics"),
                ] {
                    if level >= min {
                        grant(recipe);
                    }
                }
            }
            "Farming" if level >= 10 => self.season_recipes().for_each(grant),
            _ => {}
        }
    }

    pub(in crate::game) fn observe_initial_skills(&mut self, actor: i16) {
        let initial = levels(&self.bodies[&actor].condition);
        self.observed_skills.insert(actor, initial);
    }

    pub(in crate::game) fn stage_skill_unlocks(
        &self,
        actor: i16,
        c: &Condition,
        writes: &mut Vec<StoreWrite>,
    ) -> Result<Option<Changes>, Reject> {
        let current = levels(c);
        let Some(previous) = self.observed_skills.get(&actor) else {
            return Ok(None);
        };
        if *previous == current {
            return Ok(None);
        }
        let catalog = self.inventory.catalog();
        let mut lines = Vec::new();
        let mut sounds = 0;
        // A ResearchInput can teach another recipe in this same craft.
        // Merge with that staged record instead of overwriting either lesson.
        let key = self
            .craft_knowledge_key(actor)
            .ok_or_else(|| refused("missing skill profile"))?;
        let staged = writes.iter_mut().find(|write| write.key == key);
        let mut knowledge = match staged.as_ref().and_then(|write| write.value.as_deref()) {
            Some(data) => {
                serde_json::from_slice(data).map_err(|_| refused("invalid staged knowledge"))?
            }
            None => self.craft_knowledge(actor),
        };
        let before = knowledge.recipes.len();
        self.auto_learn(c, &mut knowledge.recipes);
        for (i, &skill) in PERKS.iter().enumerate() {
            if previous[i] >= current[i] {
                continue;
            }
            // IsoGameCharacter.XP.AddXP skips the final passive-skill sound.
            sounds += usize::from(current[i] - previous[i]);
            if matches!(skill, "Fitness" | "Strength") && current[i] == 10 {
                sounds -= 1;
            }
            if c.hours_survived > 1.0 / 60.0 {
                let label = self.perk_name(skill);
                lines.push(format!(
                    "[col=0,255,0]+1 {label}[/] [img=media/ui/ArrowUp.png,0,255,0]"
                ));
            }
            self.skill_lessons(c, skill, |name| {
                if (name == "Generator" && self.read_generator_manual(actor).is_some())
                    || !knowledge.recipes.insert(name.to_owned())
                {
                    return;
                }
                let title = catalog.recipe_display_name(name).unwrap_or(name);
                let text = catalog
                    .skill_label("IGUI_HaloNote_LearnedRecipe")
                    .unwrap_or("Learned %1")
                    .replace("%1", title);
                lines.push(format!("[col=0,255,0]{text}[/]"));
            });
        }
        if knowledge.recipes.len() != before {
            let data =
                serde_json::to_vec(&knowledge).map_err(|_| refused("invalid skill knowledge"))?;
            if let Some(write) = staged {
                write.value = Some(data);
            } else {
                writes.push(StoreWrite::put(key, data));
            }
        }
        Ok(Some(Changes {
            levels: current,
            lines,
            sounds,
        }))
    }

    pub(in crate::game) fn publish_skill_unlocks(&mut self, actor: i16, changes: Option<Changes>) {
        let Some(changes) = changes else { return };
        self.observed_skills.insert(actor, changes.levels);
        for text in changes.lines {
            self.skill_notice(actor, &text);
        }
        for _ in 0..changes.sounds {
            let mut change = vec![1];
            change.extend(actor.to_be_bytes());
            change.push(40); // IsoObjectChange.PLAY_GAIN_EXPERIENCE_LEVEL_SOUND
            self.push(Target::Player(actor), PacketType::ObjectChange, change);
        }
    }

    pub(in crate::game) fn sync_skill_unlocks(&mut self, actor: i16) {
        let Some(body) = self.bodies.get(&actor) else {
            return;
        };
        let mut writes = Vec::new();
        let Ok(changes) = self.stage_skill_unlocks(actor, &body.condition, &mut writes) else {
            return;
        };
        if !writes.is_empty() {
            let Some(profile) = self.profile_write(actor, body) else {
                return;
            };
            writes.push(profile);
            if self.inventory.store_mut().commit(&writes).is_err() {
                return; // Retry from the last published levels on the next XP update.
            }
        }
        self.publish_skill_unlocks(actor, changes);
    }
}
