//! Where zombies come from (`docs/M5-ZOMBIES.md` 6b): the minimum viable spawner.
//!
//! For each chunk the server serves, the cell header's **zombie-intensity** byte is
//! filtered by the stock density mask and scaled by the sandbox's population settings.
//! That many squares are picked, and each
//! zombie gets a position, a `walkType` from `ZombieLore.Speed` and an `outfitId` from
//! the room's `ZombiesZoneDefinition` entry (generic when the room has none). The server
//! writes no zombie AI: this only decides who exists and where.
//!
//! This module builds initial placements. The server owns population changes over time.

use std::collections::{HashMap, HashSet};
use std::path::Path;

use nec_proto::zombie::ZombiePacket;
use nec_world::{Chunk, ChunkSquare};

use crate::loot::Rng;
use crate::lua_table::{table_after, Table, Value};

mod density;

/// The sandbox preset the server's options are read from. **The spec does not say which
/// preset**; `Apocalypse` is the game's default.
pub const DEFAULT_PRESET: &str = "Apocalypse";

/// Build 42's one-based Zombie Count selector.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum ZombieCount {
    Insane = 1,
    VeryHigh,
    High,
    Normal,
    Low,
    None,
}

impl ZombieCount {
    fn from_option(value: u32) -> Option<Self> {
        match value {
            1 => Some(Self::Insane),
            2 => Some(Self::VeryHigh),
            3 => Some(Self::High),
            4 => Some(Self::Normal),
            5 => Some(Self::Low),
            6 => Some(Self::None),
            _ => None,
        }
    }

    fn default_multiplier(self) -> f64 {
        // ZombiePopulationMultiplierTable in the pinned build's defines.lua.
        match self {
            Self::Insane => 2.5,
            Self::VeryHigh => 1.6,
            Self::High => 1.2,
            Self::Normal => 0.65,
            Self::Low => 0.15,
            Self::None => 0.0,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum ZombiePopulation {
    /// Direct multiplier from an older Necrod configuration.
    Legacy(u32),
    /// Stock selector and the separately editable advanced multiplier.
    Stock {
        selection: ZombieCount,
        multiplier: f64,
    },
}

impl ZombiePopulation {
    fn stock(selection: ZombieCount) -> Self {
        Self::Stock {
            selection,
            multiplier: selection.default_multiplier(),
        }
    }

    pub fn multiplier(self) -> f64 {
        match self {
            Self::Legacy(value) => f64::from(value),
            // IsoWorld.getZombiesDisabled checks the selector independently.
            Self::Stock {
                selection: ZombieCount::None,
                ..
            } => 0.0,
            Self::Stock { multiplier, .. } => multiplier,
        }
    }

    /// Stock-compatible population fields for a client joining the world.
    pub fn stock_options(self) -> (u8, f64) {
        match self {
            Self::Stock {
                selection,
                multiplier,
            } => (selection as u8, multiplier),
            Self::Legacy(0) => (ZombieCount::None as u8, 0.0),
            Self::Legacy(value) => (ZombieCount::Normal as u8, f64::from(value.min(4))),
        }
    }

    fn with_options(self, zombies: Option<u32>, advanced: Option<f64>, stock: bool) -> Self {
        if let Some(value) = zombies {
            return if let Some(selection) = ZombieCount::from_option(value).filter(|_| stock) {
                Self::Stock {
                    selection,
                    // SandboxOptions.readLuaFile and load replace only supplied
                    // fields. The selector's UI preset is not a server override.
                    multiplier: advanced.unwrap_or_else(|| match self {
                        Self::Stock { multiplier, .. } => multiplier,
                        Self::Legacy(_) => selection.default_multiplier(),
                    }),
                }
            } else {
                Self::Legacy(value)
            };
        }
        match advanced {
            Some(multiplier) => {
                let (option, _) = self.stock_options();
                let selection =
                    ZombieCount::from_option(u32::from(option)).expect("valid stock selector");
                Self::Stock {
                    selection,
                    multiplier,
                }
            }
            None => self,
        }
    }

    fn count(self, chunk_seed: u64, density: f64, scale: f64) -> u32 {
        let expected = self.multiplier() * scale * density;
        let whole = expected as u32;
        let fraction = expected.fract();
        if fraction == 0.0 {
            return whole;
        }
        // Round fractional chunks deterministically in aggregate, using a separate
        // draw so the count cannot shift the existing square and appearance rolls.
        let roll = Rng::new(chunk_seed ^ 0xb417_59a6_b876_0b15).next_u64() >> 11;
        let draw = roll as f64 / (1_u64 << 53) as f64;
        whole.saturating_add(u32::from(draw < fraction))
    }
}

/// Advanced stock population settings (`ZombieConfig`).
#[derive(Debug, Clone, PartialEq)]
pub struct PopulationTiming {
    pub voronoi_noise: bool,
    pub uniform_distribution: bool,
    pub start_multiplier: f64,
    pub peak_multiplier: f64,
    pub peak_day: u16,
    pub respawn_hours: f64,
    pub respawn_unseen_hours: f64,
    pub respawn_multiplier: f64,
    pub redistribute_hours: f64,
    pub trim_threshold: u16,
}

impl Default for PopulationTiming {
    fn default() -> Self {
        Self {
            voronoi_noise: true,
            uniform_distribution: false,
            start_multiplier: 1.0,
            peak_multiplier: 1.5,
            peak_day: 28,
            respawn_hours: 72.0,
            respawn_unseen_hours: 16.0,
            respawn_multiplier: 0.1,
            redistribute_hours: 12.0,
            trim_threshold: 300,
        }
    }
}

impl PopulationTiming {
    /// Scale the population target from day zero through the peak day, then hold it.
    pub fn multiplier_at(&self, world_age_hours: f64) -> f64 {
        let fraction = (world_age_hours / (24.0 * f64::from(self.peak_day))).clamp(0.0, 1.0);
        self.start_multiplier + (self.peak_multiplier - self.start_multiplier) * fraction
    }

    /// Scale the rounded cell quota in the native worker's arithmetic order.
    pub fn stock_cell_target(&self, base: u32, world_age_hours: f64) -> u32 {
        let days = world_age_hours as f32 / 24.0;
        let peak_day = f32::from(self.peak_day);
        let peak = base as f32 * self.peak_multiplier as f32;
        if days >= peak_day {
            return peak as u32;
        }
        let start = base as f32 * self.start_multiplier as f32;
        (start + (peak - start) * (days / peak_day)) as u32
    }

    /// Scale a respawn anchor's quota. The native worker rounds the endpoints first.
    pub fn stock_respawn_chunk_target(&self, base: u32, world_age_hours: f64) -> u32 {
        let days = world_age_hours as f32 / 24.0;
        let peak_day = f32::from(self.peak_day);
        let peak = (base as f32 * self.peak_multiplier as f32).ceil();
        if days >= peak_day {
            return peak as u32;
        }
        let start = (base as f32 * self.start_multiplier as f32).ceil();
        (start + (peak - start) * (days / peak_day)) as u32
    }

    /// Apply a ZombieConfig key. An absent result means another subsystem owns the key.
    pub fn set(&mut self, key: &str, value: &str) -> Option<bool> {
        let (field, upper) = match key {
            "PopulationStartMultiplier" => (&mut self.start_multiplier, 4.0),
            "PopulationPeakMultiplier" => (&mut self.peak_multiplier, 4.0),
            "RespawnHours" => (&mut self.respawn_hours, 8760.0),
            "RespawnUnseenHours" => (&mut self.respawn_unseen_hours, 8760.0),
            "RespawnMultiplier" => (&mut self.respawn_multiplier, 1.0),
            "RedistributeHours" => (&mut self.redistribute_hours, 8760.0),
            "PopulationPeakDay" => return Some(Self::set_integer(&mut self.peak_day, value, 1..=365)),
            "ZombiesCountBeforeDelete" => {
                return Some(Self::set_integer(&mut self.trim_threshold, value, 0..=5000));
            }
            _ => return None,
        };
        Some(value.parse::<f64>().is_ok_and(|number| {
            if !(0.0..=upper).contains(&number) {
                return false;
            }
            *field = number;
            true
        }))
    }

    fn set_integer(field: &mut u16, value: &str, range: std::ops::RangeInclusive<u16>) -> bool {
        value.parse::<u16>().is_ok_and(|number| {
            if !range.contains(&number) {
                return false;
            }
            *field = number;
            true
        })
    }

    pub fn wire_options(&self) -> [(&'static str, String); 10] {
        [
            (
                "Distribution",
                if self.uniform_distribution { "2" } else { "1" }.to_owned(),
            ),
            ("ZombieVoronoiNoise", self.voronoi_noise.to_string()),
            ("ZombieConfig.PopulationStartMultiplier", self.start_multiplier.to_string()),
            ("ZombieConfig.PopulationPeakMultiplier", self.peak_multiplier.to_string()),
            ("ZombieConfig.PopulationPeakDay", self.peak_day.to_string()),
            ("ZombieConfig.RespawnHours", self.respawn_hours.to_string()),
            ("ZombieConfig.RespawnUnseenHours", self.respawn_unseen_hours.to_string()),
            ("ZombieConfig.RespawnMultiplier", self.respawn_multiplier.to_string()),
            ("ZombieConfig.RedistributeHours", self.redistribute_hours.to_string()),
            ("ZombieConfig.ZombiesCountBeforeDelete", self.trim_threshold.to_string()),
        ]
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LootRespawn {
    pub interval: i32,
    pub seen_hours: i32,
    pub max_items: i32,
    pub construction_prevents: bool,
}

impl Default for LootRespawn {
    fn default() -> Self {
        Self { interval: 0, seen_hours: 0, max_items: 5, construction_prevents: true }
    }
}

impl LootRespawn {
    // LootRespawn.checkChunk uses a seven-hour offset in the marker only.
    pub fn marker(self, age: f64) -> Option<i32> {
        if self.interval <= 0 || !age.is_finite() || age < f64::from(self.interval) {
            return None;
        }
        let periods = (age / f64::from(self.interval)) as i32;
        Some(periods.saturating_mul(self.interval).saturating_add(7))
    }

    pub fn eligible_zone(self, kind: &str, construction: bool, unseen: f32) -> bool {
        matches!(kind, "TownZone" | "TownZones" | "TrailerPark")
            && !(self.construction_prevents && construction)
            && (self.seen_hours == 0 || unseen > self.seen_hours as f32)
    }
}

/// The sandbox values spawning uses (`media/lua/shared/Sandbox/<preset>.lua`).
#[derive(Debug, Clone, PartialEq)]
pub struct Sandbox {
    pub zombies: ZombiePopulation,
    pub population_timing: PopulationTiming,
    /// `ZombieLore.Speed`: 1 sprinters, 2 fast shamblers, 3 shamblers, 4 random. **The
    /// meaning is not in the spec**; this is the game's own option text.
    pub speed: u8,
    /// `ZombieLore.Toughness`: tough, normal, fragile, or random (1 through 4).
    pub toughness: u8,
    /// `ZombieLore.SprinterPercentage`: with `Speed = 4`, the share that sprint.
    pub sprinter_percentage: u8,
    /// `ZombieLore.PlayerSpawnZombieRemoval` (`M5-ZOMBIES.md` 6b): 1 the spawn building and a
    /// 15-square margin, 2 the building, 3 the room, 4 nothing.
    pub player_spawn_removal: u8,
    /// `ZombieLore.Strength` (1, 2 or 3): sets how many zombies drag a character down.
    pub strength: u8,
    /// `ZombieLore.ZombiesDragDown`.
    pub zombies_drag_down: bool,
    pub zombie_armor_factor: f32,
    pub zombie_max_defense: u8,
    /// Top-level `RearVulnerability` (6c2): 1 full rear penalty, 2 half, 3 none.
    pub rear_vulnerability: u8,
    /// `ZombieLore.ActiveOnly` (6c2's `activeOnly`): 1 always active, 2 only at day, 3 only at night.
    pub active_only: u8,
    /// The client simulating each zombie applies these ZombieLore settings.
    pub zombie_sight: u8,
    pub zombie_hearing: u8,
    /// `ZombieLore.ChanceOfAttachedWeapon`, the fallback after outfit-specific rolls.
    pub chance_of_attached_weapon: u8,
    pub clothing_degradation: u8,
    pub no_black_clothes: bool,
    pub blood_splat_lifespan_days: u16,
    pub blood_level: u8,
    pub loot_environment: crate::loot::rates::Environment,
    pub rolls_multiplier: f64,
    pub loot_rates: crate::loot::rates::Rates,
    pub remove_story_loot: bool,
    pub remove_zombie_loot: bool,
    pub loot_respawn: LootRespawn,
    pub loot_item_removal_list: String,
    pub world_item_removal_list: String,
    pub hours_for_world_item_removal: f64,
    pub item_removal_list_blacklist_toggle: bool,
    pub locked_houses: u8,
    pub zone_story_chance: u8,
    pub survivor_house_chance: u8,
    pub generator_spawning: u8,
    pub start_year: u8,
    pub start_month: u8,
    pub start_day: u8,
    pub start_time: u8,
    pub day_length: u8,
    pub minutes_per_page: f64,
    pub literature_cooldown: u16,
    pub temperature: u8,
    pub rain: u8,
    pub day_night_cycle: u8,
    pub climate_cycle: u8,
    pub fog_cycle: u8,
    pub maximum_fire_fuel_hours: u8,
    pub time_since_apocalypse: u8,
    pub construction_bonus_points: u8,
    pub erosion_speed: u8,
    pub erosion_days: i32,
    pub annotated_map_chance: u8,
    pub maximum_looted: u8,
    pub maximum_looted_building_rooms: u8,
    pub days_until_maximum_looted: u16,
    pub maximum_rat_index: u8,
    pub days_until_maximum_rat_index: u16,
    pub house_alarm_frequency: u8,
    pub house_alarm_decay: u8,
    pub transmission: u8,
    pub mortality: u8,
    pub reanimate: u8,
    pub disable_fake_dead: u8,
    pub firearm_damage_chance: u8,
    pub firearm_jam_multiplier: f64,
    pub firearm_moodle_multiplier: f32,
    pub firearm_weather_multiplier: f32,
    pub firearm_headgear_effect: bool,
    pub injury_severity: u8,
    pub wound_infection_factor: f32,
    pub decaying_corpse_health_impact: u8,
    pub hours_for_corpse_removal: f32,
    pub zombie_health_impact: bool,
    pub bone_fracture: bool,
    pub easy_climbing: bool,
    pub endurance_regen: u8,
    pub stats_decrease: u8,
    pub nutrition: bool,
    pub enable_tainted_water_text: bool,
    pub muscle_strain_factor: f64,
    pub discomfort_factor: f64,
    pub dismantle_xp_cutoff: u8,
    pub food_rot_speed: u8,
    pub compost_time: u8,
    pub fridge_factor: u8,
    pub rotten_food_removal_days: i32,
    pub car_damage_on_impact: u8,
    pub player_damage_from_crash: bool,
    pub pedestrian_damage: u8,
    pub multi_hit_zombies: bool,
    pub water_shut: i32,
    pub pump: PumpSandbox,
    pub generator: crate::electricity::Rules,
    pub animal_pregnancy_time: u8,
    pub animal_ranch_chance: u8,
    pub animal_egg_hatch: u8,
    pub animal_wool_inc: u8,
    pub animal_milk_inc: u8,
    pub animal_grass_regrow_time: u16,
}

#[derive(Debug, Clone, PartialEq)]
pub struct PumpSandbox {
    pub electricity_shut: i32,
    pub infinite: bool,
    pub minimum: f32,
    pub maximum: f32,
    pub empty_chance: u8,
}

impl Default for PumpSandbox {
    fn default() -> Self {
        Self {
            electricity_shut: 14,
            infinite: false,
            minimum: 0.0,
            maximum: 0.7,
            empty_chance: 20,
        }
    }
}

impl Default for Sandbox {
    /// Legacy defaults for callers that do not load a stock preset.
    fn default() -> Self {
        Self {
            zombies: ZombiePopulation::Legacy(4),
            population_timing: PopulationTiming::default(),
            speed: 4,
            toughness: 4,
            sprinter_percentage: 0,
            player_spawn_removal: 1,
            strength: 2,
            zombies_drag_down: true,
            zombie_armor_factor: 2.0,
            zombie_max_defense: 85,
            rear_vulnerability: 3,
            active_only: 1,
            zombie_sight: 5,
            zombie_hearing: 5,
            chance_of_attached_weapon: 6,
            clothing_degradation: 3,
            no_black_clothes: true,
            blood_splat_lifespan_days: 0,
            blood_level: 3,
            loot_environment: Default::default(),
            rolls_multiplier: 1.0,
            loot_rates: Default::default(),
            remove_story_loot: false,
            remove_zombie_loot: false,
            loot_respawn: LootRespawn::default(),
            loot_item_removal_list: String::new(),
            world_item_removal_list: "Base.Hat,Base.Glasses,Base.Dung_Turkey,Base.Dung_Chicken,Base.Dung_Cow,Base.Dung_Deer,Base.Dung_Mouse,Base.Dung_Pig,Base.Dung_Rabbit,Base.Dung_Rat,Base.Dung_Sheep".into(),
            hours_for_world_item_removal: 24.0,
            item_removal_list_blacklist_toggle: false,
            locked_houses: 4,
            zone_story_chance: 3,
            survivor_house_chance: 3,
            generator_spawning: 5,
            start_year: 1,
            start_month: 7,
            start_day: 9,
            start_time: 2,
            day_length: 4,
            minutes_per_page: 2.0,
            literature_cooldown: 90,
            temperature: 3,
            rain: 3,
            day_night_cycle: 1,
            climate_cycle: 1,
            fog_cycle: 1,
            maximum_fire_fuel_hours: 8,
            time_since_apocalypse: 1,
            erosion_speed: 3,
            erosion_days: 0,
            construction_bonus_points: 3,
            annotated_map_chance: 4,
            maximum_looted: 25,
            maximum_looted_building_rooms: 50,
            days_until_maximum_looted: 90,
            maximum_rat_index: 25,
            days_until_maximum_rat_index: 90,
            house_alarm_frequency: 4,
            house_alarm_decay: 2,
            transmission: 1,
            mortality: 5,
            reanimate: 3,
            disable_fake_dead: 1,
            firearm_damage_chance: 2,
            firearm_jam_multiplier: 0.0,
            firearm_moodle_multiplier: 1.0,
            firearm_weather_multiplier: 1.0,
            firearm_headgear_effect: true,
            injury_severity: 2,
            wound_infection_factor: 0.0,
            decaying_corpse_health_impact: 3,
            hours_for_corpse_removal: -1.0,
            zombie_health_impact: false,
            bone_fracture: true,
            easy_climbing: false,
            endurance_regen: 3,
            stats_decrease: 3,
            nutrition: false,
            enable_tainted_water_text: true,
            muscle_strain_factor: 1.0,
            discomfort_factor: 1.0,
            dismantle_xp_cutoff: 0,
            food_rot_speed: 3,
            compost_time: 2,
            fridge_factor: 3,
            rotten_food_removal_days: -1,
            car_damage_on_impact: 3,
            player_damage_from_crash: true,
            pedestrian_damage: 1,
            multi_hit_zombies: false,
            water_shut: 14,
            pump: PumpSandbox::default(),
            generator: crate::electricity::Rules::default(),
            animal_pregnancy_time: 4,
            animal_ranch_chance: 5,
            animal_egg_hatch: 4,
            animal_wool_inc: 4,
            animal_milk_inc: 4,
            animal_grass_regrow_time: 240,
        }
    }
}

// Read literal table entries without evaluating server-provided Lua.
// Presets and server files may put several fields on one line.
fn sandbox_entries(line: &str) -> Vec<&str> {
    let mut fields = Vec::new();
    let mut start = 0;
    let mut quote = None;
    let mut escaped = false;
    for (i, ch) in line.char_indices() {
        if let Some(end) = quote {
            if escaped {
                escaped = false;
            } else if ch == '\\' {
                escaped = true;
            } else if ch == end {
                quote = None;
            }
            continue;
        }
        match ch {
            '"' | '\'' => quote = Some(ch),
            '-' if line[i..].starts_with("--") => {
                fields.push(line[start..i].trim());
                return fields;
            }
            ',' | ';' | '{' | '}' => {
                let end = if ch == '{' { i + 1 } else { i };
                fields.push(line[start..end].trim());
                if ch == '}' {
                    fields.push("}");
                }
                start = i + 1;
            }
            _ => {}
        }
    }
    fields.push(line[start..].trim());
    fields
}

/// Direct scalar options in a stock SandboxVars table or an option fragment.
/// Nested groups such as ZombieConfig have their own namespace.
pub fn sandbox_options(lua: &str) -> impl Iterator<Item = (&str, &str)> {
    sandbox_fields(lua).filter_map(|(group, key, value)| group.is_none().then_some((key, value)))
}

/// A stock table has scalar fields and one level of named option groups.
/// Keep the group so e.g. XP Strength and zombie Strength cannot collide.
pub fn sandbox_fields(lua: &str) -> impl Iterator<Item = (Option<&str>, &str, &str)> {
    let mut depth = 0usize;
    let mut group = None;
    lua.lines().flat_map(sandbox_entries).filter_map(move |entry| {
        if entry == "}" {
            depth = depth.saturating_sub(1);
            if depth == 0 {
                group = None;
            }
            return None;
        }
        if let Some(prefix) = entry.strip_suffix('{') {
            let name = prefix.trim().trim_end_matches('=').trim();
            if depth != 0 || !matches!(name, "" | "return" | "SandboxVars") {
                if depth == 0 {
                    group = Some(name);
                }
                depth += 1;
            }
            return None;
        }
        let (key, value) = entry.split_once('=')?;
        (depth <= 1).then_some((group, key.trim(), value.trim()))
    })
}

#[test]
fn sandbox_options_respect_quotes_groups_and_inline_fields() {
    let lua = r#"SandboxVars = { VehicleEasyUse = true, DamageToPlayerFromHitByACar = 3,
        Label = "a,--b"; ZombieConfig = { VehicleEasyUse = false }, -- InitialGas = 1
        InitialGas = 6 }"#;
    assert_eq!(sandbox_options(lua).collect::<Vec<_>>(), [
        ("VehicleEasyUse", "true"), ("DamageToPlayerFromHitByACar", "3"),
        ("Label", "\"a,--b\""), ("InitialGas", "6"),
    ]);
}

impl Sandbox {
    pub(crate) fn stats_decrease_multiplier(&self) -> f64 {
        match self.stats_decrease {
            1 => 2.0,
            2 => 1.6,
            4 => 0.8,
            5 => 0.65,
            _ => 1.0,
        }
    }

    /// Apply a stock `SandboxOptions.save` snapshot.
    pub fn with_options(self, options: &std::collections::BTreeMap<String, String>) -> Self {
        use std::fmt::Write as _;
        let mut lua = String::new();
        for (name, value) in options
            .iter()
            .filter(|(name, _)| !name.contains('.') && name.as_str() != "Zombies")
        {
            if value
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || ".+-".contains(c))
            {
                let _ = writeln!(lua, "{name} = {value},");
            }
        }
        lua.push_str("ZombieLore = {\n");
        for (name, value) in options {
            if let Some(name) = name.strip_prefix("ZombieLore.") {
                if value
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || ".+-".contains(c))
                {
                    let _ = writeln!(lua, "{name} = {value},");
                }
            }
        }
        let mut sandbox = self.overridden_by(&lua);
        // Wire values are unquoted. A list can contain commas and spaces
        // that are not valid in the numeric settings above.
        if let Some(list) = options.get("WorldItemRemovalList") {
            sandbox.world_item_removal_list.clone_from(list);
        }
        if let Some(list) = options.get("LootItemRemovalList") {
            sandbox.loot_item_removal_list.clone_from(list);
        }
        let count = options.get("Zombies").and_then(|value| value.parse().ok());
        let advanced = options
            .get("ZombieConfig.PopulationMultiplier")
            .and_then(|value| parse_population_multiplier(value));
        sandbox.zombies = sandbox.zombies.with_options(count, advanced, true);
        for (name, value) in options {
            if let Some(key) = name.strip_prefix("ZombieConfig.") {
                sandbox.population_timing.set(key, value);
            }
        }
        sandbox
    }
    pub fn minutes_per_day(&self) -> f64 {
        match self.day_length {
            1 => 15.0,
            2 => 30.0,
            3 => 60.0,
            4 => 90.0,
            28 => 1.0,
            29 => 2.0,
            30 => 5.0,
            5.. => f64::from(self.day_length - 3) * 60.0,
            _ => 90.0,
        }
    }

    /// IsoChunk.addItemOnGround only consults the loot modifier when
    /// RemoveStoryLoot is enabled. StringConfigOption strips CSV whitespace.
    pub fn story_loot_allowed(&self, item: &str, modifier: f32) -> bool {
        if !self.remove_story_loot {
            return true;
        }
        let short = item.split_once('.').map_or(item, |(_, name)| name);
        modifier != 0. && !self.loot_item_removal_list.split(',').any(|entry| {
            let name = entry.chars().filter(|c| !c.is_ascii_whitespace());
            name.clone().eq(item.chars()) || name.eq(short.chars())
        })
    }

    /// SandboxOptions.getCurrentRatIndex uses whole days including the preset offset.
    pub fn current_rat_index(&self, world_hours: f64) -> u32 {
        let maximum = u32::from(self.maximum_rat_index);
        let limit = u32::from(self.days_until_maximum_rat_index);
        self.age_scaled_chance(world_hours, maximum, limit, false)
    }

    pub fn looted_chance(&self, world_hours: f64, rich: bool) -> u32 {
        self.age_scaled_chance(world_hours, self.maximum_looted.into(), self.days_until_maximum_looted.into(), rich)
    }

    fn age_scaled_chance(&self, world_hours: f64, maximum: u32, limit: u32, rich: bool) -> u32 {
        if maximum == 0 || limit == 0 {
            return maximum;
        }
        let offset = u32::from(self.time_since_apocalypse.saturating_sub(1)) * 30;
        let days = ((world_hours / 24.) as u32).saturating_add(offset).clamp(1, limit);
        let chance = maximum * days / limit;
        (if rich { chance * 3 / 2 } else { chance }).max(1)
    }

    pub fn world_age_days(&self, elapsed_ms: u64) -> f32 {
        let starting_age = f32::from(self.time_since_apocalypse.saturating_sub(1)) * 30.0;
        starting_age + (elapsed_ms as f64 / (self.minutes_per_day() * 60_000.0)) as f32
    }

    /// Read the spawning and appearance settings, using the preset defaults
    /// for omitted fields.
    pub fn parse(lua: &str) -> Self {
        Self::default().overridden_by(lua)
    }

    /// This sandbox with the keys `lua` sets replaced: how a server's own `SandboxVars.lua`
    /// sits on top of the preset (a key it does not mention keeps the preset's value).
    pub fn overridden_by(self, lua: &str) -> Self {
        self.overridden_by_format(lua, false)
    }

    fn overridden_by_format(self, lua: &str, mut stock: bool) -> Self {
        let mut sandbox = self;
        let mut in_lore = false;
        let mut in_zombie_config = false;
        let mut zombies = None;
        let mut population_multiplier = None;
        for line in lua.lines().flat_map(sandbox_entries) {
            if line.starts_with("ZombieLore") && line.contains('{') {
                in_lore = true;
                continue;
            }
            if in_lore && line.starts_with('}') {
                in_lore = false;
                continue;
            }
            if line.starts_with("ZombieConfig") && line.contains('{') {
                in_zombie_config = true;
                continue;
            }
            if in_zombie_config && line.starts_with('}') {
                in_zombie_config = false;
                continue;
            }
            let Some((key, value)) = line.split_once('=') else {
                continue;
            };
            let key = key.trim();
            let value = value.trim().trim_end_matches(',').trim();
            if in_zombie_config {
                if key == "PopulationMultiplier" {
                    population_multiplier = parse_population_multiplier(value);
                } else {
                    sandbox.population_timing.set(key, value);
                }
                continue;
            }
            let number = value.parse::<u32>().ok();
            match (in_lore, key, number) {
                (false, "Version" | "VERSION", Some(6)) => stock = true,
                (false, "Distribution", Some(mode @ 1..=2)) => {
                    sandbox.population_timing.uniform_distribution = mode == 2;
                }
                (false, "ZombieVoronoiNoise", _) => {
                    if let Ok(enabled) = value.parse() {
                        sandbox.population_timing.voronoi_noise = enabled;
                    }
                }
                (false, "NoBlackClothes", _) => {
                    if let Ok(enabled) = value.parse() {
                        sandbox.no_black_clothes = enabled;
                    }
                }
                (false, "ClothingDegradation", Some(n @ 1..=4)) => {
                    sandbox.clothing_degradation = n as u8
                }
                (false, "WorldItemRemovalList", _) => {
                    sandbox.world_item_removal_list = value.trim_matches(['"', '\'']).to_owned();
                }
                (false, "HoursForWorldItemRemoval", _) => {
                    if let Ok(hours) = value.parse::<f64>() {
                        if (0.0..=i32::MAX as f64).contains(&hours) {
                            sandbox.hours_for_world_item_removal = hours;
                        }
                    }
                }
                (false, "ItemRemovalListBlacklistToggle", _) => {
                    if let Ok(enabled) = value.parse::<bool>() {
                        sandbox.item_removal_list_blacklist_toggle = enabled;
                    }
                }
                (false, "LootItemRemovalList", _) => {
                    sandbox.loot_item_removal_list = value.trim_matches(['"', '\'']).to_owned();
                }
                (false, "HoursForLootRespawn", Some(n)) if n <= i32::MAX as u32 => {
                    sandbox.loot_respawn.interval = n as i32;
                }
                (false, "SeenHoursPreventLootRespawn", Some(n)) if n <= i32::MAX as u32 => {
                    sandbox.loot_respawn.seen_hours = n as i32;
                }
                (false, "MaxItemsForLootRespawn", Some(n)) if n <= i32::MAX as u32 => {
                    sandbox.loot_respawn.max_items = n as i32;
                }
                (false, "ConstructionPreventsLootRespawn", _) => {
                    if let Ok(enabled) = value.parse() {
                        sandbox.loot_respawn.construction_prevents = enabled;
                    }
                }
                (false, "RemoveZombieLoot", _) => {
                    if let Ok(enabled) = value.parse() {
                        sandbox.remove_zombie_loot = enabled;
                    }
                }
                (false, "RemoveStoryLoot", _) => {
                    if let Ok(enabled) = value.parse() {
                        sandbox.remove_story_loot = enabled;
                    }
                }
                (false, "ZombiePopLootEffect", Some(n)) => sandbox.loot_environment.density = n.min(20) as u8,
                (false, "MaximumDiminishedLoot", Some(n)) => sandbox.loot_environment.maximum = n.min(100) as u8,
                (false, "DaysUntilMaximumDiminishedLoot", Some(n)) => sandbox.loot_environment.days = n.min(3650) as u16,
                (false, "RuralLooted", _) => {
                    if let Ok(n) = value.parse::<f32>() {
                        if n.is_finite() {
                            sandbox.loot_environment.rural = n.clamp(0., 2.);
                        }
                    }
                }
                (false, "RollsMultiplier", _) => {
                    if let Ok(n) = value.parse::<f64>() {
                        if n.is_finite() {
                            sandbox.rolls_multiplier = n.clamp(0.1, 100.0);
                        }
                    }
                }
                (false, name, _) if crate::loot::rates::Rates::bounds(name).is_some() => {
                    sandbox.loot_rates.set(name, value);
                }
                (false, "WaterShutModifier", _) => {
                    if let Ok(days) = value.trim().trim_end_matches(',').trim().parse() {
                        sandbox.water_shut = days;
                    }
                }
                (false, "ElecShutModifier", _) => {
                    if let Ok(days) = value.parse::<i32>() {
                        sandbox.pump.electricity_shut = days.max(-1);
                    }
                }
                (false, "Alarm", Some(n @ 1..=6)) => sandbox.house_alarm_frequency = n as u8,
                (false, "AlarmDecay", Some(n @ 1..=6)) => sandbox.house_alarm_decay = n as u8,
                (false, "GeneratorTileRange", Some(range)) => {
                    sandbox.generator.radius = range.clamp(1, 100) as u8;
                }
                (false, "GeneratorVerticalPowerRange", Some(range)) => {
                    sandbox.generator.vertical_range = range.clamp(1, 15) as u8;
                }
                (false, "GeneratorFuelConsumption", _) => {
                    if let Ok(multiplier) = value.parse::<f64>() {
                        if multiplier.is_finite() {
                            sandbox.generator.fuel_consumption = multiplier.clamp(0.0, 100.0);
                        }
                    }
                }
                (false, "MultiHitZombies", _) => {
                    if let Ok(enabled) = value.parse() {
                        sandbox.multi_hit_zombies = enabled;
                    }
                }
                (false, "AllowExteriorGenerator", _) => {
                    if let Ok(allow) = value.parse() {
                        sandbox.generator.allow_exterior = allow;
                    }
                }
                (false, "FuelStationGasInfinite", _) => {
                    if let Ok(infinite) = value.parse() {
                        sandbox.pump.infinite = infinite;
                    }
                }
                (false, "FuelStationGasMin" | "FuelStationGasMax", _) => {
                    if let Ok(ratio) = value.parse::<f32>() {
                        if ratio.is_finite() {
                            let bound = if key == "FuelStationGasMin" {
                                &mut sandbox.pump.minimum
                            } else {
                                &mut sandbox.pump.maximum
                            };
                            *bound = ratio.clamp(0.0, 1.0);
                        }
                    }
                }
                (false, "FuelStationGasEmptyChance", Some(n)) => {
                    sandbox.pump.empty_chance = n.min(100) as u8;
                }
                (false, "AnimalPregnancyTime", Some(n @ 1..=6)) => {
                    sandbox.animal_pregnancy_time = n as u8
                }
                (false, "AnimalRanchChance", Some(n @ 1..=7)) => sandbox.animal_ranch_chance = n as u8,
                (false, "AnimalEggHatch", Some(n @ 1..=6)) => sandbox.animal_egg_hatch = n as u8,
                (false, "AnimalWoolIncModifier", Some(n @ 1..=6)) => sandbox.animal_wool_inc = n as u8,
                (false, "AnimalGrassRegrowTime", Some(n @ 1..=9999)) => sandbox.animal_grass_regrow_time = n as u16,
                (false, "AnimalMilkIncModifier", Some(n @ 1..=6)) => sandbox.animal_milk_inc = n as u8,
                (false, "GeneratorSpawning", Some(n @ 1..=7)) => sandbox.generator_spawning = n as u8,
                (false, "StartMonth", Some(n @ 1..=12)) => sandbox.start_month = n as u8,
                (false, "StartYear", Some(n @ 1..=100)) => sandbox.start_year = n as u8,
                (false, "StartDay", Some(n @ 1..=31)) => sandbox.start_day = n as u8,
                (false, "StartTime", Some(n @ 1..=9)) => sandbox.start_time = n as u8,
                (false, "LiteratureCooldown", Some(n @ 1..=365)) => sandbox.literature_cooldown = n as u16,
                (false, "MinutesPerPage", _) => {
                    if let Ok(minutes) = value.parse::<f64>() {
                        if (0.0..=60.0).contains(&minutes) {
                            sandbox.minutes_per_page = minutes;
                        }
                    }
                }
                (false, "DayLength", Some(n @ 1..=30)) => sandbox.day_length = n as u8,
                (false, "ZoneStoryChance", Some(n @ 1..=7)) => sandbox.zone_story_chance = n as u8,
                (false, "SurvivorHouseChance", Some(n @ 1..=7)) => sandbox.survivor_house_chance = n as u8,
                (false, "LockedHouses", Some(n @ 1..=6)) => sandbox.locked_houses = n as u8,
                (false, "Temperature", Some(n @ 1..=5)) => sandbox.temperature = n as u8,
                (false, "Rain", Some(n @ 1..=5)) => sandbox.rain = n as u8,
                (false, "DayNightCycle", Some(n @ 1..=3)) => sandbox.day_night_cycle = n as u8,
                (false, "ClimateCycle", Some(n @ 1..=6)) => sandbox.climate_cycle = n as u8,
                (false, "FogCycle", Some(n @ 1..=3)) => sandbox.fog_cycle = n as u8,
                (false, "MaximumFireFuelHours", Some(n @ 1..=168)) => {
                    sandbox.maximum_fire_fuel_hours = n as u8;
                }
                (false, "FirearmUseDamageChance", Some(n @ 1..=3)) => {
                    sandbox.firearm_damage_chance = n as u8
                }
                (false, "FirearmJamMultiplier", _) => {
                    if let Ok(multiplier) = value.parse::<f64>() {
                        if multiplier.is_finite() {
                            sandbox.firearm_jam_multiplier = multiplier.clamp(0.0, 10.0);
                        }
                    }
                }
                (false, "FirearmMoodleMultiplier" | "FirearmWeatherMultiplier", _) => {
                    if let Ok(multiplier) = value.parse::<f32>() {
                        if multiplier.is_finite() {
                            let setting = if key == "FirearmMoodleMultiplier" {
                                &mut sandbox.firearm_moodle_multiplier
                            } else {
                                &mut sandbox.firearm_weather_multiplier
                            };
                            *setting = multiplier.clamp(0.0, 10.0);
                        }
                    }
                }
                (false, "InjurySeverity", Some(n @ 1..=3)) => sandbox.injury_severity = n as u8,
                (false, "DecayingCorpseHealthImpact", Some(n @ 1..=5)) => {
                    sandbox.decaying_corpse_health_impact = n as u8;
                }
                (false, "HoursForCorpseRemoval", _) => {
                    if let Ok(hours) = value.parse::<f32>() {
                        if hours.is_finite() {
                            sandbox.hours_for_corpse_removal = hours.clamp(-1.0, 2_147_483_647.0);
                        }
                    }
                }
                (false, "ZombieHealthImpact", _) => {
                    if let Ok(enabled) = value.parse() {
                        sandbox.zombie_health_impact = enabled;
                    }
                }
                (false, "WoundInfectionFactor", _) => {
                    if let Ok(factor) = value.parse::<f32>() {
                        if factor.is_finite() {
                            sandbox.wound_infection_factor = factor.clamp(0.0, 10.0);
                        }
                    }
                }
                (false, "FirearmHeadGearEffect", _) => {
                    if let Ok(enabled) = value.parse() {
                        sandbox.firearm_headgear_effect = enabled;
                    }
                }
                (false, "BoneFracture", _) => {
                    if let Ok(enabled) = value.parse() {
                        sandbox.bone_fracture = enabled;
                    }
                }
                (false, "EasyClimbing", _) => {
                    if let Ok(enabled) = value.parse() {
                        sandbox.easy_climbing = enabled;
                    }
                }
                (false, "EndRegen", Some(n @ 1..=5)) => sandbox.endurance_regen = n as u8,
                (false, "StatsDecrease", Some(n @ 1..=5)) => sandbox.stats_decrease = n as u8,
                (false, "EnableTaintedWaterText", _) => {
                    if let Ok(enabled) = value.parse() {
                        sandbox.enable_tainted_water_text = enabled;
                    }
                }
                (false, "Nutrition", _) => {
                    if let Ok(enabled) = value.parse() {
                        sandbox.nutrition = enabled;
                    }
                }
                (false, "MuscleStrainFactor" | "DiscomfortFactor", _) => {
                    if let Ok(factor) = value.parse::<f64>() {
                        if factor.is_finite() {
                            let factor = factor.clamp(0.0, 10.0);
                            if key == "DiscomfortFactor" {
                                sandbox.discomfort_factor = factor;
                            } else {
                                sandbox.muscle_strain_factor = factor;
                            }
                        }
                    }
                }
                (false, "FoodRotSpeed", Some(n @ 1..=5)) => sandbox.food_rot_speed = n as u8,
                (false, "CompostTime", Some(n @ 1..=8)) => sandbox.compost_time = n as u8,
                (false, "LevelForDismantleXPCutoff", Some(n @ 0..=10)) => sandbox.dismantle_xp_cutoff = n as u8,
                (false, "FridgeFactor", Some(n @ 1..=6)) => sandbox.fridge_factor = n as u8,
                (false, "DaysForRottenFoodRemoval", _) => {
                    if let Ok(days) = value.parse::<i32>() {
                        sandbox.rotten_food_removal_days = days.max(-1);
                    }
                }
                (false, "BloodSplatLifespanDays", Some(days @ 0..=365)) => {
                    sandbox.blood_splat_lifespan_days = days as u16;
                }
                (false, "CarDamageOnImpact", Some(n @ 1..=5)) => {
                    sandbox.car_damage_on_impact = n as u8
                }
                (false, "BloodLevel", Some(n @ 1..=5)) => sandbox.blood_level = n as u8,
                (false, "DamageToPlayerFromHitByACar", Some(n @ 1..=5)) => {
                    sandbox.pedestrian_damage = n as u8
                }
                (false, "PlayerDamageFromCrash", _) => {
                    sandbox.player_damage_from_crash =
                        value.trim().trim_end_matches(',').trim() == "true";
                }
                (false, "AnnotatedMapChance", Some(n @ 1..=6)) => sandbox.annotated_map_chance = n as u8,
                (false, "MaximumLooted", Some(n @ 0..=200)) => sandbox.maximum_looted = n as u8,
                (false, "MaximumLootedBuildingRooms", Some(n @ 0..=200)) => {
                    sandbox.maximum_looted_building_rooms = n as u8
                }
                (false, "DaysUntilMaximumLooted", Some(n @ 0..=3650)) => {
                    sandbox.days_until_maximum_looted = n as u16
                }
                (false, "MaximumRatIndex", Some(n @ 0..=50)) => sandbox.maximum_rat_index = n as u8,
                (false, "DaysUntilMaximumRatIndex", Some(n @ 0..=365)) => {
                    sandbox.days_until_maximum_rat_index = n as u16
                }
                (false, "ErosionSpeed", Some(n @ 1..=5)) => sandbox.erosion_speed = n as u8,
                (false, "ConstructionBonusPoints", Some(n @ 1..=5)) => sandbox.construction_bonus_points = n as u8,
                (false, "ErosionDays", _) => {
                    if let Ok(days @ -1..=36500) = value.parse::<i32>() {
                        sandbox.erosion_days = days;
                    }
                }
                (false, "TimeSinceApo", Some(n @ 1..=13)) => {
                    sandbox.time_since_apocalypse = n as u8
                }
                (false, "Zombies", Some(n)) => zombies = Some(n),
                (false, "RearVulnerability", Some(n)) => {
                    sandbox.rear_vulnerability = n.min(255) as u8;
                }
                (true, "ActiveOnly", Some(n @ 1..=3)) => sandbox.active_only = n as u8,
                (true, "Sight", Some(n @ 1..=5)) => sandbox.zombie_sight = n as u8,
                (true, "Hearing", Some(n @ 1..=5)) => sandbox.zombie_hearing = n as u8,
                (true, "Speed", Some(n @ 1..=4)) => sandbox.speed = n as u8,
                (true, "Toughness", Some(n @ 1..=4)) => sandbox.toughness = n as u8,
                (true, "Transmission", Some(n @ 1..=4)) => sandbox.transmission = n as u8,
                (true, "Mortality", Some(n @ 1..=7)) => sandbox.mortality = n as u8,
                (true, "Reanimate", Some(n @ 1..=6)) => sandbox.reanimate = n as u8,
                (true, "DisableFakeDead", Some(n @ 1..=3)) => sandbox.disable_fake_dead = n as u8,
                (true, "Strength", Some(n)) => sandbox.strength = n.min(255) as u8,
                (true, "ZombiesDragDown", _) => {
                    sandbox.zombies_drag_down = value.trim().trim_end_matches(',').trim() == "true";
                }
                (true, "ZombiesArmorFactor", _) => {
                    if let Ok(factor) = value.parse::<f32>() {
                        if (0.0..=100.0).contains(&factor) {
                            sandbox.zombie_armor_factor = factor;
                        }
                    }
                }
                (true, "ZombiesMaxDefense", Some(max @ 0..=100)) => {
                    sandbox.zombie_max_defense = max as u8;
                }
                (true, "PlayerSpawnZombieRemoval", Some(n)) => {
                    sandbox.player_spawn_removal = n.min(255) as u8;
                }
                (true, "SprinterPercentage", Some(n)) => {
                    sandbox.sprinter_percentage = n.min(100) as u8;
                }
                (true, "ChanceOfAttachedWeapon", Some(n)) => {
                    sandbox.chance_of_attached_weapon = n.min(100) as u8;
                }
                _ => {}
            }
        }
        sandbox.zombies = sandbox
            .zombies
            .with_options(zombies, population_multiplier, stock);
        sandbox
    }

    pub fn load(media: &Path, preset: &str) -> Self {
        let file = media
            .join("lua")
            .join("shared")
            .join("Sandbox")
            .join(format!("{preset}.lua"));
        let defaults = Self {
            zombies: ZombiePopulation::stock(ZombieCount::Normal),
            ..Self::default()
        };
        match std::fs::read_to_string(file) {
            Ok(text) => defaults.overridden_by_format(&text, true),
            Err(_) => defaults,
        }
    }
}

fn parse_population_multiplier(value: &str) -> Option<f64> {
    value
        .parse()
        .ok()
        .filter(|value| (0.0..=4.0).contains(value))
}

/// One outfit of a zone (`ZombiesZoneDefinition.<Zone>.<Entry>`).
#[derive(Debug, Clone, PartialEq)]
pub struct OutfitEntry {
    pub name: String,
    /// The share of the zone's zombies that get it, 0..100. Absent for a mandatory entry.
    pub chance: Option<f64>,
    pub gender: Option<String>,
    pub mandatory: bool,
    /// The exact room the entry applies to, when it names one.
    pub room: Option<String>,
}

mod stations;

/// Station entries are scoped to their authored map zones. Other room
/// selectors and the default pool remain available separately.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Outfits {
    station_entries: HashMap<String, Vec<OutfitEntry>>,
    by_room: HashMap<String, Vec<OutfitEntry>>,
    generic: Vec<OutfitEntry>,
    zones: usize,
    aliases: usize,
    entries: usize,
    custom_registrations: Option<usize>,
}

impl Outfits {
    pub fn parse(lua: &str) -> Self {
        let mut outfits = Self::default();
        let mut registrations: HashMap<&str, HashSet<String>> = HashMap::new();
        let mut aliases = HashMap::new();
        const PREFIX: &str = "ZombiesZoneDefinition.";
        const DEFAULT_INSERT: &str = "table.insert(ZombiesZoneDefinition.Default,";
        for line in lua.lines() {
            let line = line.trim_start();
            if line.starts_with(DEFAULT_INSERT) {
                if let Some(entry) = table_after(line, DEFAULT_INSERT) {
                    if let Some(name) = entry.string("name") {
                        registrations
                            .entry("Default")
                            .or_default()
                            .insert(name.to_owned());
                    }
                    outfits.add_entry(&entry, "Default");
                }
                continue;
            }
            let Some(rest) = line.strip_prefix(PREFIX) else {
                continue;
            };
            let Some((zone, after)) = rest.split_once('=') else {
                continue;
            };
            // `ZombiesZoneDefinition.Coffeshop = ZombiesZoneDefinition.CoffeeShop`: a
            // second name for a zone that has its own table (7 in the install). It is
            // a zone name and adds no entries.
            let zone = zone.trim();
            if let Some(source) = after.trim_start().strip_prefix(PREFIX) {
                outfits.zones += 1;
                outfits.aliases += 1;
                aliases.insert(zone, source.trim_end_matches([';', ' ', '\t', '\r']));
                continue;
            }
            if !after.trim_start().starts_with('{') {
                continue;
            }
            let marker = format!("{PREFIX}{zone} =");
            let Some(table) = table_after(lua, &marker) else {
                continue;
            };
            outfits.zones += 1;
            let names = registrations.entry(zone).or_default();
            // Lua keeps the final value of a repeated table key.
            let final_fields: HashMap<_, _> = table
                .fields
                .iter()
                .map(|(key, value)| (key, value))
                .collect();
            names.extend(final_fields.values().filter_map(|value| match value {
                Value::Table(entry) => entry.string("name").map(str::to_owned),
                _ => None,
            }));
            for (_, value) in &table.fields {
                let Value::Table(entry) = value else { continue };
                outfits.add_entry(entry, zone);
            }
        }
        // Stock registers aliases under their own zone names and compares the
        // resulting ZZD.<zone>.<outfit> names case-insensitively.
        if !registrations.is_empty()
            && aliases
                .values()
                .all(|source| registrations.contains_key(source))
        {
            outfits.custom_registrations = Some(
                registrations
                    .iter()
                    .map(|(&zone, names)| (zone, names))
                    .chain(
                        aliases
                            .iter()
                            .map(|(&alias, source)| (alias, &registrations[source])),
                    )
                    .flat_map(|(zone, names)| {
                        names
                            .iter()
                            .map(move |name| format!("{zone}.{name}").to_ascii_lowercase())
                    })
                    .collect::<HashSet<_>>()
                    .len(),
            );
        }
        outfits
    }

    fn add_entry(&mut self, table: &Table, zone: &str) {
        let Some(name) = table.string("name") else {
            return;
        };
        let entry = OutfitEntry {
            name: name.to_owned(),
            chance: table.number("chance"),
            gender: table.string("gender").map(str::to_owned),
            mandatory: table.string("mandatory") == Some("true")
                || table.boolean("mandatory") == Some(true),
            room: table.string("room").map(str::to_owned),
        };
        self.entries += 1;
        if matches!(zone, "Police" | "FireDept" | "PoliceState") {
            self.station_entries.entry(zone.into()).or_default().push(entry);
            return;
        }
        if let Some(room) = entry.room.clone() {
            self.by_room.entry(room).or_default().push(entry);
        } else if zone == "Default" && !entry.mandatory {
            self.generic.push(entry);
        }
    }

    pub fn load(media: &Path) -> Self {
        let file = media
            .join("lua")
            .join("shared")
            .join("NPCs")
            .join("ZombiesZoneDefinition.lua");
        std::fs::read_to_string(file)
            .map(|text| Self::parse(&text))
            .unwrap_or_default()
    }

    pub fn zone_count(&self) -> usize {
        self.zones
    }

    /// How many of the zone names are aliases of another zone.
    pub fn alias_count(&self) -> usize {
        self.aliases
    }

    pub fn entry_count(&self) -> usize {
        self.entries
    }

    /// How many distinct rooms have at least one entry.
    pub fn room_count(&self) -> usize {
        self.by_room.len()
    }

    pub fn entries_for(&self, room: &str) -> &[OutfitEntry] {
        self.by_room.get(room).map_or(&[], Vec::as_slice)
    }

    /// The outfit for a zombie in `room`: a draw over the room's entries by `chance`
    /// (percent), then a weighted pick from the installed default list. **Mandatory entries are not placed
    /// here** (they carry a `toSpawn` count and are forced, not drawn).
    pub fn pick(&self, room: Option<&str>, rng: &mut Rng) -> Option<&OutfitEntry> {
        if let Some(room) = room {
            let roll = f64::from(rng.below(10_000)) / 100.0;
            let mut upto = 0.0;
            for entry in self.entries_for(room).iter().filter(|e| !e.mandatory) {
                upto += entry.chance.unwrap_or(0.0);
                if roll < upto {
                    return Some(entry);
                }
            }
        }
        let total: f64 = self
            .generic
            .iter()
            .map(|entry| entry.chance.unwrap_or_default())
            .sum();
        let mut roll = f64::from((rng.next_u64() >> 32) as u32) / 4_294_967_296.0 * total;
        self.generic.iter().find(|entry| {
            roll -= entry.chance.unwrap_or_default();
            roll < 0.0
        })
    }
}

/// `WalkType` ordinals (`enums.md`): `WT1..5` are 0..=4, `WTSprint1..5` 5..=9,
/// `WTSlow1..3` 10..=12.
const FAST_SHAMBLER: std::ops::RangeInclusive<u32> = 0..=4;
const SPRINTER: std::ops::RangeInclusive<u32> = 5..=9;
const SHAMBLER: std::ops::RangeInclusive<u32> = 10..=12;

/// A `walkType` from `ZombieLore.Speed` (and, for random, `SprinterPercentage`).
pub fn walk_type(sandbox: &Sandbox, rng: &mut Rng) -> u8 {
    let pick = |range: &std::ops::RangeInclusive<u32>, rng: &mut Rng| {
        range.start() + rng.below(range.end() - range.start() + 1)
    };
    let ordinal = match sandbox.speed {
        1 => pick(&SPRINTER, rng),
        2 => pick(&FAST_SHAMBLER, rng),
        3 => pick(&SHAMBLER, rng),
        // Random: a sprinter with the sandbox's percentage, else any shambler.
        _ => {
            if rng.below(100) < u32::from(sandbox.sprinter_percentage) {
                pick(&SPRINTER, rng)
            } else if rng.below(8) < 5 {
                pick(&FAST_SHAMBLER, rng)
            } else {
                pick(&SHAMBLER, rng)
            }
        }
    };
    ordinal as u8
}

/// Initial `ZombiePacket.health`, in thousandths of a health unit.
fn spawn_health(sandbox: &Sandbox, rng: &mut Rng) -> i16 {
    let base = match sandbox.toughness {
        1 => 3500,
        2 => 1500,
        3 => 500,
        _ => 500 + rng.below(3000) as i16,
    };
    base + rng.below(300) as i16
}

/// Everything spawning reads from the install.
#[derive(Debug, Clone, Default)]
pub struct Population {
    pub stations: std::sync::Arc<[stations::Station]>,
    pub sandbox: Sandbox,
    pub outfits: Outfits,
    /// The persistent-outfit list an `outfitId` indexes (`M5-ZOMBIES.md` 6c).
    pub table: crate::outfit_table::OutfitTable,
    /// Authored rectangles in stock map registration order, as x, y, width, height.
    pub spawn_origins: std::sync::Arc<[[i32; 4]]>,
}

impl Population {
    pub fn load(media: &Path) -> Self {
        let outfits = Outfits::load(media);
        let mut table = crate::outfit_table::OutfitTable::load(media);
        table.zone_registrations = outfits.custom_registrations;
        Self {
            sandbox: Sandbox::load(media, DEFAULT_PRESET),
            outfits,
            table,
            stations: Default::default(),
            spawn_origins: Default::default(),
        }
    }

    pub(crate) fn load_spawn_origins(&mut self, media: &Path, game_map: &str) {
        let directories: Vec<_> = game_map.split(';').map(str::trim).collect();
        let mut origins = Vec::new();
        let mut stations = Vec::new();
        for file in ["objects.lua", "spawnOrigins.lua"] {
            for directory in directories.iter().rev() {
                let path = media.join("maps").join(directory).join(file);
                let Ok(source) = std::fs::read_to_string(&path) else {
                    continue;
                };
                if file == "objects.lua" {
                    stations::extend(&mut stations, &source);
                }
                if !source.contains("SpawnOrigin") {
                    continue;
                }
                match parse_spawn_origins(&source) {
                    Ok(rectangles) => origins.extend(rectangles),
                    Err(error) => eprintln!("zombie spawn origins {}: {error}", path.display()),
                }
            }
        }
        self.stations = stations.into();
        self.spawn_origins = origins.into();
    }

    /// How many zombies a fresh chunk holds before placement and the live cap.
    pub fn count(&self, seed: u64, chunk: (i32, i32), intensity: u8) -> u32 {
        Self::target_count(&self.sandbox, seed, chunk, intensity, 0.0)
    }

    pub fn target_count(sandbox: &Sandbox, seed: u64, chunk: (i32, i32), intensity: u8, world_age: f64) -> u32 {
        Self::target_count_with_terrain(sandbox, seed, seed as i64, chunk, intensity, world_age)
    }

    pub fn target_count_with_terrain(
        sandbox: &Sandbox, seed: u64, terrain: i64, chunk: (i32, i32), intensity: u8, world_age: f64,
    ) -> u32 {
        let timing = &sandbox.population_timing;
        let (density, scale) = match sandbox.zombies {
            ZombiePopulation::Legacy(_) => (f64::from(intensity), 1.0),
            ZombiePopulation::Stock { .. } => (
                Self::stock_density(timing, terrain, chunk, intensity),
                timing.multiplier_at(world_age),
            ),
        };
        sandbox.zombies.count(chunk_seed(seed, chunk), density, scale)
    }

    fn stock_density(timing: &PopulationTiming, terrain: i64, chunk: (i32, i32), intensity: u8) -> f64 {
        if timing.uniform_distribution {
            // ZombiePopulationManager configures UniformZombiesPerChunk.
            0.2
        } else if timing.voronoi_noise && !density::allows_population(terrain, chunk) {
            0.0
        } else {
            f64::from(intensity)
        }
    }

    /// IsoMetaGrid masks the header before IsoMetaChunk.getLootZombieIntensity.
    /// The Uniform setting affects the native worker, not this room roll.
    pub fn room_intensity(terrain: i64, chunk: (i32, i32), noise: bool, raw: u8) -> u8 {
        if noise && !density::allows_population(terrain, chunk) { 0 } else { raw }
    }

    /// Stock rounds the base quota before applying the cell's age multiplier.
    pub fn stock_base_quota(sandbox: &Sandbox, seed: u64, terrain: i64, chunk: (i32, i32), intensity: u8) -> u32 {
        let density = Self::stock_density(&sandbox.population_timing, terrain, chunk, intensity);
        let expected = (density as f32 * sandbox.zombies.multiplier() as f32 / 255.0) * 255.0;
        let mut rng = Rng::new(chunk_seed(seed, chunk) ^ 0xb417_59a6_b876_0b15);
        match expected as u32 {
            0 => u32::from((rng.below(100) as f32) < expected * 100.0),
            1 => u32::from(rng.below(100) < 50),
            whole => whole,
        }
    }

    /// The zombies of chunk `(wx, wy)`, with ids from `next_id` (called once per zombie;
    /// `None` stops the spawn, the pool being full). Deterministic in `seed` and the
    /// chunk. Squares are picked at random among the chunk's ground-level squares.
    pub fn spawn_chunk(
        &self,
        seed: u64,
        (wx, wy): (i32, i32),
        chunk: &Chunk,
        next_id: &mut dyn FnMut() -> Option<i16>,
        refuse: &dyn Fn(i32, i32) -> bool,
    ) -> Vec<ZombiePacket> {
        let count = self.count(seed, (wx, wy), chunk.intensity);
        self.place_zombies(
            &self.sandbox,
            seed,
            (wx, wy),
            chunk,
            count,
            next_id,
            &|square| !refuse(wx * 8 + i32::from(square.x), wy * 8 + i32::from(square.y)),
        )
    }

    /// Place up to a caller's population budget, using the usual spawn rules.
    pub fn place_zombies(
        &self,
        sandbox: &Sandbox,
        seed: u64,
        (wx, wy): (i32, i32),
        chunk: &Chunk,
        count: u32,
        next_id: &mut dyn FnMut() -> Option<i16>,
        eligible: &dyn Fn(&ChunkSquare) -> bool,
    ) -> Vec<ZombiePacket> {
        if count == 0 {
            return Vec::new();
        }
        let squares: Vec<_> = chunk
            .squares
            .iter()
            .filter(|s| s.z == 0)
            .filter(|s| eligible(s))
            .collect();
        if squares.is_empty() {
            return Vec::new();
        }
        let mut rng = Rng::new(chunk_seed(seed, (wx, wy)));
        let mut out = Vec::new();
        for _ in 0..count {
            let Some(id) = next_id() else { break };
            let square = squares[rng.below(squares.len() as u32) as usize];
            out.push(self.zombie_at(
                sandbox,
                id,
                (wx * 8 + i32::from(square.x), wy * 8 + i32::from(square.y)),
                square.room.as_deref(),
                &mut rng,
            ));
        }
        out
    }

    /// Create a zombie on a square already selected by the population worker.
    pub fn zombie_at(
        &self,
        sandbox: &Sandbox,
        id: i16,
        (x, y): (i32, i32),
        room: Option<&str>,
        rng: &mut Rng,
    ) -> ZombiePacket {
        self.zombie_at_level(sandbox, id, (x, y, 0), room, rng)
    }

    pub fn zombie_at_level(
        &self,
        sandbox: &Sandbox,
        id: i16,
        (x, y, z): (i32, i32, i32),
        room: Option<&str>,
        rng: &mut Rng,
    ) -> ZombiePacket {
        let station = self.station_at(x, y, z);
        let station_female = station.map(|_| rng.below(2) == 1);
        let outfit = match station {
            Some(name) => self.outfits.station_pick(name, room, station_female.unwrap(), rng)
                .or_else(|| self.outfits.pick(None, rng)),
            None => self.outfits.pick(room, rng),
        };
        let mut zombie = ZombiePacket::new(id, x as f32 + 0.5, y as f32 + 0.5);
        let variant = crate::outfit_table::pick_variant(rng);
        zombie.outfit_id = outfit
            .and_then(|entry| {
                let male = self.table.male.binary_search(&entry.name).is_ok();
                let female = self.table.female.binary_search(&entry.name).is_ok();
                let is_female = match (male, female, entry.gender.as_deref()) {
                    (false, false, _) => return None,
                    (false, true, _) => true,
                    (true, false, _) => false,
                    (_, _, Some(gender)) => gender == "female",
                    (_, _, None) => station_female.unwrap_or_else(|| rng.below(2) == 1),
                };
                self.table.id(&entry.name, is_female, variant)
            })
            .unwrap_or(0);
        zombie.health = spawn_health(sandbox, rng);
        zombie.walk_type = walk_type(sandbox, rng);
        zombie.dir_angle_rads = rng.below(628) as f32 / 100.0;
        zombie
    }
}

fn parse_spawn_origins(source: &str) -> mlua::Result<Vec<[i32; 4]>> {
    let lua = mlua::Lua::new_with(mlua::StdLib::TABLE, mlua::LuaOptions::default())?;
    let environment = lua.create_table()?;
    environment.set("objects", lua.create_table()?)?;
    let globals = lua.globals();
    for name in ["table", "ipairs", "pairs", "tonumber"] {
        environment.set(name, globals.get::<mlua::Value>(name)?)?;
    }
    lua.set_hook(
        mlua::HookTriggers::new().every_nth_instruction(5_000_000),
        |_, _| Err(mlua::Error::RuntimeError("spawn origin script exceeded its instruction limit".into())),
    )?;
    lua.load(source)
        .set_environment(environment.clone())
        .exec()?;
    let objects: mlua::Table = environment.get("objects")?;
    let mut origins = Vec::new();
    for entry in objects.sequence_values::<mlua::Table>() {
        let entry = entry?;
        if !matches!(entry.get::<String>("type").as_deref(), Ok("SpawnOrigin")) {
            continue;
        }
        let [Some(x), Some(y), Some(w), Some(h)] = ["x", "y", "width", "height"]
            .map(|field| entry.get::<i32>(field).ok())
        else {
            continue;
        };
        if [x, y, w, h].iter().all(|&value| value >= 0)
            && x.checked_add(w).is_some()
            && y.checked_add(h).is_some()
        {
            origins.push([x, y, w, h]);
        }
    }
    Ok(origins)
}

fn chunk_seed(seed: u64, (wx, wy): (i32, i32)) -> u64 {
    seed ^ (wx as u64).wrapping_mul(0x9e37_79b9_7f4a_7c15)
        ^ (wy as u64).wrapping_mul(0xc2b2_ae3d_27d4_eb4f)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn story_loot_uses_qualified_and_short_names_only_when_enabled() {
        let preset = Sandbox::parse(r#"SandboxVars = { RemoveStoryLoot = true, CannedFoodLootNew = 0.75, LootItemRemovalList = "Base.Other, Dung_Rat" }"#);
        assert_eq!(preset.loot_rates.canned_food(), 0.75);
        assert!(!preset.story_loot_allowed("Base.Dung_Rat", preset.loot_rates.canned_food()));
        assert!(!preset.story_loot_allowed("Base.Other", 1.));
        assert!(preset.story_loot_allowed("Base.Dung_RatExtra", 1.));
        assert!(preset.story_loot_allowed("Base.dung_rat", 1.));
        assert!(!preset.story_loot_allowed("Base.Unlisted", 0.));
        let disabled = preset.overridden_by("RemoveStoryLoot = false,");
        assert!(disabled.story_loot_allowed("Base.Dung_Rat", 0.));
    }

    #[test]
    fn looted_chance_follows_world_days_and_rich_zone_rounding() {
        let s = Sandbox::parse("MaximumLooted = 25, DaysUntilMaximumLooted = 90, MaximumLootedBuildingRooms = 8,");
        assert_eq!(s.maximum_looted_building_rooms, 8);
        assert_eq!(s.looted_chance(0., true), 1);
        assert_eq!(s.looted_chance(45. * 24., true), 18);
        assert_eq!(s.looted_chance(91. * 24., false), 25);
        let immediate = s.overridden_by("DaysUntilMaximumLooted = 0,");
        assert_eq!(immediate.looted_chance(0., true), 25);
        assert_eq!(immediate.overridden_by("MaximumLooted = 0,").looted_chance(0., false), 0);
    }

    #[test]
    fn rat_index_uses_whole_world_days_and_preset_months() {
        let sandbox = Sandbox::parse("MaximumRatIndex = 25, DaysUntilMaximumRatIndex = 90,");
        assert_eq!(sandbox.current_rat_index(0.), 1);
        assert_eq!(sandbox.current_rat_index(24. * 45. - 0.1), 12);
        assert_eq!(sandbox.current_rat_index(24. * 47.), 13);
        assert_eq!(sandbox.current_rat_index(24. * 100.), 25);
        assert_eq!(sandbox.clone().overridden_by("TimeSinceApo = 3,").current_rat_index(0.), 16);
        let immediate = sandbox.overridden_by("MaximumRatIndex = 50, DaysUntilMaximumRatIndex = 0,");
        assert_eq!(immediate.current_rat_index(0.), 50);
        assert_eq!(immediate.overridden_by("MaximumRatIndex = 0,").current_rat_index(2000.), 0);
    }

    #[test]
    fn authored_spawn_origins_keep_valid_rectangles_and_points() {
        let origins = parse_spawn_origins(r#"
            objects = {
                { type = 'Nav', x = 1, y = 2, width = 8, height = 8 },
                { type = 'SpawnOrigin', x = 10, y = 12, width = 3, height = 4 },
                { type = 'SpawnOrigin', x = 20, y = 24, width = 0, height = 0 },
                { type = 'SpawnOrigin', x = 30, y = 34, width = -1, height = 0 },
                { type = 'SpawnOrigin', x = 2147483647, y = 34, width = 1, height = 0 }
            }
        "#).unwrap();
        assert_eq!(origins, [[10, 12, 3, 4], [20, 24, 0, 0]]);
    }

    #[test]
    fn stock_respawn_chunk_rounds_endpoints_before_interpolating() {
        let timing = PopulationTiming {
            start_multiplier: 0.5,
            peak_multiplier: 1.1,
            peak_day: 3,
            ..PopulationTiming::default()
        };
        assert_eq!(timing.stock_respawn_chunk_target(0, 0.0), 0);
        assert_eq!(timing.stock_respawn_chunk_target(3, 0.0), 2);
        assert_eq!(timing.stock_respawn_chunk_target(3, 36.0), 3);
        assert_eq!(timing.stock_respawn_chunk_target(3, 72.0), 4);
        assert_eq!(timing.stock_respawn_chunk_target(3, 96.0), 4);
        assert_eq!(timing.stock_cell_target(3, 72.0), 3);
    }

    #[test]
    fn pinned_assets_register_the_stock_reanimated_player_index() {
        let media = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
        let table = Population::load(&media).table;
        assert_eq!(table.reanimated_player_id(false, 1), Some(0x0261_0001));
        assert_eq!(
            table.reanimated_player_id(true, 3),
            Some(0x8261_0003u32 as i32)
        );
    }
    use nec_world::ChunkSquare;

    const APOCALYPSE: &str = "
SandboxVars = {
    VERSION = 6,
    Zombies = 4,
    Distribution = 1,
    ZombieLore = {
        Speed = 4,
        SprinterPercentage = 7, -- a comment
        Toughness = 4,
    },
    Other = 3,
}
";

    fn square(x: u8, y: u8, z: i32, room: Option<&str>) -> ChunkSquare {
        ChunkSquare {
            x,
            y,
            z,
            sprites: vec![1],
            floor_overlays: None,
            removed_object_indices: Vec::new(),
            stock_nature: false,
            object_attachments: Vec::new(), wall_vine: None, forest_replacement: false,
            moved_plant: None,
            panel_slots: Vec::new(),
            stock_plant: None, generated_nature: 0,
            room: room.map(str::to_owned),
        }
    }

    fn make_chunk(intensity: u8, squares: Vec<ChunkSquare>) -> Chunk {
        Chunk {
            wilderness: false,
            squares,
            unresolved: 0,
            intensity,
        }
    }

    fn ids() -> impl FnMut() -> Option<i16> {
        let mut next = 0;
        move || {
            next += 1;
            Some(next - 1)
        }
    }

    #[test]
    fn multi_hit_zombies_uses_the_world_preset_and_local_override() {
        let preset = Sandbox::parse(include_str!("../../../assets/lua/shared/Sandbox/Apocalypse.lua"));
        assert!(!preset.multi_hit_zombies);
        let custom = preset.overridden_by("MultiHitZombies = true,");
        assert!(custom.multi_hit_zombies);
        assert!(!custom.overridden_by("MultiHitZombies = false,").multi_hit_zombies);
    }

    #[test]
    fn vehicle_pedestrian_damage_is_independent_of_occupant_damage() {
        let preset = Sandbox::parse(include_str!("../../../assets/lua/shared/Sandbox/Apocalypse.lua"));
        assert_eq!(preset.pedestrian_damage, 1);
        for level in 1..=5 {
            let rule = format!("DamageToPlayerFromHitByACar = {level},");
            let options = preset.clone().overridden_by(&rule);
            assert_eq!(options.pedestrian_damage, level);
            assert_eq!(options.player_damage_from_crash, preset.player_damage_from_crash);
            assert_eq!(options.overridden_by("DamageToPlayerFromHitByACar = 6,").pedestrian_damage, level);
        }
    }

    #[test]
    fn vehicle_blood_level_uses_stock_range() {
        assert_eq!(Sandbox::parse("").blood_level, 3);
        for level in 1..=5 {
            let options = Sandbox::parse(&format!("BloodLevel = {level},"));
            assert_eq!(options.blood_level, level);
            assert_eq!(options.overridden_by("BloodLevel = 6,").blood_level, level);
        }
    }

    #[test]
    fn bone_fracture_sandbox_option() {
        assert!(Sandbox::parse("").bone_fracture);
        assert!(!Sandbox::parse("BoneFracture = false,").bone_fracture);
        assert!(Sandbox::parse("BoneFracture = true,").bone_fracture);
        assert!(Sandbox::parse("BoneFracture = invalid,").bone_fracture);
    }

    #[test]
    fn discomfort_factor_follows_the_preset_and_finite_overrides() {
        assert_eq!(Sandbox::parse("").discomfort_factor, 1.0);
        let preset = Sandbox::parse(include_str!("../../../assets/lua/shared/Sandbox/Apocalypse.lua"));
        assert_eq!(preset.discomfort_factor, 0.8);
        assert_eq!(preset.muscle_strain_factor, 0.7);
        for (value, expected) in [("-1", 0.0), ("1.5", 1.5), ("12", 10.0), ("NaN", 0.8)] {
            let options = preset.clone().overridden_by(&format!("DiscomfortFactor = {value},"));
            assert_eq!(options.discomfort_factor, expected);
            assert_eq!(options.muscle_strain_factor, 0.7);
        }
    }

    #[test]
    fn easy_climbing_sandbox_option() {
        assert!(!Sandbox::parse("").easy_climbing);
        assert!(Sandbox::parse("EasyClimbing = true,").easy_climbing);
        assert!(!Sandbox::parse("EasyClimbing = false,").easy_climbing);
        assert!(!Sandbox::parse("EasyClimbing = invalid,").easy_climbing);
    }

    #[test]
    fn compact_sandbox_keeps_grid_and_generator_settings_after_nested_tables() {
        let sandbox = Sandbox::parse(
            "SandboxVars = { VERSION = 6, ZombieLore = { ZombiesMaxDefense = 60 }, \
             ElecShutModifier = 0, GeneratorFuelConsumption = 1.0; \
             Note = 'x, ElecShutModifier = 4, --', Zombies = 0 } -- ElecShutModifier = 3",
        );
        assert_eq!(sandbox.zombie_max_defense, 60);
        assert_eq!(sandbox.pump.electricity_shut, 0);
        assert_eq!(sandbox.generator.fuel_consumption, 1.0);
        assert_eq!(sandbox.zombies, Sandbox::parse("VERSION = 6,\nZombies = 0,").zombies);
    }

    #[test]
    fn literature_cooldown_uses_whole_days_with_stock_bounds() {
        assert_eq!(Sandbox::parse("").literature_cooldown, 90);
        for days in [1, 45, 90, 365] {
            let config = Sandbox::parse(&format!("LiteratureCooldown = {days},"));
            assert_eq!(config.literature_cooldown, days);
            for bad in ["0", "366", "1.5", "-1"] {
                let edit = format!("LiteratureCooldown = {bad},");
                assert_eq!(config.clone().overridden_by(&edit).literature_cooldown, days);
            }
        }
    }

    #[test]
    fn sandbox_minutes_per_page_uses_stock_bounds() {
        let sandbox = Sandbox::parse("SandboxVars = { VERSION = 6, MinutesPerPage = 0.05, }");
        assert_eq!(sandbox.minutes_per_page, 0.05);
        for bad in ["-1", "60.1", "NaN"] {
            assert_eq!(sandbox.clone().overridden_by(&format!("MinutesPerPage = {bad}")).minutes_per_page, 0.05);
        }
        assert_eq!(Sandbox::parse("MinutesPerPage = 0").minutes_per_page, 0.0);
        assert_eq!(Sandbox::parse("MinutesPerPage = 60").minutes_per_page, 60.0);
    }

    #[test]
    fn the_sandbox_reads_zombies_and_the_lore_keys_and_ignores_the_rest() {
        let sandbox = Sandbox::parse(APOCALYPSE);
        let configured = sandbox.clone().overridden_by(
            "ZombieLore = {\nZombiesArmorFactor = 1.25,\nZombiesMaxDefense = 60,\n}",
        );
        assert_eq!(configured.zombie_armor_factor, 1.25);
        assert_eq!(configured.zombie_max_defense, 60);
        assert_eq!(
            sandbox,
            Sandbox {
                zombies: ZombiePopulation::stock(ZombieCount::Normal),
                speed: 4,
                toughness: 4,
                sprinter_percentage: 7,
                player_spawn_removal: 1,
                strength: 2,
                zombies_drag_down: true,
                rear_vulnerability: 3,
                active_only: 1,
                chance_of_attached_weapon: 6,
                clothing_degradation: 3,
                day_length: 4,
                time_since_apocalypse: 1,
                ..Sandbox::default()
            }
        );
        // A `Speed` outside ZombieLore is not the lore's, and a missing key keeps its default.
        let other =
            Sandbox::parse("Speed = 1,\nZombies = 2,\nZombieLore = {\n  Toughness = 1,\n},");
        assert_eq!(
            (other.zombies, other.speed),
            (ZombiePopulation::Legacy(2), Sandbox::default().speed)
        );
        assert_eq!(other.toughness, 1);
        assert_eq!(Sandbox::parse(""), Sandbox::default());
    }

    const ZONES: &str = r#"
ZombiesZoneDefinition = ZombiesZoneDefinition or {};
-- a comment
ZombiesZoneDefinition.Wedding = {
	chanceToSpawn = 50,
	toSpawn = 1,
	Groom = {
		name="Groom",
		toSpawn=1,
		gender="male",
		mandatory="true",
		room="church",
	},
	Classy = {
		name="Classy",
		chance=75,
		room="church",
	},
	Waiter = {
		name="Waiter_Classy",
		chance=15,
		room="church",
	}
};

ZombiesZoneDefinition.Trailers = ZombiesZoneDefinition.TrailerPark;
ZombiesZoneDefinition.TrailerPark = {
	Redneck = {
		name="Redneck",
		chance=35,
	},
	Cook = {
		name="Cook_Generic",
		chance=60,
		room="spiffoskitchen",
	},
};
"#;

    #[test]
    fn the_zone_file_is_indexed_by_the_rooms_its_entries_name() {
        let outfits = Outfits::parse(ZONES);
        // Two tables and one alias.
        assert_eq!(outfits.zone_count(), 3);
        assert_eq!(outfits.alias_count(), 1);
        assert_eq!(outfits.entry_count(), 5);
        // Only entries with a `room` can be matched to a square.
        assert_eq!(outfits.room_count(), 2);
        let church: Vec<&str> = outfits
            .entries_for("church")
            .iter()
            .map(|e| e.name.as_str())
            .collect();
        assert_eq!(church, ["Groom", "Classy", "Waiter_Classy"]);
        assert!(outfits.entries_for("church")[0].mandatory);
        assert_eq!(outfits.entries_for("church")[1].chance, Some(75.0));
        assert!(outfits.entries_for("kitchen").is_empty());
    }

    #[test]
    fn a_room_with_no_entry_gets_the_generic_outfit_and_one_with_entries_draws_by_chance() {
        let outfits = Outfits::parse(ZONES);
        let mut rng = Rng::new(1);
        // No room, or a room nobody defines: generic.
        assert!(outfits.pick(None, &mut rng).is_none());
        assert!(outfits.pick(Some("kitchen"), &mut rng).is_none());
        // `church`: 75 % Classy, 15 % Waiter, 10 % generic; the mandatory one is not drawn.
        let mut counts: HashMap<Option<String>, u32> = HashMap::new();
        for _ in 0..10_000 {
            let name = outfits
                .pick(Some("church"), &mut rng)
                .map(|e| e.name.clone());
            *counts.entry(name).or_default() += 1;
        }
        let share = |name: Option<&str>| {
            f64::from(counts.get(&name.map(str::to_owned)).copied().unwrap_or(0)) / 10_000.0
        };
        assert!(
            (share(Some("Classy")) - 0.75).abs() < 0.03,
            "{}",
            share(Some("Classy"))
        );
        assert!((share(Some("Waiter_Classy")) - 0.15).abs() < 0.03);
        assert!((share(None) - 0.10).abs() < 0.03);
        assert_eq!(share(Some("Groom")), 0.0, "mandatory entries are not drawn");
    }

    #[test]
    fn the_walk_type_follows_the_speed_option_and_the_sprinter_share() {
        let mut rng = Rng::new(9);
        let of = |speed: u8, percent: u8, rng: &mut Rng| {
            (0..400)
                .map(|_| {
                    walk_type(
                        &Sandbox {
                            toughness: 4,
                            zombies: ZombiePopulation::Legacy(1),
                            speed,
                            sprinter_percentage: percent,
                            player_spawn_removal: 1,
                            strength: 2,
                            zombies_drag_down: true,
                            rear_vulnerability: 3,
                            active_only: 1,
                            chance_of_attached_weapon: 6,
                            clothing_degradation: 3,
                            day_length: 4,
                            time_since_apocalypse: 1,
                            ..Sandbox::default()
                        },
                        rng,
                    )
                })
                .collect::<Vec<u8>>()
        };
        assert!(
            of(1, 0, &mut rng).iter().all(|w| (5..=9).contains(w)),
            "sprinters"
        );
        assert!(
            of(2, 0, &mut rng).iter().all(|w| (0..=4).contains(w)),
            "fast shamblers"
        );
        assert!(
            of(3, 0, &mut rng).iter().all(|w| (10..=12).contains(w)),
            "shamblers"
        );
        // Random with no sprinters: shamblers of either kind, never a sprinter.
        let none = of(4, 0, &mut rng);
        assert!(none.iter().all(|w| !(5..=9).contains(w)));
        assert!(none.iter().any(|w| *w <= 4) && none.iter().any(|w| *w >= 10));
        // Random with 50 %: about half sprint.
        let half = of(4, 50, &mut rng);
        let sprinters = half.iter().filter(|w| (5..=9).contains(*w)).count() as f64 / 400.0;
        assert!((sprinters - 0.5).abs() < 0.12, "{sprinters}");
    }

    #[test]
    fn a_chunk_holds_its_intensity_times_zombies_and_each_stands_on_one_of_its_squares() {
        let population = Population {
            sandbox: Sandbox {
                toughness: 4,
                zombies: ZombiePopulation::Legacy(4),
                speed: 3,
                sprinter_percentage: 0,
                player_spawn_removal: 1,
                strength: 2,
                zombies_drag_down: true,
                rear_vulnerability: 3,
                active_only: 1,
                chance_of_attached_weapon: 6,
                clothing_degradation: 3,
                day_length: 4,
                time_since_apocalypse: 1,
                ..Sandbox::default()
            },
            outfits: Outfits::parse(ZONES),
            table: Default::default(),
            stations: Default::default(),
            spawn_origins: Default::default(),
        };
        assert_eq!(population.count(1, (0, 0), 0), 0);
        assert_eq!(
            population.count(1, (0, 0), 2),
            8,
            "intensity 2 times Zombies 4"
        );
        let squares = vec![
            square(1, 2, 0, None),
            square(5, 6, 0, Some("church")),
            square(3, 3, 1, None), // upstairs: never a spawn square
        ];
        let chunk = make_chunk(3, squares);
        let zombies = population.spawn_chunk(42, (10, 20), &chunk, &mut ids(), &|_, _| false);
        assert_eq!(zombies.len(), 12);
        for zombie in &zombies {
            let (x, y) = (zombie.x - 80.0, zombie.y - 160.0);
            assert!(
                (x, y) == (1.5, 2.5) || (x, y) == (5.5, 6.5),
                "({x}, {y}) is on a ground square of the chunk, at its centre"
            );
            assert!((500..3800).contains(&zombie.health));
            assert!(
                (10..=12).contains(&zombie.walk_type),
                "Speed 3 is shamblers"
            );
            assert_eq!(zombie.update(), 0, "a plain update: no optional block");
        }
        // Ids are unique and come from the allocator.
        let mut seen: Vec<i16> = zombies.iter().map(|z| z.id).collect();
        seen.sort_unstable();
        seen.dedup();
        assert_eq!(seen.len(), 12);
        // Zero intensity or no ground square: nobody.
        assert!(population
            .spawn_chunk(
                42,
                (10, 20),
                &make_chunk(0, vec![square(0, 0, 0, None)]),
                &mut ids(),
                &|_, _| false
            )
            .is_empty());
        assert!(population
            .spawn_chunk(
                42,
                (10, 20),
                &make_chunk(5, vec![square(0, 0, 1, None)]),
                &mut ids(),
                &|_, _| false
            )
            .is_empty());
    }

    #[test]
    fn a_zombie_in_a_room_with_entries_can_wear_its_outfit_and_the_rest_are_generic() {
        let population = Population {
            sandbox: Sandbox {
                toughness: 4,
                zombies: ZombiePopulation::Legacy(4),
                speed: 3,
                sprinter_percentage: 0,
                player_spawn_removal: 1,
                strength: 2,
                zombies_drag_down: true,
                rear_vulnerability: 3,
                active_only: 1,
                chance_of_attached_weapon: 6,
                clothing_degradation: 3,
                day_length: 4,
                time_since_apocalypse: 1,
                ..Sandbox::default()
            },
            outfits: Outfits::parse(ZONES),
            table: crate::outfit_table::OutfitTable::parse(
                "<m_MaleOutfits><m_Name>Classy</m_Name></m_MaleOutfits>
                 <m_MaleOutfits><m_Name>Waiter_Classy</m_Name></m_MaleOutfits>
                 <m_FemaleOutfits><m_Name>Classy</m_Name></m_FemaleOutfits>
                 <m_FemaleOutfits><m_Name>Waiter_Classy</m_Name></m_FemaleOutfits>",
            ),
            stations: Default::default(),
            spawn_origins: Default::default(),
        };
        let indoors = make_chunk(30, vec![square(0, 0, 0, Some("church"))]);
        let zombies = population.spawn_chunk(1, (0, 0), &indoors, &mut ids(), &|_, _| false);
        assert_eq!(zombies.len(), 120);
        let named = |name: &str, z: &ZombiePacket| {
            let (_, index, variant) = crate::outfit_table::unpack(z.outfit_id);
            z.outfit_id != 0
                && population.table.index(name) == Some(index as usize)
                && (1..=500).contains(&variant)
        };
        let worn = zombies.iter().filter(|z| named("Classy", z)).count();
        let waiters = zombies.iter().filter(|z| named("Waiter_Classy", z)).count();
        let generic = zombies.iter().filter(|z| z.outfit_id == 0).count();
        assert_eq!(worn + waiters + generic, 120, "nothing else is worn");
        assert!(worn > 60 && worn < 115, "about 75 %: {worn}");
        // The same chunk outdoors: nobody has an outfit.
        let outdoors = make_chunk(30, vec![square(0, 0, 0, None)]);
        let plain = population.spawn_chunk(1, (0, 0), &outdoors, &mut ids(), &|_, _| false);
        assert!(plain.iter().all(|z| z.outfit_id == 0));
    }

    #[test]
    fn the_same_seed_and_chunk_give_the_same_zombies_and_another_chunk_gives_others() {
        let population = Population::default();
        let chunk = make_chunk(2, (0..8).map(|x| square(x, 0, 0, None)).collect());
        let a = population.spawn_chunk(7, (5, 5), &chunk, &mut ids(), &|_, _| false);
        let b = population.spawn_chunk(7, (5, 5), &chunk, &mut ids(), &|_, _| false);
        let c = population.spawn_chunk(7, (6, 5), &chunk, &mut ids(), &|_, _| false);
        let d = population.spawn_chunk(8, (5, 5), &chunk, &mut ids(), &|_, _| false);
        assert_eq!(a, b);
        let spots = |zs: &[ZombiePacket]| zs.iter().map(|z| z.x as i32).collect::<Vec<_>>();
        assert_ne!(spots(&a), spots(&c), "another chunk, another squares");
        assert_ne!(a, d, "another seed");
    }

    #[test]
    fn a_full_id_pool_stops_the_spawn_at_once() {
        let population = Population::default();
        let chunk = make_chunk(10, vec![square(0, 0, 0, None)]);
        let mut left = 5;
        let mut limited = || {
            (left > 0).then(|| {
                left -= 1;
                left as i16
            })
        };
        assert_eq!(
            population
                .spawn_chunk(1, (0, 0), &chunk, &mut limited, &|_, _| false)
                .len(),
            5
        );
    }

    #[test]
    fn rear_vulnerability_is_top_level_and_active_only_is_in_the_lore() {
        let parsed = Sandbox::parse(
            "RearVulnerability = 1,
ZombieLore = {
  ActiveOnly = 2,
  Speed = 1,
},",
        );
        assert_eq!((parsed.rear_vulnerability, parsed.active_only), (1, 2));
        let default = Sandbox::parse("");
        assert_eq!((default.rear_vulnerability, default.active_only), (3, 1));
    }

    #[test]
    fn a_servers_own_sandbox_file_sits_on_top_of_the_preset_and_can_empty_the_world() {
        let preset = Sandbox::parse(
            "Zombies = 4,
RearVulnerability = 1,",
        );
        let own = preset.clone().overridden_by("Zombies = 0,");
        assert_eq!(own.zombies, ZombiePopulation::Legacy(0));
        assert_eq!(
            own.rear_vulnerability, 1,
            "a key it does not mention keeps the preset's"
        );
        let population = Population {
            sandbox: own,
            ..Population::default()
        };
        assert_eq!(population.count(1, (0, 0), 40), 0, "intensity times zero");
    }

    #[test]
    fn stock_population_grows_linearly_to_peak_and_can_decline_with_a_lower_peak() {
        let mut population = Population::default();
        population.sandbox = Sandbox::parse(
            "Version = 6,\nZombies = 4,\nZombieVoronoiNoise = false,\nZombieConfig = {\nPopulationMultiplier = 1.0,\nPopulationStartMultiplier = 0.5,\nPopulationPeakMultiplier = 1.5,\nPopulationPeakDay = 3,\n},",
        );
        let chunk = make_chunk(10, vec![square(1, 2, 0, None)]);
        let at = (1, 2);
        assert_eq!(population.count(18, at, chunk.intensity), 5);
        assert_eq!(population.spawn_chunk(18, at, &chunk, &mut ids(), &|_, _| false).len(), 5);
        let target = |sandbox: &Sandbox, age| Population::target_count(sandbox, 18, at, chunk.intensity, age);
        assert_eq!(target(&population.sandbox, 36.0), 10);
        assert_eq!(target(&population.sandbox, 72.0), 15);
        assert_eq!(target(&population.sandbox, 99.0), 15);

        population.sandbox.population_timing.start_multiplier = 0.0;
        assert!(population.spawn_chunk(18, at, &chunk, &mut ids(), &|_, _| false).is_empty());
        population.sandbox.population_timing.start_multiplier = 2.0;
        population.sandbox.population_timing.peak_multiplier = 0.0;
        assert_eq!(target(&population.sandbox, 36.0), 10);
        assert_eq!(target(&population.sandbox, 72.0), 0);
    }

    #[test]
    fn stock_noise_masks_chunk_intensity_and_respects_the_sandbox_switch() {
        // Signed Java hash of the recorded stock world's seed string.
        let seed = -1012098682_i64 as u64;
        let sandbox = Sandbox::parse("Version = 6,\nZombies = 3,");
        assert_eq!(
            Population::target_count(&sandbox, seed, (1328, 1290), 10, 0.0),
            12
        );
        assert_eq!(
            Population::target_count(&sandbox, seed, (1327, 1290), 10, 0.0),
            0
        );

        let disabled = sandbox.with_options(&std::collections::BTreeMap::from([(
            "ZombieVoronoiNoise".to_owned(),
            "false".to_owned(),
        )]));
        assert_eq!(
            Population::target_count(&disabled, seed, (1327, 1290), 10, 0.0),
            12
        );
    }

    #[test]
    fn stock_uniform_distribution_scales_the_same_density_in_city_and_rural_chunks() {
        let sandbox = Sandbox::parse("Version = 6,\nZombies = 4,\nDistribution = 2,");
        let unmasked = sandbox.clone().overridden_by("ZombieVoronoiNoise = false,");
        let mut count = 0;
        for x in 1312..1344 {
            for y in 1280..1312 {
                let rural = Population::target_count(&sandbox, 42, (x, y), 0, 0.0);
                let urban = Population::target_count(&unmasked, 42, (x, y), 100, 0.0);
                assert_eq!(rural, urban);
                count += rural;
            }
        }
        assert!((105..=160).contains(&count), "uniform cell count {count}");

        let switched = sandbox.with_options(&std::collections::BTreeMap::from([(
            "Distribution".to_owned(),
            "1".to_owned(),
        )]));
        assert!(!switched.population_timing.uniform_distribution);
        assert_eq!(Population::target_count(&switched, 42, (1312, 1280), 0, 0.0), 0);
    }

    #[test]
    fn stock_zombie_counts_use_the_build_42_order_and_none_overrides_the_multiplier() {
        for (option, multiplier) in [2.5, 1.6, 1.2, 0.65, 0.15, 0.0].into_iter().enumerate() {
            let option = option as u8 + 1;
            let lua = format!("Zombies = {option},\nVersion = 6,");
            let stock = Sandbox::parse(&lua);
            assert_eq!(stock.zombies.stock_options(), (option, multiplier));
            assert_eq!(stock.zombies.multiplier(), multiplier);
            assert_eq!(
                Sandbox::default()
                    .with_options(&std::collections::BTreeMap::from([(
                        "Zombies".to_owned(),
                        option.to_string()
                    )]))
                    .zombies,
                stock.zombies,
            );
        }
        let lua = "Version = 6,\nZombies = 6,\nZombieConfig = {\n PopulationMultiplier = 2.0,\n},";
        let disabled = Sandbox::parse(lua);
        assert_eq!(disabled.zombies.stock_options(), (6, 2.0));
        assert_eq!(disabled.zombies.multiplier(), 0.0);
        let custom = Sandbox::parse(&lua.replace("Zombies = 6", "Zombies = 5"));
        assert_eq!(custom.zombies.multiplier(), 2.0);
    }

    #[test]
    fn stock_server_overrides_preserve_the_independent_population_multiplier() {
        let preset = Sandbox::parse(include_str!("../../../assets/lua/shared/Sandbox/Apocalypse.lua"));
        let low = preset.overridden_by("VERSION = 6,\nZombies = 5,");
        assert_eq!(low.zombies.stock_options(), (5, 0.65));
        let disabled = low.overridden_by("VERSION = 6,\nZombies = 6,");
        assert_eq!(disabled.zombies.stock_options(), (6, 0.65));
        assert_eq!(disabled.zombies.multiplier(), 0.0);
        let custom = disabled.with_options(&std::collections::BTreeMap::from([(
            "ZombieConfig.PopulationMultiplier".into(), "2.0".into(),
        )]));
        assert_eq!(custom.zombies.stock_options(), (6, 2.0));
        assert_eq!(custom.zombies.multiplier(), 0.0);
        let restored = custom.with_options(&std::collections::BTreeMap::from([(
            "Zombies".into(), "5".into(),
        )]));
        assert_eq!(restored.zombies.multiplier(), 2.0);
    }

    #[test]
    fn legacy_overrides_keep_literal_counts_and_low_stock_density_can_spawn() {
        let stock = Sandbox::parse("Version = 6,\nZombies = 5,");
        for count in [0, 2, 6, 9] {
            let legacy = stock.clone().overridden_by(&format!("Zombies = {count},"));
            assert_eq!(legacy.zombies, ZombiePopulation::Legacy(count));
        }
        assert_eq!(
            stock
                .clone()
                .overridden_by("Version = 6,\nZombies = 0,")
                .zombies
                .stock_options(),
            (6, 0.0)
        );
        let population = Population {
            sandbox: stock,
            ..Population::default()
        };
        let seeds: Vec<_> = (0..256).map(|x| population.count(1, (x, 0), 1)).collect();
        assert!(seeds.contains(&1), "sub-one expected counts can spawn");
        assert!(
            seeds.contains(&0),
            "the Low preset leaves most light chunks empty"
        );
        assert_eq!(
            seeds,
            (0..256)
                .map(|x| population.count(1, (x, 0), 1))
                .collect::<Vec<_>>()
        );
    }
}
