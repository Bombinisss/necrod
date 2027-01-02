//! Stock ItemPickerJava loot categories and their sandbox settings.
use crate::{inventory::ItemCatalog, population::Sandbox, scripts::ItemScript};
use std::collections::HashSet;

// Keep the option names beside the category indices. The preset values
// are the installed Apocalypse defaults used by Sandbox::default.
macro_rules! categories {
    ($($kind:ident => ($option:literal, $default:literal)),+ $(,)?) => {
        #[derive(Clone, Copy, Debug, PartialEq, Eq)]
        pub enum Category { $($kind,)+ Generator }
        const OPTIONS: &[&str] = &[$($option,)+];
        impl Default for Rates {
            fn default() -> Self {
                Self { values: [$($default,)+], factors: [0.05, 0.2, 0.6, 1.0, 2.0, 3.0] }
            }
        }
    };
}

categories! {
    Food => ("FoodLootNew", 0.8),
    Literature => ("LiteratureLootNew", 0.6),
    SkillBook => ("SkillBookLoot", 0.6),
    RecipeResource => ("RecipeResourceLoot", 0.6),
    Medical => ("MedicalLootNew", 0.6),
    SurvivalGears => ("SurvivalGearsLootNew", 0.6),
    CannedFood => ("CannedFoodLootNew", 0.6),
    Weapon => ("WeaponLootNew", 0.6),
    RangedWeapon => ("RangedWeaponLootNew", 1.2),
    Ammo => ("AmmoLootNew", 0.6),
    Mechanics => ("MechanicsLootNew", 0.6),
    Other => ("OtherLootNew", 0.8),
    Clothing => ("ClothingLootNew", 0.6),
    Container => ("ContainerLootNew", 0.6),
    Key => ("KeyLootNew", 0.4),
    Media => ("MediaLootNew", 0.6),
    Memento => ("MementoLootNew", 0.6),
    Cookware => ("CookwareLootNew", 0.6),
    Material => ("MaterialLootNew", 0.6),
    Farming => ("FarmingLootNew", 0.6),
    Tool => ("ToolLootNew", 0.6),
}
const FACTORS: [(&str, f64, f64); 6] = [
    ("InsaneLootFactor", 0.0, 0.2),
    ("ExtremeLootFactor", 0.05, 0.6),
    ("RareLootFactor", 0.2, 1.0),
    ("NormalLootFactor", 0.6, 2.0),
    ("CommonLootFactor", 1.0, 3.0),
    ("AbundantLootFactor", 2.0, 4.0),
];

#[derive(Clone, Debug, PartialEq)]
pub struct Rates {
    values: [f32; OPTIONS.len()],
    factors: [f32; FACTORS.len()],
}

impl Rates {
    pub fn bounds(key: &str) -> Option<(f64, f64)> {
        if OPTIONS.contains(&key) {
            return Some((0.0, 4.0));
        }
        FACTORS.iter().find(|f| f.0 == key).map(|f| (f.1, f.2))
    }

    pub(crate) fn set(&mut self, key: &str, value: &str) {
        let Some((min, max)) = Self::bounds(key) else {
            return;
        };
        let Ok(n) = value.parse::<f64>() else { return };
        if !n.is_finite() {
            return;
        }
        let n = n.clamp(min, max) as f32;
        if let Some(i) = OPTIONS.iter().position(|name| *name == key) {
            self.values[i] = n;
        } else if let Some(i) = FACTORS.iter().position(|f| f.0 == key) {
            self.factors[i] = n;
        }
    }

    pub fn wire_options(&self) -> impl Iterator<Item = (&'static str, String)> + '_ {
        OPTIONS
            .iter()
            .copied()
            .zip(self.values)
            .chain(FACTORS.iter().map(|f| f.0).zip(self.factors))
            .map(|(key, value)| (key, value.to_string()))
    }

    pub fn key(&self) -> f32 {
        self.values[Category::Key as usize]
    }
    pub fn canned_food(&self) -> f32 {
        self.values[Category::CannedFood as usize]
    }
    fn generator(&self, setting: u8) -> f32 {
        match setting {
            1 => 0.0,
            2..=7 => self.factors[usize::from(setting - 2)],
            _ => 0.6,
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Traits {
    pub display: String,
    pub medical: bool,
    pub mechanics: bool,
    pub survival: bool,
    pub canned: bool,
    pub media: bool,
}

fn tagged(item: &ItemScript, tag: &str) -> bool {
    item.tags.iter().any(|name| {
        name.rsplit(':')
            .next()
            .is_some_and(|s| s.eq_ignore_ascii_case(tag))
    })
}

pub fn category(full_type: &str, item: &ItemScript) -> Category {
    use Category::*;
    let t = &item.loot;
    let display = t.display.as_str();
    let kind = item.kind.as_str();
    if full_type.rsplit('.').next() == Some("Generator") || tagged(item, "Generator") {
        Generator
    } else if display == "Memento" || tagged(item, "IsMemento") {
        Memento
    } else if t.medical || matches!(display, "FirstAid" | "FirstAidWeapon") {
        Medical
    } else if t.mechanics || matches!(display, "VehicleMaintenance" | "VehicleMaintenanceWeapon") {
        Mechanics
    } else if matches!(display, "Material" | "MaterialWeapon") {
        Material
    } else if matches!(display, "Gardening" | "GardeningWeapon") || tagged(item, "FarmingLoot") {
        Farming
    } else if matches!(display, "Tool" | "ToolWeapon") {
        Tool
    } else if matches!(display, "Cooking" | "CookingWeapon") {
        Cookware
    } else if t.survival
        || matches!(
            display,
            "Fishing" | "FishingWeapon" | "Trapping" | "Camping" | "FireSource"
        )
    {
        SurvivalGears
    } else if kind == "food" || display == "Food" {
        if kind == "food"
            && !t.canned
            && item
                .food
                .days_fresh
                .is_some_and(|days| days != 1_000_000_000)
        {
            Food
        } else {
            CannedFood
        }
    } else if display == "Ammo"
        || tagged(item, "AmmoCase")
        || (kind == "normal" && item.ammo_type.is_some())
    {
        Ammo
    } else if kind == "weapon" && !item.weapon.ranged {
        Weapon
    } else if matches!(kind, "weaponpart" | "weapon") || tagged(item, "FirearmLoot") {
        RangedWeapon
    } else if matches!(kind, "key" | "keyring") || tagged(item, "KeyRing") {
        Key
    } else if item.capacity > 0 || kind == "container" || display == "Bag" {
        Container
    } else if display == "SkillBook" {
        SkillBook
    } else if display == "RecipeResource" {
        RecipeResource
    } else if kind == "literature" {
        Literature
    } else if kind == "clothing" {
        Clothing
    } else if t.media {
        Media
    } else {
        Other
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Environment {
    pub density: u8,
    pub maximum: u8,
    pub days: u16,
    pub rural: f32,
}

impl Default for Environment {
    fn default() -> Self {
        Self {
            density: 0,
            maximum: 20,
            days: 3650,
            rural: 0.5,
        }
    }
}

impl Environment {
    pub fn multiplier(self, world_hours: f64, start_days: u32) -> f32 {
        // IsoGridSquare.getSquareRegion returns "General" outside named
        // regions, so ordinary map squares never take the null-region path.
        let maximum = u32::from(self.maximum);
        let limit = u32::from(self.days);
        let percent = if limit == 0 {
            maximum
        } else {
            let days = ((world_hours / 24.) as u32).saturating_add(start_days);
            maximum * days.clamp(1, limit) / limit
        };
        1.0 - percent.min(100) as f32 / 100.0
    }

    fn bonus(self, intensity: u8, disabled: bool, roll: u32) -> f32 {
        let delta = f32::from(intensity) / 255.0;
        let intensity = if disabled || roll as f32 <= delta * 10.0 {
            8.0
        } else {
            (0.06 + 11.94 * delta).min(8.0)
        };
        intensity * f32::from(self.density)
    }
}

#[derive(Default)]
pub struct Policy {
    pub environment: Environment,
    pub world_hours: f64,
    start_days: u32,
    cached: Option<[f32; OPTIONS.len()]>,
    removed: HashSet<String>,
    generator: f32,
    no_zombies: bool,
    creation_disabled: bool,
}

impl Policy {
    pub fn configure(&mut self, sandbox: &Sandbox, initialize: bool) {
        // IsoWorld initializes the category cache. Live sandbox edits still
        // change the generator factors, removal list and population selection.
        if initialize || self.cached.is_none() {
            self.cached = Some(sandbox.loot_rates.values);
        }
        self.environment = sandbox.loot_environment;
        self.start_days = u32::from(sandbox.time_since_apocalypse.saturating_sub(1)) * 30;
        self.generator = sandbox.loot_rates.generator(sandbox.generator_spawning);
        // Tagged items also react to Advanced PopulationMultiplier zero.
        // IsoMetaChunk only checks the world selector via getZombiesDisabled.
        self.no_zombies = sandbox.zombies.multiplier() == 0.0;
        self.creation_disabled = sandbox.zombies.stock_options().0 == 6;
        self.removed = sandbox
            .loot_item_removal_list
            .split(',')
            .map(|s| {
                s.chars()
                    .filter(|c| !c.is_ascii_whitespace())
                    .collect::<String>()
            })
            .filter(|s| !s.is_empty())
            .collect();
    }

    /// ItemPickerJava.getLootModifier, without the density and age roll adjustments.
    pub(crate) fn story_modifier(&self, catalog: &ItemCatalog, name: &str) -> f32 {
        let Some(rates) = &self.cached else {
            return 1.;
        };
        let lookup = if catalog.lookup(name).is_some() {
            name
        } else {
            name.strip_suffix("Empty").unwrap_or(name)
        };
        let Some(info) = catalog.lookup(lookup).and_then(|id| catalog.info(id)) else {
            return rates[Category::Other as usize];
        };
        if self.removed.contains(lookup)
            || self.removed.contains(lookup.split_once('.').map_or(lookup, |(_, short)| short))
        {
            return 0.;
        }
        match category(&info.full_type, &info.script) {
            Category::Generator => self.generator,
            kind => rates[kind as usize],
        }
    }

    pub fn density_bonus(&self, intensity: Option<u8>, rng: &mut super::Rng) -> f32 {
        if self.environment.density == 0 {
            return 0.;
        }
        intensity.map_or(0., |i| {
            self.environment
                .bonus(i, self.creation_disabled, rng.below(300))
        })
    }

    pub fn chance(
        &self,
        catalog: &ItemCatalog,
        name: &str,
        weight: f32,
        junk: bool,
        density: f32,
    ) -> f32 {
        let (lookup, registry) = match catalog.lookup(name) {
            Some(id) => (name, Some(id)),
            None => {
                let base = name.strip_suffix("Empty").unwrap_or(name);
                (base, catalog.lookup(base))
            }
        };
        let info = registry.and_then(|reg| catalog.info(reg));
        let mut rate = 1.0;
        let mut base = weight;
        if junk {
            base *= 1.4
        }
        if let Some(rates) = &self.cached {
            let category = if let Some(info) = info {
                let item = &info.script;
                let full = &info.full_type;
                if !self.removed.is_empty()
                    && (self.removed.contains(lookup)
                        || self
                            .removed
                            .contains(lookup.split_once('.').map_or(lookup, |(_, short)| short)))
                {
                    return 0.0;
                }
                if self.no_zombies && tagged(item, "MoreWhenNoZombies") {
                    base *= 2.0
                }
                category(full, item)
            } else {
                Category::Other
            };
            rate = if category == Category::Generator {
                self.generator
            } else {
                rates[category as usize]
            };
            if junk && rate > 0.0 {
                rate = 1.0
            }
        }
        if rate == 0.0 {
            return 0.;
        }
        let ignore = junk
            || (density != 0.
                && info.is_some_and(|info| {
                    let item = &info.script;
                    item.kind == "food"
                        || item.loot.display == "Memento"
                        || tagged(item, "IsMemento")
                        || tagged(item, "IgnoreZombieDensity")
                }));
        let bonus = if ignore { 0. } else { density };
        (base * 100.0 * rate + bonus)
            * self
                .environment
                .multiplier(self.world_hours, self.start_days)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    #[test]
    fn population_bonus_and_diminishing_loot_follow_stock_limits() {
        let env = Sandbox::parse("ZombiePopLootEffect = 20, MaximumDiminishedLoot = 100, DaysUntilMaximumDiminishedLoot = 60, RuralLooted = 0.25,").loot_environment;
        assert_eq!(env.rural, 0.25);
        assert_eq!(env.multiplier(0., 0), 0.99);
        assert_eq!(env.multiplier(23.99, 30), 0.5);
        assert_eq!(env.multiplier(720., 30), 0.);
        assert_eq!(env.multiplier(10000., 0), 0.);
        assert_eq!(Environment { days: 0, ..env }.multiplier(0., 0), 0.);
        assert_eq!(env.bonus(0, false, 0), 160.);
        assert!((env.bonus(0, false, 1) - 1.2).abs() < 0.0001);
        assert_eq!(env.bonus(0, true, 1), 160.);
        assert_eq!(env.bonus(255, false, 299), 160.);
        assert_eq!(env.bonus(51, false, 2), 160.);
        assert!((env.bonus(51, false, 3) - 48.96).abs() < 0.001);
    }

    #[test]
    fn advanced_population_zero_does_not_disable_meta_chunk_density() {
        let sandbox = Sandbox::parse("VERSION = 6, Zombies = 4, ZombiePopLootEffect = 20, ZombieConfig = { PopulationMultiplier = 0.0, },");
        let mut policy = Policy::default();
        policy.configure(&sandbox, true);
        assert!(policy.no_zombies);
        assert!(!policy.creation_disabled);
        let mut rng = super::super::Rng::new(1);
        assert_eq!(policy.density_bonus(None, &mut rng), 0.);
        assert!(policy.density_bonus(Some(0), &mut rng) < 2.);
        policy.configure(&sandbox.overridden_by("VERSION = 6, Zombies = 6,"), false);
        assert_eq!(policy.density_bonus(Some(0), &mut rng), 160.);
    }

    #[test]
    fn all_stock_loot_sliders_cache_until_reload_but_generator_factors_are_live() {
        let scripts = crate::scripts::scan(
            &Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets/scripts"),
        ).unwrap();
        let catalog = ItemCatalog::from_scripts(&scripts);
        let mut sample = std::collections::BTreeMap::new();
        for (name, script) in scripts.items.iter().zip(&scripts.item_scripts) {
            let full = format!("{}.{}", name.module, name.name);
            if catalog.lookup(&full).is_some() {
                sample.entry(format!("{:?}", category(&full, script))).or_insert(full);
            }
        }
        let mut policy = Policy::default();
        for key in OPTIONS {
            let kind = key.strip_suffix("LootNew").or_else(|| key.strip_suffix("Loot")).unwrap();
            let name = &sample[kind];
            let mut sandbox = Sandbox::parse(&format!("VERSION = 6, {key} = 4,"));
            policy.configure(&sandbox, true);
            assert_eq!(policy.story_modifier(&catalog, name), 4., "{key} {name}");
            assert_eq!(policy.chance(&catalog, name, 1., false, 0.), 400., "{key}");
            assert_eq!(policy.chance(&catalog, name, 1., true, 0.), 140., "{key}");
            sandbox = sandbox.overridden_by(&format!("{key} = 0,"));
            policy.configure(&sandbox, false);
            assert_eq!(policy.story_modifier(&catalog, name), 4., "{key}");
            policy.configure(&sandbox, true);
            assert_eq!(policy.chance(&catalog, name, 1., false, 160.), 0., "{key}");
            assert_eq!(policy.chance(&catalog, name, 1., true, 160.), 0., "{key}");
        }
        for (index, (key, _, max)) in FACTORS.iter().enumerate() {
            let sandbox = Sandbox::parse(&format!("GeneratorSpawning = {}, {key} = {max},", index + 2));
            policy.configure(&sandbox, false);
            assert_eq!(policy.story_modifier(&catalog, "Base.Generator"), *max as f32, "{key}");
        }
        policy.configure(&Sandbox::parse("GeneratorSpawning = 1,"), false);
        assert_eq!(policy.story_modifier(&catalog, "Base.Generator"), 0.);
    }

    #[test]
    fn stock_categories_follow_installed_scripts() {
        let scripts = crate::scripts::scan(
            &Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets/scripts"),
        )
        .unwrap();
        let catalog = ItemCatalog::from_scripts(&scripts);
        let mut results = std::collections::BTreeMap::new();
        for (name, script) in scripts.items.iter().zip(&scripts.item_scripts) {
            let full = format!("{}.{}", name.module, name.name);
            let kind = category(&full, script);
            results.insert(full, format!("{kind:?}"));
        }
        // Optional full stock client oracle captured from Item.getLootType.
        crate::oracles::loot(&results);
        for (name, expected) in [
            ("Apple", "Food"),
            ("Hammer", "Tool"),
            ("Nails", "Material"),
            ("Key1", "Key"),
            ("Generator", "Generator"),
            ("VHS_Home", "Media"),
            ("Disc_Retail", "Media"),
        ] {
            assert_eq!(results[&format!("Base.{name}")], expected, "{name}");
        }
        let mut policy = Policy::default();
        let mut sandbox = Sandbox::parse("VERSION = 6, Zombies = 6, FoodLootNew = 2.0, ToolLootNew = 0, KeyLootNew = 0.5, GeneratorSpawning = 4, RareLootFactor = 0.8,");
        policy.configure(&sandbox, true);
        assert_eq!(policy.chance(&catalog, "Apple", 10., false, 0.), 2000.);
        assert_eq!(policy.chance(&catalog, "Base.Apple", 10., true, 0.), 1400.);
        assert_eq!(policy.chance(&catalog, "Hammer", 10., true, 0.), 0.);
        assert_eq!(policy.chance(&catalog, "Key1", 10., false, 0.), 1000.);
        assert_eq!(policy.chance(&catalog, "Generator", 10., false, 0.), 800.);
        assert_eq!(policy.chance(&catalog, "Apple", 10., false, 160.), 2000.);
        assert_eq!(policy.chance(&catalog, "Hammer", 10., false, 160.), 0.);
        assert_eq!(policy.chance(&catalog, "Notepad", 10., false, 160.), 760.);
        assert_eq!(policy.chance(&catalog, "Notepad", 10., true, 160.), 1400.);
        sandbox = sandbox.overridden_by("FoodLootNew = 0, ToolLootNew = 1, GeneratorSpawning = 1,");
        policy.configure(&sandbox, false);
        assert_eq!(policy.chance(&catalog, "Apple", 10., false, 0.), 2000.);
        assert_eq!(policy.chance(&catalog, "Hammer", 10., false, 0.), 0.);
        assert_eq!(policy.chance(&catalog, "Generator", 10., true, 0.), 0.);
        sandbox.loot_item_removal_list = "Base.Apple, Key1".to_owned();
        policy.configure(&sandbox, false);
        // Removal compares the original distribution spelling and its short form.
        assert_eq!(policy.chance(&catalog, "Apple", 10., true, 0.), 1400.);
        assert_eq!(policy.chance(&catalog, "Base.Apple", 10., true, 0.), 0.);
        assert_eq!(policy.chance(&catalog, "Key1", 10., false, 0.), 0.);
        assert_eq!(policy.chance(&catalog, "Base.Key1", 10., false, 0.), 0.);
        sandbox.loot_item_removal_list.clear();
        policy.configure(&sandbox, true);
        assert_eq!(policy.chance(&catalog, "Apple", 10., true, 0.), 0.);
        assert_eq!(policy.chance(&catalog, "Hammer", 10., false, 0.), 1000.);
    }
}
