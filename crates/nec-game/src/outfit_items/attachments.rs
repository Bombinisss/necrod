use super::{weighted_pick, OutfitAppearance, OutfitAttachment, OutfitItems, OutfitRng};
use crate::inventory::ItemCatalog;
use crate::lua_table::{table_after, Table, Value};
use crate::inventory::Inventory;
use std::collections::{BTreeMap, HashMap};

const PREFIX: &str = "AttachedWeaponDefinitions.";
const CUSTOM_PREFIX: &str = "attachedWeaponCustomOutfit.";

#[derive(Debug, Clone)]
struct Attachment {
    chance: u32,
    day_survived: i32,
    outfits: Vec<String>,
    locations: Vec<String>,
    weapons: Vec<String>,
    ensure_item: Option<String>,
}

#[derive(Debug, Clone)]
struct CustomOutfit {
    chance: usize,
    limit: usize,
    definitions: Vec<String>,
}

#[derive(Debug, Clone, Default)]
pub(super) struct Definitions {
    global: BTreeMap<String, Attachment>,
    custom: HashMap<String, CustomOutfit>,
}

fn strings(table: &Table, key: &str) -> Vec<String> {
    let mut strings: Vec<_> = table
        .table(key)
        .into_iter()
        .flat_map(|table| &table.array)
        .filter_map(|entry| match entry {
            Value::Str(value) => Some(value.clone()),
            _ => None,
        })
        .collect();
    strings.sort_unstable();
    strings
}

impl Definitions {
    pub(super) fn parse(source: &str) -> Self {
        let mut definitions = Self::default();
        for line in source.lines().map(str::trim_start) {
            let Some((assignment, right)) = line.split_once('=') else {
                continue;
            };
            let Some(name) = assignment.trim_end().strip_prefix(PREFIX) else {
                continue;
            };
            if !right.trim_start().starts_with('{') {
                continue;
            }
            let marker = &line[..assignment.len() + 1];
            let Some(table) = table_after(source, marker) else {
                continue;
            };
            let Some(chance) = table.number("chance") else {
                continue;
            };
            if let Some(outfit) = name.strip_prefix(CUSTOM_PREFIX) {
                let references = table
                    .table("weapons")
                    .into_iter()
                    .flat_map(|table| &table.array)
                    .filter_map(|entry| match entry {
                        Value::Reference(path) => path.strip_prefix(PREFIX).map(str::to_owned),
                        _ => None,
                    })
                    .collect();
                definitions.custom.insert(
                    outfit.to_owned(),
                    CustomOutfit {
                        chance: chance as usize,
                        limit: table.number("maxitem").unwrap_or(1.0) as usize,
                        definitions: references,
                    },
                );
            } else {
                definitions.global.insert(
                    name.to_owned(),
                    Attachment {
                        chance: chance as u32,
                        day_survived: table.number("daySurvived").unwrap_or_default() as i32,
                        outfits: strings(&table, "outfit"),
                        locations: strings(&table, "weaponLocation"),
                        weapons: strings(&table, "weapons"),
                        ensure_item: table.string("ensureItem").map(str::to_owned),
                    },
                );
            }
        }
        definitions
    }
}

impl Attachment {
    fn applies_to(&self, outfit: &str, age_days: f32) -> bool {
        if self.day_survived > 0 {
            age_days > self.day_survived as f32
        } else {
            self.outfits.is_empty() || self.outfits.iter().any(|name| name == outfit)
        }
    }
}

pub(super) struct Rules<'a> {
    pub chance: u8,
    pub age_days: f32,
    pub filter: Option<&'a Inventory>,
}

impl OutfitItems {
    pub(super) fn roll_attachments(
        &self,
        outfit: &str,
        rules: Rules<'_>,
        catalog: &ItemCatalog,
        appearance: &mut OutfitAppearance,
        rng: &mut OutfitRng,
    ) {
        if let Some(custom) = self.attachments.custom.get(outfit) {
            let mut candidates: Vec<_> = custom
                .definitions
                .iter()
                .filter_map(|name| self.attachments.global.get(name))
                .collect();
            let mut selected = 0;
            while rng.below(100) < custom.chance && selected < custom.limit {
                let Some(index) = weighted_pick(
                    candidates
                        .iter()
                        .enumerate()
                        .filter(|(_, entry)| entry.applies_to(outfit, rules.age_days))
                        .map(|(index, entry)| (index, entry.chance)),
                    rng,
                ) else {
                    break;
                };
                let definition = candidates.remove(index);
                self.add_attachment(definition, catalog, rules.filter, appearance, rng);
                selected += 1;
            }
            // A filtered custom selection still spends its roll.
            if selected > 0 {
                return;
            }
        }
        if rng.below(100) >= usize::from(rules.chance) {
            return;
        }
        let candidates = self
            .attachments
            .global
            .values()
            .filter(|entry| entry.applies_to(outfit, rules.age_days));
        if let Some(definition) = weighted_pick(candidates.map(|entry| (entry, entry.chance)), rng)
        {
            self.add_attachment(definition, catalog, rules.filter, appearance, rng);
        }
    }

    fn add_attachment(
        &self,
        definition: &Attachment,
        catalog: &ItemCatalog,
        filter: Option<&Inventory>,
        appearance: &mut OutfitAppearance,
        rng: &mut OutfitRng,
    ) {
        let Some(weapon) = rng.pick_index(definition.weapons.len()) else {
            return;
        };
        let full_type = &definition.weapons[weapon];
        if filter.is_some_and(|inventory| !inventory.zombie_attachment_allowed(full_type)) {
            return;
        }
        let Some(info) = catalog.lookup(full_type).and_then(|id| catalog.info(id)) else {
            return;
        };
        rng.resume_after_item_creation();
        let maximum = info.script.condition_max;
        let minimum = maximum.saturating_sub(5).max(2).min(maximum);
        let condition = if minimum < maximum {
            minimum + rng.below(usize::from(maximum - minimum)) as u8
        } else {
            maximum
        };
        let Some(location) = rng.pick_index(definition.locations.len()) else {
            return;
        };
        let location = &definition.locations[location];
        appearance
            .attachments
            .retain(|entry| &entry.location != location);
        appearance.attachments.push(OutfitAttachment {
            location: location.clone(),
            full_type: full_type.clone(),
            condition,
        });
        if let Some(stem) = definition
            .ensure_item
            .as_deref()
            .and_then(|name| catalog.lookup(name))
            .and_then(|id| catalog.info(id))
            .and_then(|item| item.script.clothing_item.as_deref())
            .filter(|stem| {
                !appearance
                    .garments
                    .iter()
                    .any(|garment| garment.stem == *stem)
            })
        {
            appearance.garments.extend(self.roll_asset(stem, 1.0, rng));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{loot::Rng, population::Sandbox};

    #[test]
    fn positive_day_gate_precedes_outfit_and_requires_strictly_greater_age() {
        let mut def = Attachment {
            chance: 1,
            day_survived: 30,
            outfits: vec!["Police".into()],
            weapons: vec![],
            locations: vec![],
            ensure_item: None,
        };
        assert!(!def.applies_to("Police", 30.));
        assert!(def.applies_to("Generic01", 30.01));
        def.day_survived = 0;
        assert!(def.applies_to("Police", 0.));
        assert!(!def.applies_to("Generic01", 31.));
    }

    #[test]
    fn zombie_loot_filter_skips_the_selected_attachment_and_its_corpse_link() {
        let media = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
        let data = crate::GameData::load(&media, "Muldraugh, KY").unwrap();
        let mut inventory = data.inventory(Box::new(nec_persist::MemoryStore::new()), 43);
        let id = inventory.catalog().lookup("Base.Machete").unwrap();
        for (remove, list, rate, allowed) in [
            (false, "Base.Machete", 0, true),
            (true, "Base.Machete", 1, false),
            (true, "Base.Fork, Machete", 1, false),
            (true, "Base.Fork", 0, false),
            (true, "Base.Fork", 1, true),
        ] {
            let sandbox = Sandbox::parse(&format!(
                "RemoveZombieLoot = {remove},\nLootItemRemovalList = \"{list}\",\nFarmingLootNew = {rate},\nZombieLore = {{ ChanceOfAttachedWeapon = 100, }},"
            ));
            assert_eq!(sandbox.remove_zombie_loot, remove);
            assert_eq!(sandbox.chance_of_attached_weapon, 100);
            inventory.configure_loot(&sandbox, true);
            let look = data.outfit_items.live_appearance(
                ("HockeyPsycho", false, 1_195_591_200),
                &inventory, &sandbox, 0., &mut Rng::new(1),
            );
            assert_eq!(look.attachments.len(), usize::from(allowed), "{remove} {list} {rate}");
            let corpse = inventory.dress_outfit(look.garments, look.attachments);
            assert_eq!(corpse.attached.len(), usize::from(allowed));
            assert_eq!(corpse.container.items.iter().any(|item| item.registry_id() == id), allowed);
        }
    }
}
