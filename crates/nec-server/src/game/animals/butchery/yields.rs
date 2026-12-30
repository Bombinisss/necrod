//! Installed AnimalPartsDefinitions and the per-part draws in ButcheringUtil.
use super::{Game, ItemEdit, Record, Species};
use crate::game::animals::{needs::Needs, Rng};

#[derive(Clone, Debug)]
pub(in crate::game::animals) struct Part {
    item: String,
    fixed: Option<u32>,
    min: f64,
    max: f64,
    variants: Vec<Cut>,
}

#[derive(Clone, Debug)]
struct Cut {
    name: String,
    chance: Option<f64>,
    boost: f32,
}

fn field<'a>(row: &'a str, key: &str) -> Option<&'a str> {
    row.split(',').find_map(|pair| {
        let (k, v) = pair.trim().split_once('=')?;
        (k.trim() == key).then(|| v.trim().trim_matches('"'))
    })
}

fn rows<'a>(src: &'a str, list: &str) -> impl Iterator<Item = &'a str> {
    let prefix = format!("table.insert({list},");
    src.lines().filter_map(move |line| {
        line.trim()
            .strip_prefix(&prefix)?
            .trim()
            .strip_prefix('{')?
            .split_once('}')
            .map(|r| r.0)
    })
}

pub(super) fn parts(src: &str, labels: &serde_json::Value, key: &str, category: &str) -> Vec<Part> {
    let direct = format!("{key}.{category}");
    let prefix = format!("{direct} = {direct} or ");
    let list = src
        .lines()
        .find_map(|line| line.trim().strip_prefix(&prefix))
        .map(|s| s.trim_end_matches(';'))
        .filter(|s| *s != "{}")
        .unwrap_or(&direct);
    rows(src, list)
        .filter_map(|row| {
            let item = field(row, "item")?.to_owned();
            let variants = rows(
                src,
                &format!("AnimalPartsDefinitions.meat[\"{item}\"].variants"),
            )
            .filter_map(|v| {
                let label = |key| labels.get(field(v, key)?)?.as_str();
                let name = labels
                    .get("IGUI_AnimalMeat")?
                    .as_str()?
                    .replace("%1", label("baseName")?)
                    .replace("%2", label("extraName")?);
                Some(Cut {
                    name,
                    chance: field(v, "baseChance").and_then(|s| s.parse().ok()),
                    boost: field(v, "hungerBoost")?.parse().ok()?,
                })
            })
            .collect();
            Some(Part {
                item,
                fixed: field(row, "nb").and_then(|s| s.parse().ok()),
                min: field(row, "minNb")
                    .and_then(|s| s.parse().ok())
                    .unwrap_or_default(),
                max: field(row, "maxNb")
                    .and_then(|s| s.parse().ok())
                    .unwrap_or_default(),
                variants,
            })
        })
        .collect()
}

impl Record {
    pub(in crate::game::animals) fn meat_ratio(&self) -> f32 {
        Needs::read(self, false)
            .ok()
            .and_then(|n| n.meat_ratio)
            .filter(|v| v.is_finite() && *v > 0.)
            .unwrap_or(1.)
    }
}

impl Game {
    pub(in crate::game::animals) fn harvest_parts(
        &mut self,
        actor: i16,
        record: &Record,
        species: &Species,
        condition: &mut nec_proto::health::Condition,
    ) -> Result<Vec<ItemEdit>, &'static str> {
        let def = record.parts(species);
        let carcass = record.carcass.as_ref().ok_or("missing carcass")?;
        let hanging = matches!(record.place, super::Place::Hook(_));
        // getAnimalBones calls addAnimalPart without the fromGround penalty.
        let bones = !hanging && (record.editor_skeleton || carcass.exhausted());
        let ground = !bones && !hanging && def.offset.is_some();
        let size = if hanging {
            record.hook_size(species)
        } else {
            record.size(species)
        };
        // IsoDeadBody skips deathAge updates when removal is disabled.
        // IsoButcherHook updates its own clock regardless of that option.
        let age = if hanging || self.sandbox.hours_for_corpse_removal > 0. {
            self.world_age - carcass.death_age
        } else {
            0.
        };
        let decay = if age > 12. { 13. / age } else { 1. };
        let ratio = record.meat_ratio();
        let mut rng = Rng::new(self.zombie_seed ^ carcass.death_age.to_bits() ^ carcass.id as u64);
        let mut out = Vec::new();
        for part in if bones { &def.bones } else { &def.parts } {
            let mut first = Some(self.animal_reward(actor, &part.item)?);
            let food = first
                .as_ref()
                .and_then(|e| e.insert.as_ref()?.food())
                .is_some();
            let scale = f64::from(size)
                * if ground { 0.6 } else { 2.8 }
                * decay
                * if food { f64::from(ratio) } else { 1. };
            let skill = condition.skill_level("Butchering");
            let low = (part.min * scale) as u32;
            let high = (part.max * scale * (1. + f64::from(skill / 2) / 10.)) as u32;
            let mut count = part
                .fixed
                .unwrap_or_else(|| low + rng.below(high.saturating_sub(low).max(1)))
                .max(1);
            if count > 512 {
                return Err("invalid animal yield");
            }
            for i in 0..part.variants.len().max(1) {
                let cut = part.variants.get(i);
                let chance = cut.and_then(|c| c.chance).map_or(1., |base| {
                    base * f64::from(size * ratio)
                        * decay
                        * f64::from(condition.skill_level("Butchering"))
                        / 700.
                });
                let n = ((f64::from(count) * chance).round() as u32).min(count);
                count -= n;
                let xp = if cut.is_some() {
                    def.xp * 0.8 * (part.variants.len() - i) as f32
                } else {
                    def.xp
                };
                for _ in 0..n {
                    let mut edit = match first.take() {
                        Some(e) => e,
                        None => self.animal_reward(actor, &part.item)?,
                    };
                    let item = edit.insert.as_mut().ok_or("missing part")?;
                    if let Some(mut f) = item.food() {
                        let factor = size
                            * ratio
                            * decay as f32
                            * cut.map_or(1., |c| c.boost * if ground { 0.6 } else { 1. });
                        let mut random = || factor * (0.9 + rng.below(20001) as f32 / 100000.);
                        f.hunger_change = f.base_hunger.or(f.hunger_change).map(|h| h * random());
                        f.base_hunger = f.hunger_change;
                        f.nutrition = f.nutrition.map(|v| v.map(|a| a * random()));
                        *item = item.with_food(&f).ok_or("cannot encode meat")?;
                    }
                    if let Some(c) = cut {
                        *item = item
                            .with_custom_name(Some(&c.name))
                            .ok_or("cannot name meat")?;
                    }
                    self.award_xp(actor, condition, "Butchering", xp);
                    out.push(edit);
                }
            }
        }
        Ok(out)
    }
}
