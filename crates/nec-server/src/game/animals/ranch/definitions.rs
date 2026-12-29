//! Lua RanchZoneDefinitions contains both named profiles and weighted references.
use super::{HashMap, Rng};
use std::path::Path;
#[derive(Clone, Debug)]
pub(super) struct Profile {
    pub global: String,
    pub female: String,
    pub male: String,
    pub females: (u32, u32),
    pub males: (u32, u32),
    pub male_chance: u32,
    pub baby_chance: u32,
    pub weight: u32,
    pub breed: Option<String>,
}
#[derive(Default)]
pub(in crate::game::animals) struct Definitions {
    pub(super) by_name: HashMap<String, Vec<Profile>>,
}
impl Definitions {
    pub(in crate::game::animals) fn load(media: &Path) -> Self {
        let text = std::fs::read_to_string(
            media.join("lua/shared/Definitions/animal/RanchZoneDefinitions.lua"),
        )
        .unwrap_or_default();
        let mut fields = std::collections::BTreeMap::<&str, HashMap<&str, &str>>::new();
        for line in text.lines() {
            let Some((name, rest)) = line
                .trim()
                .strip_prefix("RanchZoneDefinitions.type[\"")
                .and_then(|s| s.split_once("\"]."))
            else {
                continue;
            };
            let Some((field, value)) = rest.split_once('=') else {
                continue;
            };
            let value = value
                .split("--")
                .next()
                .unwrap()
                .trim()
                .trim_end_matches(';')
                .trim_matches('"');
            fields.entry(name).or_default().insert(field.trim(), value);
        }
        let mut result = Self::default();
        let mut any = vec![];
        for (&name, values) in &fields {
            if let Some(profile) = Profile::parse(values) {
                any.push(profile.clone());
                result.by_name.insert(name.into(), vec![profile]);
            }
        }
        for (&key, values) in &fields {
            if let Some(choices) = values.get("possibleDef") {
                let profiles = choices
                    .split('"')
                    .skip(1)
                    .step_by(2)
                    .filter_map(|s| result.by_name.get(s)?.first().cloned())
                    .collect();
                result.by_name.insert(key.into(), profiles);
            }
        }
        result.by_name.insert(String::new(), any);
        result
    }
}
impl Profile {
    fn parse(v: &HashMap<&str, &str>) -> Option<Self> {
        let n = |k: &str| {
            v.get(k)
                .and_then(|s| s.parse::<u32>().ok())
                .unwrap_or_default()
        };
        let bounds = |low, high| {
            let (a, b) = (n(low), n(high));
            // pigsmall and sheepsmall pass equal low/exclusive-high to stock Rand.Next.
            (a <= 100 && b <= 100).then_some((a, b.max(a)))
        };
        Some(Self {
            global: v.get("globalName")?.to_string(),
            female: v.get("femaleType")?.to_string(),
            male: v.get("maleType")?.to_string(),
            females: bounds("minFemaleNb", "maxFemaleNb")?,
            males: bounds("minMaleNb", "maxMaleNb")?,
            male_chance: n("maleChance"),
            baby_chance: n("chanceForBaby"),
            weight: n("chance"),
            breed: v
                .get("forcedBreed")
                .filter(|&&b| b != "nil" && !b.is_empty())
                .map(|b| b.to_string()),
        })
    }
    pub(super) fn choose(rows: &[Self], rng: &mut Rng) -> Option<Self> {
        let mut ticket = rng.below(rows.iter().map(|p| p.weight).sum());
        for p in rows {
            if ticket <= p.weight {
                return Some(p.clone());
            }
            ticket -= p.weight;
        }
        None
    }
}
