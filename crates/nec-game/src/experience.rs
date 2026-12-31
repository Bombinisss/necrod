//! Stock character-creation boosts and gameplay XP gains.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::Path;

use nec_proto::health::{perk_level, Condition};

use crate::vehicle_content::{attribute, parse_nodes, strip_comments, Node};
use crate::{condition::has_trait, lua_table};

const CHARACTERS: &str = "scripts/generated/characters";
const PROFESSIONS: &str = "character_professions.txt";
const TRAITS: &str = "character_traits.txt";
type Boosts = BTreeMap<String, i32>;
#[derive(Debug, Clone)]
struct Definition {
    ui_name: String,
    boosts: Boosts,
    recipes: Vec<String>,
}
type Definitions = HashMap<String, Definition>;

#[derive(Debug, Clone)]
pub struct Rules {
    pub media_cutoff: u8,
    professions: Definitions,
    traits: Definitions,
    use_global: bool,
    global: f32,
    rates: HashMap<String, f32>,
}

impl Default for Rules {
    fn default() -> Self {
        Self {
            professions: definitions(
                include_str!(
                    "../../../assets/scripts/generated/characters/character_professions.txt"
                ),
                "CharacterProfession",
            ),
            traits: definitions(
                include_str!("../../../assets/scripts/generated/characters/character_traits.txt"),
                "CharacterTrait",
            ),
            media_cutoff: 3,
            use_global: true,
            global: 1.0,
            rates: HashMap::new(),
        }
    }
}

impl Rules {
    pub fn has_trait_definition(&self, name: &str) -> bool {
        name.starts_with("base:") && self.traits.contains_key(definition_id(name))
    }

    pub fn profession_label<'a>(&'a self, name: &'a str) -> &'a str {
        self.professions.get(definition_id(name))
            .map(|definition| definition.ui_name.as_str())
            .filter(|label| !label.is_empty())
            .unwrap_or(name)
    }

    pub fn has_profession(&self, name: &str) -> bool {
        self.professions.contains_key(definition_id(name))
    }

    pub fn load(media: Option<&Path>, override_lua: Option<&str>) -> Self {
        let mut rules = Self::default();
        if let Some(media) = media {
            let characters = media.join(CHARACTERS);
            if let Ok(text) = std::fs::read_to_string(characters.join(PROFESSIONS)) {
                rules.professions = definitions(&text, "CharacterProfession");
            }
            if let Ok(labels) = crate::language::read(media, "UI.json") {
                for profession in rules.professions.values_mut() {
                    if let Some(label) = labels.get(&profession.ui_name) {
                        profession.ui_name.clone_from(label);
                    }
                }
            }
            if let Ok(text) = std::fs::read_to_string(characters.join(TRAITS)) {
                rules.traits = definitions(&text, "CharacterTrait");
            }
            if let Ok(preset) =
                std::fs::read_to_string(media.join("lua/shared/Sandbox/Apocalypse.lua"))
            {
                if let Some(table) = lua_table::returned_table(&preset) {
                    rules.load_rates(&table);
                }
            }
        }
        if let Some(table) = override_lua.and_then(|lua| {
            lua_table::table_after(lua, "SandboxVars =")
                .or_else(|| lua_table::table_after(lua, "SandboxVars="))
        }) {
            rules.load_rates(&table);
        }
        rules
    }

    fn load_rates(&mut self, table: &lua_table::Table) {
        if let Some(level) = table.number("LevelForMediaXPCutoff") {
            self.media_cutoff = level.clamp(0.0, 10.0) as u8;
        }
        let Some(config) = table.table("MultiplierConfig") else {
            return;
        };
        if let Some(enabled) = config.boolean("GlobalToggle") {
            self.use_global = enabled;
        }
        for (key, value) in &config.fields {
            let lua_table::Value::Number(value) = value else {
                continue;
            };
            self.set_rate(key, *value);
        }
    }

    fn set_rate(&mut self, key: &str, value: f64) {
        if !(0.0..=1000.0).contains(&value) {
            return;
        }
        if key == "Global" {
            self.global = value as f32;
        } else {
            self.rates.insert(key.to_owned(), value as f32);
        }
    }

    /// Apply only the supplied fields, preserving inactive per-skill rates when
    /// switching to the global multiplier and the file defaults on partial edits.
    pub fn apply_sandbox_options(&mut self, options: &BTreeMap<String, String>) {
        if let Some(level) = options.get("LevelForMediaXPCutoff").and_then(|v| v.parse::<u8>().ok()) {
            self.media_cutoff = level.min(10);
        }
        for (name, value) in options {
            let Some(key) = name.strip_prefix("MultiplierConfig.") else {
                continue;
            };
            if key == "GlobalToggle" {
                if let Ok(enabled) = value.parse() {
                    self.use_global = enabled;
                }
            } else if let Ok(rate) = value.parse() {
                self.set_rate(key, rate);
            }
        }
    }

    fn sources<'a>(
        &'a self,
        profession: Option<&str>,
        traits: &'a [String],
    ) -> impl Iterator<Item = &'a Definition> + 'a {
        let mut seen = HashSet::new();
        self.professions
            .get(definition_id(profession.unwrap_or_default()))
            .into_iter()
            .chain(
                traits
                    .iter()
                    .map(|name| definition_id(name))
                    .filter(move |name| seen.insert(*name))
                    .filter_map(|name| self.traits.get(name)),
            )
    }

    /// New characters learn every authored recipe for their profession and active traits.
    pub fn granted_recipes<'a>(
        &'a self,
        profession: Option<&str>,
        traits: &'a [String],
    ) -> impl Iterator<Item = &'a str> + 'a {
        self.sources(profession, traits)
            .flat_map(|source| source.recipes.iter().map(String::as_str))
    }

    /// Starting ranks use the full authored levels. Stock clamps the displayed
    /// gain boost separately, so a Doctor can start at rank 6 with boost 3.
    pub fn starting_levels(&self, profession: Option<&str>, traits: &[String]) -> Boosts {
        let mut levels =
            BTreeMap::from([(String::from("Fitness"), 5), (String::from("Strength"), 5)]);
        for source in self.sources(profession, traits) {
            for (name, level) in &source.boosts {
                *levels.entry(name.clone()).or_default() += level;
            }
        }
        for level in levels.values_mut() {
            *level = (*level).clamp(0, 10);
        }
        levels
    }

    pub fn award(
        &self,
        condition: &mut Condition,
        profession: Option<&str>,
        skill: &str,
        raw: f32,
    ) {
        let boost = self.sources(profession, &condition.traits)
            .filter_map(|source| source.boosts.get(skill))
            .sum::<i32>();
        self.award_with_boost(condition, skill, raw, boost);
    }

    /// Stock XP.AddXP reads the descriptor's existing boost map. Changing
    /// profession after creation does not replace that map.
    pub fn award_for_descriptor(
        &self,
        condition: &mut Condition,
        descriptor: &[u8],
        skill: &str,
        raw: f32,
    ) {
        let Some(boosts) = nec_proto::player::survivor_desc_skill_boosts(descriptor) else {
            return self.award(condition, None, skill, raw);
        };
        self.award_with_boost(condition, skill, raw, boosts.get(skill).copied().unwrap_or(0));
    }

    fn award_with_boost(&self, condition: &mut Condition, skill: &str, raw: f32, boost: i32) {
        if raw == 0.0 {
            return;
        }
        let passive = matches!(skill, "Strength" | "Fitness");
        let speed_reducible = !passive && skill != "Sprinting";
        let boost = if passive { 0 } else { boost };
        let mut factor = match boost {
            ..=0 if speed_reducible => 0.25,
            1 if skill == "Sprinting" => 1.25,
            2 if !passive => 1.33,
            3.. if !passive => 1.66,
            _ => 1.0,
        };
        if !passive && has_trait(condition, "fastlearner") {
            factor *= 1.3;
        }
        if speed_reducible && has_trait(condition, "slowlearner") {
            factor *= 0.7;
        }
        if matches!(
            skill,
            "SmallBlade" | "LongBlade" | "SmallBlunt" | "Spear" | "Blunt" | "Axe" | "Aiming"
        ) && has_trait(condition, "pacifist")
        {
            factor *= 0.75;
        }
        if matches!(
            skill,
            "Woodwork"
                | "Carving"
                | "Cooking"
                | "Electricity"
                | "Glassmaking"
                | "FlintKnapping"
                | "Masonry"
                | "Blacksmith"
                | "Mechanics"
                | "Pottery"
                | "Tailoring"
                | "MetalWelding"
        ) && has_trait(condition, "crafty")
        {
            factor *= 1.3;
        }
        let book = condition.book_bonuses.get(skill).map_or(1.0, |b| b.multiplier.max(1.0));
        Self::apply_gain(condition, skill, raw, factor * book, self.sandbox_rate(skill));
    }

    pub fn sandbox_rate(&self, skill: &str) -> f32 {
        if self.use_global {
            self.global
        } else {
            self.rates.get(skill).copied().unwrap_or(1.0)
        }
    }

    fn apply_gain(condition: &mut Condition, skill: &str, raw: f32, factor: f32, sandbox: f32) {
        let base = match skill {
            "Strength" => {
                let protein = condition.nutrition[1];
                raw * if (50.0 < protein) && (protein < 300.0) {
                    1.5
                } else if protein < -300.0 {
                    0.7
                } else {
                    1.0
                }
            }
            "Fitness" => {
                let rank = perk_level(condition.fitness_xp, true);
                let extreme_weight = ["emaciated", "obese", "very underweight"]
                    .into_iter()
                    .any(|trait_id| has_trait(condition, trait_id));
                if (rank >= 6 && extreme_weight)
                    || (rank >= 9 && has_trait(condition, "overweight"))
                {
                    return;
                }
                raw
            }
            _ => raw,
        };
        condition.add_skill_xp(skill, base * factor * sandbox);
    }

    /// AddXP without boost still applies the character's nutrition restrictions.
    pub fn award_unscaled(&self, condition: &mut Condition, skill: &str, raw: f32) {
        Self::apply_gain(condition, skill, raw, 1.0, 1.0);
    }
}

fn definition_id(value: &str) -> &str {
    value.strip_prefix("base:").unwrap_or(value)
}

fn definitions(text: &str, label: &str) -> Definitions {
    let mut result = HashMap::new();
    for node in parse_nodes(&strip_comments(text.trim_start_matches('\u{feff}'))) {
        let Node::Block(kind, _, blocks) = node else {
            continue;
        };
        if kind != "module" {
            continue;
        }
        for node in blocks {
            let Node::Block(_, _, definition) = node else {
                continue;
            };
            let Some(id) = attribute(&definition, label) else {
                continue;
            };
            let boosts = attribute(&definition, "XPBoosts")
                .unwrap_or_default()
                .split(';')
                .filter_map(|entry| {
                    let (skill, rank) = entry.split_once('=')?;
                    Some((skill.trim().to_owned(), rank.trim().parse::<i32>().ok()?))
                })
                .collect();
            let recipes = attribute(&definition, "GrantedRecipes")
                .unwrap_or_default()
                .split(';')
                .map(str::trim)
                .filter(|value| !value.is_empty())
                .map(str::to_owned)
                .collect();
            let ui_name = attribute(&definition, "UIName").unwrap_or_default().to_owned();
            result.insert(definition_id(id).to_owned(), Definition { ui_name, boosts, recipes });
        }
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nutritionist_lesson_and_cooking_rank_follow_the_active_trait() {
        let rules = Rules::default();
        for (traits, known, rank) in [
            (vec![], false, 0),
            (vec!["base:nutritionist".to_owned()], true, 1),
            (vec!["base:nutritionist2".to_owned()], true, 0),
        ] {
            let lessons = rules.granted_recipes(None, &traits);
            assert_eq!(lessons.filter(|r| *r == "Nutritionist").count(), usize::from(known));
            let levels = rules.starting_levels(None, &traits);
            assert_eq!(levels.get("Cooking").copied().unwrap_or_default(), rank);
        }
    }

    #[test]
    fn generated_profession_and_traits_set_ranks_and_reproduce_stock_live_awards() {
        let rules = Rules::default();
        let mut condition = Condition {
            traits: vec!["base:fastlearner".into()],
            ..Condition::default()
        };
        let levels = rules.starting_levels(Some("doctor"), &condition.traits);
        assert_eq!(levels["Doctor"], 6);
        assert_eq!(levels["SmallBlade"], 1);
        for (skill, rank) in levels {
            condition.set_skill_level(&skill, rank as u8);
        }
        condition.nutrition[1] = 100.0;
        rules.award(&mut condition, Some("doctor"), "Doctor", 5.0);
        rules.award(&mut condition, Some("doctor"), "Fishing", 20.0);
        rules.award(&mut condition, Some("doctor"), "Strength", 10.0);
        assert_eq!(condition.doctor_xp, 5785.79);
        assert_eq!(condition.fishing_xp, 6.5);
        assert_eq!(condition.strength_xp, 37515.0);
        assert_eq!(condition.other_skill_xp["SmallBlade"], 75.0);
    }

    #[test]
    fn book_bonus_survives_reload_and_expires_at_the_end_of_its_range() {
        let rules = Rules::default();
        let mut c = Condition::default();
        let mut bonus = nec_proto::health::BookBonus { min: 1, max: 2, multiplier: 0.6 };
        c.book_bonuses.insert("Woodwork".into(), bonus);
        rules.award(&mut c, None, "Woodwork", 8.0);
        assert_eq!(c.skill_xp("Woodwork"), 2.0);
        bonus.multiplier = 3.0;
        c.book_bonuses.insert("Woodwork".into(), bonus);
        c.read_books.insert("Base.BookCarpentry1".into(), 220);
        for asleep in [true, false] {
            c.asleep = asleep;
            assert_eq!(Condition::decode_saved(&c.encode_saved()).unwrap(), c);
        }
        rules.award(&mut c, None, "Woodwork", 8.0);
        assert_eq!(c.skill_xp("Woodwork"), 8.0);
        rules.award_unscaled(&mut c, "Woodwork", 8.0);
        assert_eq!(c.skill_xp("Woodwork"), 16.0);
        rules.award(&mut c, None, "Woodwork", 500.0);
        assert!(!c.book_bonuses.contains_key("Woodwork"));
    }

    #[test]
    fn sandbox_and_skill_group_rules_apply_to_their_stock_perks() {
        let overlay = "SandboxVars = { MultiplierConfig = { GlobalToggle = false, Global = 10, Mechanics = 2 } }";
        let rules = Rules::load(None, Some(overlay));
        let mut condition = Condition {
            traits: vec![
                "base:crafty".into(),
                "base:pacifist".into(),
                "base:firstaid".into(),
            ],
            ..Condition::default()
        };
        rules.award(&mut condition, None, "Mechanics", 10.0);
        rules.award(&mut condition, None, "Doctor", 5.0);
        rules.award(&mut condition, None, "Aiming", 8.0);
        assert_eq!(condition.mechanics_xp, 6.5);
        assert_eq!(condition.doctor_xp, 5.0);
        assert_eq!(condition.other_skill_xp["Aiming"], 1.5);

        condition.traits = vec!["base:slowlearner".into(), "base:very underweight".into()];
        condition.set_skill_level("Fitness", 6);
        rules.award(&mut condition, None, "Fitness", 10.0);
        rules.award(&mut condition, None, "Sprinting", 10.0);
        rules.award(&mut condition, None, "Doctor", 4.0);
        assert_eq!(condition.fitness_xp, 67500.0);
        assert_eq!(condition.other_skill_xp["Sprinting"], 10.0);
        assert_eq!(condition.doctor_xp, 5.7);
    }
}
