//! Scans `media/scripts/**/*.txt` for the item and entity scripts that make up
//! the world dictionary.
//!
//! A script file is `module <Name> { ... }` holding top-level blocks such as
//! `item <Name> { ... }` and `entity <Name> { ... }`. Only blocks directly
//! inside a module count: `item 1 tags[...]` lines inside a recipe or entity
//! are inputs, not definitions, and sit one brace level deeper.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

/// A script identified by its module and name.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct ScriptName {
    pub module: String,
    pub name: String,
}

/// The few properties of an `item` block the inventory needs: what class of item
/// it is, how much it weighs, and for a bag how much it holds.
#[derive(Debug, Clone, PartialEq)]
pub struct ItemScript {
    /// `ItemType` (`base:food` is `food`; the older `Type = Food` is read too),
    /// lower case: `normal`, `food`, `weapon`, `container`, `clothing`,
    /// `literature`, `drainable`, ... The class decides which fields the item
    /// appends to its saved bytes. An item with neither key is `normal`.
    pub kind: String,
    pub loot: crate::loot::rates::Traits,
    /// InventoryItem chooses one shared index for model and icon lists.
    pub indexed_model_count: usize,
    pub weapon_model_count: usize,
    pub tooltip: Option<String>,
    pub remote_controller: bool,
    pub remote_range: Option<i32>,
    pub weight: f32,
    pub weight_empty: Option<f32>,
    pub fire_fuel_ratio: f32,
    pub ammo_type: Option<String>,
    pub max_ammo: Option<i32>,
    /// `ConditionMax`, the upper end of the wear roll for a zombie's attached item.
    pub condition_max: u8,
    pub engine_loudness: f32,
    pub chance_to_spawn_damaged: u32,
    pub condition_lower_chance: u32,
    pub condition_lower_standard: u32,
    pub remove_on_broken: bool,
    /// `Capacity`, for a `Container`.
    pub capacity: i32,
    pub max_item_capacity: f32,
    pub condition_affects_capacity: bool,
    pub tags: Vec<String>,
    pub dig_type: Option<String>,
    pub sharpness: Option<f32>,
    pub head_condition: Option<i32>,
    pub head_condition_max: Option<i32>,
    pub head_condition_wear_multiplier: f32,
    pub weapon_skill_categories: Vec<String>,
    /// `WeightReduction`, for a `Container`: percent.
    pub weight_reduction: i32,
    pub obsolete: bool,
    /// `NumberOfPages`, for literature; `-1` when the script gives none.
    pub skill_trained: Option<String>,
    pub level_trained: u8,
    pub levels_trained: u8,
    pub number_of_pages: i32,
    pub learned_recipes: Vec<String>,
    pub researchable_recipes: Vec<String>,
    /// `CanBeWrite`, for literature.
    pub can_be_write: bool,
    /// The item's block has something the server cannot reproduce in a new item's
    /// saved bytes: `RecordedMediaCat` (an assigned media index). Such an item is
    /// skipped and counted. Entity components no longer block: a new item carries
    /// the components its script defines by default, so the server sends none
    /// (`M4-PERSISTENCE.md` 6c, the entity block).
    pub complex: bool,
    /// The `component X` blocks of the item's script, by name.
    pub components: Vec<String>,
    /// The food fields of `M4-PERSISTENCE.md` section 6c, as the script gives them
    /// (before the `/ 100`).
    pub food: FoodScript,
    pub animal_feed_type: Option<String>,
    /// `UseDelta`, for a drainable, a weapon part and a radio. `None` when the
    /// script gives none: the class default is `1/32`.
    pub use_delta: Option<f32>,
    /// Stock DrainableComboItem permits merging unless cantBeConsolided is set.
    pub cannot_consolidate: bool,
    pub activated_item: bool,
    pub color_rgb: [u8; 3],
    pub can_bandage: bool,
    pub bandage_power: f32,
    pub alcohol_power: f32,
    pub eat_type: String,
    pub eat_time: Option<i64>,
    pub alcoholic: bool,
    pub reusable_bandage: bool,
    pub replace_on_use: Option<String>,
    pub replace_on_deplete: Option<String>,
    pub icon_fluid_mask: bool,
    pub replace_on_extinguish: Option<String>,
    pub use_while_unequipped: bool,
    pub sound_radius: i32,
    pub disappear_on_use: bool,
    pub keep_on_deplete: bool,
    pub item_after_cleaning: Option<String>,
    pub item_when_dry: Option<String>,
    pub wet: bool,
    pub wet_cooldown: Option<f32>,
    pub fluid: Option<FluidScript>,
    /// `Padlock` / `DigitalPadlock`, for a key (`M4-PERSISTENCE.md` 6e).
    pub padlock: bool,
    pub digital_padlock: bool,
    /// `Map`, for a map: its id. `None` means the constructor picks one at random.
    pub map: Option<String>,
    /// `WorldObjectSprite`: the sprite a moveable or radio is looked up by.
    pub world_object_sprite: Option<String>,
    /// Set when a moveable's loaded script weight comes from its tile's pick-up weight.
    pub custom_weight: bool,
    /// The weapon fields of `M4-PERSISTENCE.md` 6d.
    pub weapon: WeaponScript,
    pub weapon_part: WeaponPartScript,
    /// The `DeviceData` keys of `M4-PERSISTENCE.md` 6e.
    pub device: DeviceScript,
    /// `ClothingItem`: the clothing definition the client builds the visual from.
    /// The server sends no visual, so it does not use this; it is kept so the tests
    /// can show the item's bytes do not depend on it.
    pub clothing_item: Option<String>,
    pub clothing_item_extra: Vec<String>,
    /// `BloodLocation`: the garment's `BloodClothingType` list (`;`-separated), which says
    /// which body parts it covers (`M5-ZOMBIES.md` 6c2).
    pub blood_location: Vec<String>,
    pub can_have_holes: bool,
    pub cosmetic: bool,
    /// `FabricType` (`Cotton`, `Denim`, `Leather`), which says what ripping the garment yields.
    pub fabric_type: Option<String>,
    pub makeup_type: Option<String>,
    pub clothing_extra_submenu: bool,
    /// `BodyLocation`: where the garment is worn (`Shirt`, `Hat`, ...).
    pub body_location: Option<String>,
    pub can_be_equipped: Option<String>,
    pub accept_item_function: Option<String>,
    pub chance_to_fall: i32,
    /// `ScratchDefense` and `BiteDefense` (0 when the script has none), and
    /// `NeckProtectionModifier` when it has one.
    pub scratch_defense: f32,
    pub bullet_defense: f32,
    pub bullet_hit_armour_sound: Option<String>,
    pub weapon_hit_armour_sound: Option<String>,
    pub insulation: f32,
    pub discomfort_modifier: f32,
    pub run_speed_modifier: f32,
    pub vision_modifier: f32,
    pub visual_aid: bool,
    pub wind_resistance: f32,
    pub water_resistance: f32,
    pub rain_protection_when_held: bool,
    pub stomp_power: Option<f32>,
    pub bite_defense: f32,
    pub corpse_sickness_defense: f32,
    pub neck_protection: Option<f32>,
    /// The script names an `OnCreate` function. Item generation implements a
    /// subset of those callbacks.
    pub on_create: bool,
    pub subject_book: bool,
    pub magazine_callback: Option<String>,
    pub magazine_subjects: Vec<String>,
    pub book_subjects: Vec<String>,
    pub fabric_roll_color: bool,
    /// `OnCreate = ItemCodeOnCreate.onCreateGasMask`.
    pub gas_mask_create: bool,
    pub pop_bottle_create: bool,
    pub soda_can_create: bool,
    /// `StaticModel` / `WorldStaticModel`: the models the item shows when held and on the ground.
    pub static_model: Option<String>,
    pub world_static_model: Option<String>,
    /// `WithoutDrainable`: the script an item with no tank or filter takes its models from.
    pub without_drainable: Option<String>,
    /// Which rule set `complex`: `recorded media`. A category, not script text.
    pub complex_reason: Option<String>,
}

/// The script keys that become a `Food.save` field (`M4-PERSISTENCE.md` 6c).
/// `hunger_change`, `thirst_change` and `endurance_change` are **hundredths in the
/// script**: the item holds them divided by 100.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct FoodScript {
    pub cant_eat: bool,
    pub is_dung: bool,
    pub hunger_change: f32,
    pub thirst_change: f32,
    pub endurance_change: f32,
    pub calories: f32,
    pub carbohydrates: f32,
    pub lipids: f32,
    pub proteins: f32,
    pub pain_reduction: f32,
    pub flu_reduction: i32,
    pub food_sickness_change: i32,
    pub consumes_nicotine: bool,
    pub inverse_cough_probability: u32,
    pub inverse_cough_probability_smoker: u32,
    pub ignition_sources: Vec<String>,
    pub reduce_infection_power: f32,
    pub poison: bool,
    pub poison_power: i8,
    pub poison_level_for_recipe: i32,
    pub use_for_poison: i16,
    pub herbalist_type: Option<String>,
    pub days_fresh: Option<i32>,
    pub days_totally_rotten: Option<i32>,
    pub replace_on_rotten: Option<String>,
    pub cant_be_frozen: bool,
    /// `Spice`: stock `isSpice()`, which callbacks that sum consumed nutrition skip.
    pub spice: bool,
    /// `IsCookable` / `DangerousUncooked`: saved as flag bits whose values the
    /// spec does not give, so an item with either cannot be written.
    pub is_cookable: bool,
    pub dangerous_uncooked: bool,
    pub minutes_to_cook: Option<f32>,
    /// EvolvedRecipeName: the name stock food-naming callbacks prefer for a non-custom item.
    pub evolved_recipe_name: Option<String>,
    pub evolved_ingredients: Vec<EvolvedIngredient>,
    pub food_type: Option<String>,
    pub minutes_to_burn: Option<f32>,
    pub bad_in_microwave: bool,
    pub remove_unhappiness_when_cooked: bool,
    pub remove_negative_effect_on_cooked: bool,
    pub replace_on_cooked: Vec<String>,
    pub on_cooked: Option<String>,
    pub bad_cold: bool,
    pub good_hot: bool,
    /// `UnhappyChange` and `BoredomChange`: stored **as written**.
    pub unhappy_change: f32,
    pub boredom_change: f32,
    /// `StressChange` and `FatigueChange`: stored **divided by 100**.
    pub stress_change: f32,
    pub fatigue_change: f32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EvolvedIngredient {
    pub recipe: String,
    pub uses: i32,
    pub cooked: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub struct FluidScript {
    pub capacity: f32,
    pub transfer_rate: f32,
    pub rain_factor: f32,
    pub name: String,
    /// Deterministic initial contents, also used to read older implicit records.
    pub initial: Option<(String, f32)>,
    /// Stock initial amount bounds in litres for freshly constructed items.
    pub initial_bounds: Option<(f32, f32)>,
    /// `Opened`: stock sets `canEmpty` to `value == "true"`; an absent property is open.
    pub opened: bool,
    /// Optional authored RGB (`Type:amount:r:g:b`) of the first fluid, channels 0..1.
    pub color: Option<[f32; 3]>,
    /// Full-volume color alternatives for a random single-type mixture.
    pub random_colors: Vec<[f32; 3]>,
    pub random_fluids: Vec<FluidChoice>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct FluidChoice {
    pub kind: String,
    pub fraction: f32,
    pub color: Option<[f32; 3]>,
}

impl FluidScript {
    pub(crate) fn rolls_contents(&self) -> bool {
        !self.random_colors.is_empty()
            || !self.random_fluids.is_empty()
            || self.initial_bounds.is_some_and(|(min, max)| min != max)
    }
}

impl Default for FluidScript {
    fn default() -> Self {
        Self {
            capacity: 1.0,
            transfer_rate: 1.0,
            rain_factor: 0.0,
            name: String::new(),
            initial: None,
            initial_bounds: None,
            opened: true,
            color: None,
            random_colors: Vec::new(),
            random_fluids: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct FluidProperties {
    pub color_reference: Option<String>,
    pub beverage: bool,
    pub hazardous: bool,
    pub categories: Vec<String>,
    pub blend_whitelist: Option<FluidBlendFilter>,
    pub blend_blacklist: Option<FluidBlendFilter>,
    pub food: FoodScript,
    pub alcohol: f32,
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct FluidBlendFilter {
    pub fluids: Vec<String>,
    pub categories: Vec<String>,
}

impl FluidBlendFilter {
    pub fn matches(&self, name: &str, fluid: &FluidProperties) -> bool {
        (self.fluids.is_empty()
            || self
                .fluids
                .iter()
                .any(|value| value.eq_ignore_ascii_case(name)))
            && (self.categories.is_empty()
                || self.categories.iter().any(|category| {
                    fluid
                        .categories
                        .iter()
                        .any(|value| value.eq_ignore_ascii_case(category))
                }))
    }
}

impl FluidProperties {
    pub fn allows_blend(&self, name: &str, other: &FluidProperties) -> bool {
        self.blend_whitelist
            .as_ref()
            .is_none_or(|filter| filter.matches(name, other))
            && self
                .blend_blacklist
                .as_ref()
                .is_none_or(|filter| !filter.matches(name, other))
    }
}

impl FluidProperties {
    fn apply(&mut self, line: &str) {
        let Some((name, value)) = line.split_once('=') else {
            return;
        };
        let Ok(value) = value.trim().trim_end_matches(',').trim().parse::<f32>() else {
            return;
        };
        if !value.is_finite() {
            return;
        }
        match name.trim().to_ascii_lowercase().as_str() {
            "hungerchange" => self.food.hunger_change = value,
            "thirstchange" => self.food.thirst_change = value,
            "endurancechange" => self.food.endurance_change = value,
            "stresschange" => self.food.stress_change = value,
            "fatiguechange" => self.food.fatigue_change = value,
            "unhappychange" => self.food.unhappy_change = value,
            "calories" => self.food.calories = value,
            "proteins" => self.food.proteins = value,
            "lipids" => self.food.lipids = value,
            "carbohydrates" => self.food.carbohydrates = value,
            "painreduction" => self.food.pain_reduction = value,
            "flureduction" => self.food.flu_reduction = value as i32,
            "foodsicknesschange" => self.food.food_sickness_change = value as i32,
            "alcohol" => self.alcohol = value,
            _ => {}
        }
    }
}

/// The script keys a weapon takes: the camel-case field name with a capital first
/// letter, **unscaled** (`M4-PERSISTENCE.md` 6d). `None` is a key the script omits;
/// the field then keeps the class's own default.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct WeaponScript {
    /// The stock client treats a weapon with at least one melee category as melee.
    pub melee: bool,
    pub blunt: bool,
    pub ranged: bool,
    pub range_falloff: bool,
    pub two_handed: bool,
    pub use_endurance: Option<bool>,
    pub endurance_mod: Option<f32>,
    pub strain_modifier: Option<f32>,
    pub swing_animation: Option<String>,
    pub jaw_stab: bool,
    pub min_range: Option<f32>,
    pub aimed_firearm: bool,
    pub ammo_box: Option<String>,
    pub magazine_type: Option<String>,
    pub have_chamber: Option<bool>,
    pub can_chamber_round: bool,
    pub ammo_per_shot: Option<i32>,
    pub manual_spent_rounds: bool,
    pub rack_after_shoot: bool,
    pub insert_all_rounds: bool,
    pub jam_chance: f32,
    pub reload_type: Option<String>,
    pub knock_back_on_no_death: bool,
    pub max_range: Option<f32>,
    pub max_hit_count: Option<i32>,
    pub projectile_count: Option<i32>,
    /// Physics object spawned by stock when this weapon is thrown.
    pub physics_object: Option<String>,
    pub throwable: ThrowableScript,
    pub min_range_ranged: Option<f32>,
    pub clip_size: Option<i32>,
    pub min_damage: Option<f32>,
    pub max_damage: Option<f32>,
    pub door_damage: Option<i32>,
    pub tree_damage: Option<i32>,
    pub door_hit_sound: Option<String>,
    pub critical_damage_multiplier: Option<f32>,
    pub recoil_delay: Option<i32>,
    pub aiming_time: Option<i32>,
    pub reload_time: Option<i32>,
    pub hit_chance: Option<i32>,
    pub aiming_perk_hit_chance_modifier: f32,
    pub min_angle: Option<f32>,
    pub max_angle: Option<f32>,
    pub fire_mode: Option<String>,
    pub cyclic_rate_multiplier: Option<f32>,
    pub explosion_timer: Option<i32>,
    pub blood_level: Option<f32>,
    pub weapon_sprite: Option<String>,
    pub min_sight_range: Option<f32>,
    pub max_sight_range: Option<f32>,
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct ThrowableScript {
    pub placeable: bool,
    pub trigger_timer: Option<i32>,
    pub explosion_timer: Option<i32>,
    pub sensor_range: Option<i32>,
    pub explosion_power: Option<i32>,
    pub explosion_range: Option<i32>,
    pub explosion_duration: Option<i32>,
    pub fire_range: Option<i32>,
    pub fire_starting_energy: Option<i32>,
    pub fire_starting_chance: Option<i32>,
    pub smoke_range: Option<i32>,
    pub noise_range: Option<i32>,
    pub noise_duration: Option<i32>,
    pub extra_damage: Option<f32>,
    pub explosion_sound: Option<String>,
    pub countdown_sound: Option<String>,
    pub placed_sprite: Option<String>,
    pub reusable: bool,
    pub remote: bool,
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct WeaponPartScript {
    pub slot: Option<String>,
    pub mount_on: Vec<String>,
    pub can_attach: Option<String>,
    pub can_detach: Option<String>,
    pub on_attach: Option<String>,
    pub on_detach: Option<String>,
    pub weight_modifier: f32,
    pub max_range: f32,
    pub reload_time: i32,
    pub recoil_delay: f32,
    pub aiming_time: i32,
    pub hit_chance: i32,
    pub low_light_bonus: f32,
    pub damage: f32,
}

/// The script keys that become a `DeviceData` row (`M4-PERSISTENCE.md` 6e).
#[derive(Debug, Clone, PartialEq, Default)]
pub struct DeviceScript {
    pub display_name: Option<String>,
    pub two_way: bool,
    pub transmit_range: Option<i32>,
    pub mic_range: Option<i32>,
    pub base_volume_range: Option<f32>,
    pub is_portable: bool,
    pub is_television: bool,
    pub is_high_tier: bool,
    pub min_channel: Option<i32>,
    pub max_channel: Option<i32>,
    pub uses_battery: bool,
    pub accept_media_type: Option<i32>,
    pub no_transmit: bool,
}

impl Default for ItemScript {
    fn default() -> Self {
        Self {
            kind: "normal".to_owned(),
            loot: Default::default(),
            indexed_model_count: 0,
            weapon_model_count: 0,
            tooltip: None,
            remote_controller: false,
            remote_range: None,
            weight: 1.0,
            weight_empty: None,
            fire_fuel_ratio: 0.0,
            ammo_type: None,
            max_ammo: None,
            condition_max: 10,
            engine_loudness: 0.,
            chance_to_spawn_damaged: 0,
            condition_lower_chance: 10,
            condition_lower_standard: 0,
            remove_on_broken: true,
            capacity: 0,
            max_item_capacity: 0.0,
            condition_affects_capacity: false,
            tags: Vec::new(),
            dig_type: None,
            weight_reduction: 0,
            obsolete: false,
            skill_trained: None,
            level_trained: 0,
            levels_trained: 0,
            number_of_pages: -1,
            can_be_write: false,
            complex: false,
            complex_reason: None,
            components: Vec::new(),
            use_delta: None,
            cannot_consolidate: false,
            activated_item: false,
            color_rgb: [255; 3],
            learned_recipes: Vec::new(),
            researchable_recipes: Vec::new(),
            can_bandage: false,
            bandage_power: 0.0,
            alcohol_power: 0.0,
            eat_type: String::new(),
            eat_time: None,
            alcoholic: false,
            reusable_bandage: false,
            replace_on_use: None,
            replace_on_deplete: None,
            icon_fluid_mask: false,
            replace_on_extinguish: None,
            use_while_unequipped: false,
            sound_radius: 0,
            disappear_on_use: true,
            keep_on_deplete: false,
            item_after_cleaning: None,
            item_when_dry: None,
            wet: false,
            wet_cooldown: None,
            fluid: None,
            padlock: false,
            digital_padlock: false,
            map: None,
            world_object_sprite: None,
            custom_weight: false,
            weapon: WeaponScript::default(),
            weapon_part: WeaponPartScript::default(),
            device: DeviceScript::default(),
            on_create: false,
            subject_book: false,
            magazine_callback: None,
            magazine_subjects: Vec::new(),
            book_subjects: Vec::new(),
            sharpness: None,
            head_condition: None,
            head_condition_max: None,
            head_condition_wear_multiplier: 1.0,
            weapon_skill_categories: Vec::new(),
            fabric_roll_color: false,
            gas_mask_create: false,
            pop_bottle_create: false,
            soda_can_create: false,
            static_model: None,
            world_static_model: None,
            without_drainable: None,
            food: FoodScript::default(),
            animal_feed_type: None,
            clothing_item: None,
            clothing_item_extra: Vec::new(),
            blood_location: Vec::new(),
            can_have_holes: true,
            cosmetic: false,
            fabric_type: None,
            makeup_type: None,
            clothing_extra_submenu: false,
            body_location: None,
            can_be_equipped: None,
            accept_item_function: None,
            chance_to_fall: 0,
            scratch_defense: 0.0,
            bullet_defense: 0.0,
            bullet_hit_armour_sound: None,
            weapon_hit_armour_sound: None,
            insulation: 0.0,
            discomfort_modifier: 0.0,
            run_speed_modifier: 1.0,
            vision_modifier: 1.0,
            visual_aid: false,
            wind_resistance: 0.0,
            water_resistance: 0.0,
            rain_protection_when_held: false,
            stomp_power: None,
            bite_defense: 0.0,
            corpse_sickness_defense: 0.0,
            neck_protection: None,
        }
    }
}

/// What the dictionary needs from the script files, in a deterministic order:
/// files sorted by path, definitions in file order, first definition wins.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ScriptCatalog {
    pub items: Vec<ScriptName>,
    /// What each item's script says about it, parallel to `items`.
    pub item_scripts: Vec<ItemScript>,
    pub entities: Vec<ScriptName>,
    pub fluids: HashMap<String, FluidProperties>,
    /// Entities with a `component SpriteConfig` block.
    pub sprite_configs: Vec<String>,
    /// Entities with a `component SpriteOverlayConfig` block.
    pub sprite_overlay_configs: Vec<String>,
}

/// Scan every `.txt` under `scripts_dir`.
pub fn scan(scripts_dir: &Path) -> io::Result<ScriptCatalog> {
    let mut files = Vec::new();
    collect(scripts_dir, &mut files)?;
    files.sort();
    let mut catalog = ScriptCatalog::default();
    let mut seen_items = HashSet::new();
    let mut seen_entities = HashSet::new();
    for file in files {
        let bytes = fs::read(&file)?;
        let text = String::from_utf8_lossy(&bytes);
        for found in parse(&text) {
            match found {
                Found::Item(name, script) => {
                    if seen_items.insert(name.clone()) {
                        catalog.items.push(name);
                        catalog.item_scripts.push(*script);
                    }
                }
                Found::Fluid(name, script) => {
                    catalog
                        .fluids
                        .entry(name.to_ascii_lowercase())
                        .or_insert(*script);
                }
                Found::Entity(name, components) => {
                    let plain = name.name.clone();
                    if seen_entities.insert(name.clone()) {
                        catalog.entities.push(name);
                        if components.sprite_config {
                            catalog.sprite_configs.push(plain.clone());
                        }
                        if components.sprite_overlay_config {
                            catalog.sprite_overlay_configs.push(plain);
                        }
                    }
                }
            }
        }
    }
    Ok(catalog)
}

fn collect(dir: &Path, files: &mut Vec<PathBuf>) -> io::Result<()> {
    for entry in fs::read_dir(dir)? {
        let path = entry?.path();
        if path.is_dir() {
            collect(&path, files)?;
        } else if path.extension().is_some_and(|extension| extension == "txt") {
            files.push(path);
        }
    }
    Ok(())
}

#[derive(Debug, Default)]
struct Components {
    sprite_config: bool,
    sprite_overlay_config: bool,
}

#[derive(Debug)]
enum Found {
    Item(ScriptName, Box<ItemScript>),
    Entity(ScriptName, Components),
    Fluid(String, Box<FluidProperties>),
}

#[derive(Default)]
struct FluidFill {
    minimum: Option<f32>,
    maximum: Option<f32>,
    pick_random: bool,
    choices: Vec<FluidChoice>,
}

impl FluidFill {
    fn finish(self, fluid: &mut FluidScript) {
        let Some((kind, amount)) = fluid.initial.as_mut() else {
            return;
        };
        let capacity = fluid.capacity;
        let (min, max) = match (self.minimum, self.maximum) {
            (None, None) => (capacity, capacity),
            (min, max) => {
                let min = min.unwrap_or(0.0);
                let max = max.unwrap_or(1.0);
                (min.min(max).clamp(0.0, 1.0) * capacity, max.max(min).clamp(0.0, 1.0) * capacity)
            }
        };
        fluid.initial_bounds = Some((min, max));
        if self.choices.len() == 1 && min == max {
            *amount = min;
        }
        if !self.pick_random || self.choices.len() < 2 {
            return;
        }
        if self.minimum.is_none() && self.maximum.is_none()
            && self.choices.iter().all(|choice| choice.kind == *kind
                && choice.fraction == 1.0 && choice.color.is_some())
        {
            *amount = capacity;
            fluid.random_colors = self.choices.into_iter().filter_map(|choice| choice.color).collect();
        } else {
            fluid.random_fluids = self.choices;
        }
    }
}

/// Walk one file's text, tracking brace depth per line.
fn parse(text: &str) -> Vec<Found> {
    let text = strip_block_comments(text);
    let mut found: Vec<Found> = Vec::new();
    let mut depth = 0i32;
    let mut module = String::new();
    let mut in_item_fluid = false;
    let mut fluid_fill = FluidFill::default();
    let mut fluid_section = None;
    let mut fluid_filter_section = None;
    for line in text.lines() {
        let line = line.trim();
        let mut words = line.split_whitespace();
        let first = words.next().unwrap_or("");
        let second = words.next();
        if depth == 1 && first == "fluid" {
            if let Some(name) = second {
                found.push(Found::Fluid(
                    name.trim_end_matches('{').to_owned(),
                    Box::default(),
                ));
                fluid_section = None;
            }
        } else if depth == 2 && matches!(found.last(), Some(Found::Fluid(_, _))) {
            if let Some((key, value)) = line.split_once('=') {
                if key.trim() == "ColorReference" {
                    if let Some(Found::Fluid(_, script)) = found.last_mut() {
                        script.color_reference = Some(value.trim().trim_end_matches(',').trim().to_owned());
                    }
                }
            }
            fluid_section = match first {
                "Properties" => Some("properties"),
                "Categories" => Some("categories"),
                "BlendWhiteList" => {
                    if let Some(Found::Fluid(_, script)) = found.last_mut() {
                        script.blend_whitelist = Some(FluidBlendFilter::default());
                    }
                    Some("whitelist")
                }
                "BlendBlackList" => {
                    if let Some(Found::Fluid(_, script)) = found.last_mut() {
                        script.blend_blacklist = Some(FluidBlendFilter::default());
                    }
                    Some("blacklist")
                }
                _ => fluid_section,
            };
        } else if depth == 3 && matches!(found.last(), Some(Found::Fluid(_, _))) {
            if let Some(Found::Fluid(_, script)) = found.last_mut() {
                match (fluid_section, first.trim_end_matches(',')) {
                    (_, "}") => fluid_section = None,
                    (Some("properties"), _) => script.apply(line),
                    (Some("categories"), category) if category != "{" && !category.is_empty() => {
                        script.beverage |= category == "Beverage";
                        script.hazardous |= category == "Hazardous";
                        script.categories.push(category.to_owned());
                    }
                    (Some("whitelist" | "blacklist"), "categories") => {
                        fluid_filter_section = Some("categories")
                    }
                    (Some("whitelist" | "blacklist"), "fluids") => {
                        fluid_filter_section = Some("fluids")
                    }
                    _ => {}
                }
            }
        } else if depth == 4 && matches!(found.last(), Some(Found::Fluid(_, _))) {
            if first == "}" {
                fluid_filter_section = None;
            } else if first != "{" && !first.is_empty() {
                if let Some(Found::Fluid(_, script)) = found.last_mut() {
                    let filter = match fluid_section {
                        Some("whitelist") => script.blend_whitelist.as_mut(),
                        Some("blacklist") => script.blend_blacklist.as_mut(),
                        _ => None,
                    };
                    if let Some(filter) = filter {
                        let value = first.trim_end_matches(',').to_owned();
                        match fluid_filter_section {
                            Some("categories") => filter.categories.push(value),
                            Some("fluids") => filter.fluids.push(value),
                            _ => {}
                        }
                    }
                }
            }
        } else if depth >= 3 && in_item_fluid {
            if let Some(Found::Item(_, script)) = found.last_mut() {
                if let (Some(fluid), Some((key, value))) = (&mut script.fluid, line.split_once('='))
                {
                    let value = value.trim().trim_end_matches(',').trim();
                    match key.trim() {
                        "Capacity" if depth == 3 => fluid.capacity = value.parse().unwrap_or(1.0),
                        "RainFactor" if depth == 3 => fluid.rain_factor = value.parse().unwrap_or(0.0),
                        "TransferRate" if depth == 3 => {
                            fluid.transfer_rate = value.parse().unwrap_or(1.0);
                        }
                        "ContainerName" if depth == 3 => fluid.name = value.to_owned(),
                        "Opened" if depth == 3 => fluid.opened = value == "true",
                        "PickRandomFluid" if depth == 3 => {
                            fluid_fill.pick_random = value.eq_ignore_ascii_case("true")
                        }
                        "InitialPercent" if depth == 3 => {
                            fluid_fill.minimum = value.parse().ok();
                            fluid_fill.maximum = fluid_fill.minimum;
                        }
                        "InitialPercentMin" if depth == 3 => {
                            fluid_fill.minimum = value.parse().ok()
                        }
                        "InitialPercentMax" if depth == 3 => {
                            fluid_fill.maximum = value.parse().ok()
                        }
                        "fluid" => {
                            // `Type:amount[:r:g:b]`: tokens 0 and 1, then optional colour tokens 2..4.
                            let mut tokens = value.split(':');
                            let name = tokens.next().unwrap_or_default();
                            if let Some(amount) = tokens.next().and_then(|token| token.parse().ok()) {
                                let color = match (
                                    tokens.next().and_then(|t| t.parse().ok()),
                                    tokens.next().and_then(|t| t.parse().ok()),
                                    tokens.next().and_then(|t| t.parse().ok()),
                                ) {
                                    (Some(r), Some(g), Some(b)) => Some([r, g, b]),
                                    _ => None,
                                };
                                if fluid.initial.is_none() {
                                    fluid.initial = Some((name.to_owned(), amount));
                                    fluid.color = color;
                                }
                                fluid_fill.choices.push(FluidChoice {
                                    kind: name.to_owned(),
                                    fraction: amount,
                                    color,
                                });
                            }
                        }
                        _ => {}
                    }
                }
            }
            if depth == 3 && first == "}" {
                in_item_fluid = false;
                if let Some(Found::Item(_, script)) = found.last_mut() {
                    if let Some(fluid) = &mut script.fluid {
                        std::mem::take(&mut fluid_fill).finish(fluid);
                    }
                }
            }
        } else if depth == 0 && first == "module" {
            if let Some(name) = second {
                module = name.trim_end_matches('{').to_owned();
            }
        } else if depth == 1 && (first == "item" || first == "entity") {
            // `item Name` or `item Name {`; anything with more words is not a
            // definition header.
            let header_only = matches!(
                (second, words.next(), words.next()),
                (Some(_), None, None) | (Some(_), Some("{"), None)
            );
            if let (true, Some(name)) = (header_only, second) {
                let script = ScriptName {
                    module: module.clone(),
                    name: name.to_owned(),
                };
                found.push(if first == "item" {
                    Found::Item(script, Box::default())
                } else {
                    Found::Entity(script, Components::default())
                });
            }
        } else if depth == 2 && line.contains('=') {
            if let Some(Found::Item(_, script)) = found.last_mut() {
                apply_item_property(script, line);
            }
        } else if depth == 2
            && !line.is_empty()
            && !line.starts_with("//")
            && first != "{"
            && first != "}"
        {
            // A nested block header (`component FluidContainer`, ...): an entity
            // component on an item.
            if first == "component" {
                if let Some(Found::Item(_, script)) = found.last_mut() {
                    script
                        .components
                        .push(second.unwrap_or("unnamed").to_owned());
                    if second == Some("FluidContainer") {
                        script.fluid = Some(FluidScript::default());
                        in_item_fluid = true;
                        fluid_fill = FluidFill::default();
                    }
                }
            }
            if first == "component" {
                if let Some(Found::Entity(_, components)) = found.last_mut() {
                    match second {
                        Some("SpriteConfig") => components.sprite_config = true,
                        Some("SpriteOverlayConfig") => components.sprite_overlay_config = true,
                        _ => {}
                    }
                }
            }
        } else if depth == 2 && first == "component" {
            if let Some(Found::Entity(_, components)) = found.last_mut() {
                match second {
                    Some("SpriteConfig") => components.sprite_config = true,
                    Some("SpriteOverlayConfig") => components.sprite_overlay_config = true,
                    _ => {}
                }
            }
        }
        depth += line.matches('{').count() as i32 - line.matches('}').count() as i32;
    }
    found
}

/// One `Key = value,` line directly inside an `item` block.
fn apply_item_property(script: &mut ItemScript, line: &str) {
    let Some((key, value)) = line.split_once('=') else {
        return;
    };
    let value = value.trim().trim_end_matches(',').trim();
    match key.trim() {
        "ItemType" | "Type" => {
            script.kind = value
                .rsplit(':')
                .next()
                .unwrap_or(value)
                .to_ascii_lowercase();
        }
        "Weight" => script.weight = value.parse().unwrap_or(script.weight),
        "FireFuelRatio" => script.fire_fuel_ratio = value.parse().unwrap_or(script.fire_fuel_ratio),
        "Tooltip" if !value.is_empty() => script.tooltip = Some(value.to_owned()),
        "WeightEmpty" => script.weight_empty = float(value),
        "AmmoType" if !value.is_empty() => script.ammo_type = Some(value.to_owned()),
        "MaxAmmo" => script.max_ammo = int(value),
        "Capacity" => script.capacity = value.parse().unwrap_or(0),
        "MaxCapacity" => script.max_item_capacity = value.parse().unwrap_or(0.0),
        "ConditionAffectsCapacity" => {
            script.condition_affects_capacity = value.eq_ignore_ascii_case("true")
        }
        "WeightReduction" => script.weight_reduction = value.parse().unwrap_or(0),
        "OBSOLETE" => script.obsolete = value.eq_ignore_ascii_case("true"),
        "SkillTrained" => script.skill_trained = Some(value.to_owned()),
        "LvlSkillTrained" => script.level_trained = value.parse().unwrap_or_default(),
        "NumLevelsTrained" => script.levels_trained = value.parse().unwrap_or_default(),
        "NumberOfPages" => script.number_of_pages = value.parse().unwrap_or(-1),
        "Sharpness" => {
            script.sharpness = value.parse::<f32>().ok().filter(|value| value.is_finite());
        }
        "HeadCondition" => script.head_condition = value.parse().ok(),
        "WeaponSpritesByIndex" => {
            script.weapon_model_count = value.split(';').filter(|part| !part.trim().is_empty()).count();
        }
        "StaticModelsByIndex" | "WorldStaticModelsByIndex" => {
            let count = value.split(';').filter(|part| !part.trim().is_empty()).count();
            script.indexed_model_count = script.indexed_model_count.max(count);
        }
        "HeadConditionMax" => script.head_condition_max = value.parse().ok(),
        "HeadConditionLowerChanceMultiplier" => {
            script.head_condition_wear_multiplier = value.parse::<f32>().ok()
                .filter(|value| value.is_finite() && *value >= 0.0).unwrap_or(1.0);
        }
        "Researchablerecipes" | "ResearchableRecipes" => script.researchable_recipes = value
            .split(';').map(str::trim).filter(|name| !name.is_empty()).map(str::to_owned).collect(),
        "LearnedRecipes" => script.learned_recipes = value.split(';').map(str::trim)
            .filter(|recipe| !recipe.is_empty()).map(str::to_owned).collect(),
        "CanBeWrite" => script.can_be_write = value.eq_ignore_ascii_case("true"),
        "magazine_subject" => {
            script.magazine_subjects.extend(value.split(';').map(|s| s.trim().to_ascii_lowercase()));
        }
        "book_subject" => {
            script.book_subjects = value.split(';').map(str::trim).map(str::to_owned).collect();
        }
        "OnCreate" => {
            script.on_create = true;
            if matches!(value, "ItemCodeOnCreate.onCreateRecipeMagazine" | "ItemCodeOnCreate.onCreateSubjectMagazine" | "ItemCodeOnCreate.onCreateTVMagazine") {
                script.magazine_callback = Some(value.to_owned());
            }
            script.subject_book = value == "ItemCodeOnCreate.onCreateSubjectBook";
            script.fabric_roll_color = value == "ItemCodeOnCreate.onCreateFabricRoll";
            script.gas_mask_create = value == "ItemCodeOnCreate.onCreateGasMask";
            script.pop_bottle_create = value == "ItemCodeOnCreate.onCreatePopBottle";
            script.soda_can_create = value == "ItemCodeOnCreate.onCreateSodaCan";
        }
        "StaticModel" if !value.is_empty() => script.static_model = Some(value.to_owned()),
        "WorldStaticModel" if !value.is_empty() => script.world_static_model = Some(value.to_owned()),
        "WithoutDrainable" if !value.is_empty() => script.without_drainable = Some(value.to_owned()),
        key if key.eq_ignore_ascii_case("DisplayCategory") => script.loot.display = value.to_owned(),
        key if key.eq_ignore_ascii_case("Medical") => script.loot.medical = value.eq_ignore_ascii_case("true"),
        key if key.eq_ignore_ascii_case("CannedFood") => script.loot.canned = value.eq_ignore_ascii_case("true"),
        key if key.eq_ignore_ascii_case("MechanicsItem") => script.loot.mechanics = value.eq_ignore_ascii_case("true"),
        key if key.eq_ignore_ascii_case("SurvivalGear") => script.loot.survival = value.eq_ignore_ascii_case("true"),
        key if key.eq_ignore_ascii_case("MediaCategory") => script.loot.media = true,
        "RecordedMediaCat" => {
            script.loot.media = true;
            script.complex = true;
            script
                .complex_reason
                .get_or_insert_with(|| "recorded media".to_owned());
        }
        "ClothingItem" => script.clothing_item = Some(value.to_owned()),
        "ClothingItemExtra" => {
            script.clothing_item_extra = value.split(';').map(str::trim)
                .filter(|name| !name.is_empty()).map(str::to_owned).collect();
        }
        "CanHaveHoles" => script.can_have_holes = value.eq_ignore_ascii_case("true"),
        "Cosmetic" => script.cosmetic = value.eq_ignore_ascii_case("true"),
        "FabricType" if !value.is_empty() => script.fabric_type = Some(value.to_owned()),
        "ClothingExtraSubmenu" => script.clothing_extra_submenu = !value.is_empty(),
        "MakeUpType" => script.makeup_type = Some(value.to_owned()),
        "BodyLocation" => script.body_location = Some(value.to_owned()),
        "AcceptItemFunction" => script.accept_item_function = Some(value.to_owned()),
        "CanBeEquipped" if !value.is_empty() => script.can_be_equipped = Some(value.to_owned()),
        "ChanceToFall" => script.chance_to_fall = value.parse().unwrap_or_default(),
        "ConditionMax" => {
            if let Ok(maximum) = value.parse() {
                script.condition_max = maximum;
            }
        }
        "ConditionLowerStandard" => {
            script.condition_lower_standard = value.parse::<f32>().unwrap_or_default() as u32;
        }
        "engineLoudness" => script.engine_loudness = float(value).unwrap_or_default(),
        "ChanceToSpawnDamaged" => script.chance_to_spawn_damaged = value.parse().unwrap_or_default(),
        "ConditionLowerChanceOneIn" => {
            if let Ok(chance) = value.parse::<u32>() {
                script.condition_lower_chance = chance.max(1);
            }
        }
        "RemoveOnBroken" => script.remove_on_broken = is_true(value),
        "BloodLocation" => {
            script.blood_location = value
                .split(';')
                .map(|t| t.trim().to_owned())
                .filter(|t| !t.is_empty())
                .collect();
        }
        "ScratchDefense" => script.scratch_defense = value.parse().unwrap_or(0.0),
        "BulletDefense" => script.bullet_defense = value.parse().unwrap_or(0.0),
        "BulletHitArmourSound" if !value.is_empty() => script.bullet_hit_armour_sound = Some(value.to_owned()),
        "WeaponHitArmourSound" if !value.is_empty() => script.weapon_hit_armour_sound = Some(value.to_owned()),
        "VisionModifier" => {
            if let Some(modifier) = float(value).filter(|modifier| modifier.is_finite()) {
                script.vision_modifier = modifier;
            }
        }
        "VisualAid" => script.visual_aid = is_true(value),
        "DiscomfortModifier" => {
            if let Ok(modifier) = value.parse::<f32>() {
                if modifier.is_finite() {
                    script.discomfort_modifier = modifier;
                }
            }
        }
        "RunSpeedModifier" => {
            if let Some(modifier) = float(value).filter(|modifier| modifier.is_finite()) {
                script.run_speed_modifier = modifier;
            }
        }
        "Insulation" | "WindResistance" | "WaterResistance" => {
            if let Ok(value) = value.parse::<f32>() {
                if value.is_finite() {
                    let field = match key.trim() {
                        "Insulation" => &mut script.insulation,
                        "WindResistance" => &mut script.wind_resistance,
                        _ => &mut script.water_resistance,
                    };
                    *field = value;
                }
            }
        }
        "ProtectFromRainWhenEquipped" => {
            script.rain_protection_when_held = value.eq_ignore_ascii_case("true");
        }
        "StompPower" => script.stomp_power = float(value),
        "BiteDefense" => script.bite_defense = value.parse().unwrap_or(0.0),
        "CorpseSicknessDefense" => script.corpse_sickness_defense = value.parse().unwrap_or(0.0),
        "NeckProtectionModifier" => script.neck_protection = value.parse().ok(),
        "HungerChange" => script.food.hunger_change = value.parse().unwrap_or(0.0),
        "CanBandage" => script.can_bandage = value.eq_ignore_ascii_case("true"),
        "BandagePower" => script.bandage_power = value.parse().unwrap_or(0.0),
        "AlcoholPower" => script.alcohol_power = value.parse().unwrap_or(0.0),
        "EatType" => script.eat_type = value.to_owned(),
        key if key.eq_ignore_ascii_case("EatTime") => script.eat_time = value.parse().ok(),
        "Alcoholic" => script.alcoholic = value.eq_ignore_ascii_case("true"),
        "ReplaceOnUse" => script.replace_on_use = Some(value.to_owned()),
        "ReplaceOnDeplete" => script.replace_on_deplete = Some(value.to_owned()),
        "IconFluidMask" => script.icon_fluid_mask = !value.is_empty(),
        "ReplaceOnExtinguish" => script.replace_on_extinguish = Some(value.to_owned()),
        "UseWhileUnequipped" => script.use_while_unequipped = value.eq_ignore_ascii_case("true"),
        "SoundRadius" => script.sound_radius = value.parse().unwrap_or_default(),
        key if key.eq_ignore_ascii_case("cantBeConsolided") => {
            script.cannot_consolidate = is_true(value);
        }
        "KeepOnDeplete" => {
            script.keep_on_deplete = is_true(value);
            script.disappear_on_use = !script.keep_on_deplete;
        }
        "DisappearOnUse" => script.disappear_on_use = is_true(value),
        "ItemAfterCleaning" => script.item_after_cleaning = Some(value.to_owned()),
        "ItemWhenDry" => script.item_when_dry = Some(value.to_owned()),
        "Wet" => script.wet = is_true(value),
        "WetCooldown" => script.wet_cooldown = value.parse().ok(),
        "DigType" => script.dig_type = Some(value.to_owned()),
        "Tags" => {
            script.tags = value
                .split(';')
                .map(str::trim)
                .filter(|tag| !tag.is_empty())
                .map(str::to_owned)
                .collect();
            script.reusable_bandage = script
                .tags
                .iter()
                .any(|tag| tag.rsplit(':').next() == Some("reusablebandage"));
        }
        "ThirstChange" => script.food.thirst_change = value.parse().unwrap_or(0.0),
        key if key.eq_ignore_ascii_case("EnduranceChange") => {
            script.food.endurance_change = value.parse().unwrap_or(0.0);
        }
        "Calories" => script.food.calories = value.parse().unwrap_or(0.0),
        "Carbohydrates" => script.food.carbohydrates = value.parse().unwrap_or(0.0),
        "Lipids" => script.food.lipids = value.parse().unwrap_or(0.0),
        "Proteins" => script.food.proteins = value.parse().unwrap_or(0.0),
        key if key.eq_ignore_ascii_case("PainReduction") => {
            script.food.pain_reduction = value.parse().unwrap_or(0.0);
        }
        key if key.eq_ignore_ascii_case("FluReduction") => {
            script.food.flu_reduction = value.parse().unwrap_or(0);
        }
        "FoodSicknessChange" => script.food.food_sickness_change = value.parse().unwrap_or(0),
        "OnEat" => script.food.consumes_nicotine = value == "RecipeCodeOnEat.consumeNicotine",
        "RequireInHandOrInventory" => {
            script.food.ignition_sources = value.split('/').map(str::trim).filter(|name| !name.is_empty()).map(str::to_owned).collect();
        }
        "InverseCoughProbability" => script.food.inverse_cough_probability = value.parse().unwrap_or_default(),
        "InverseCoughProbabilitySmoker" => {
            script.food.inverse_cough_probability_smoker = value.parse().unwrap_or_default()
        }
        "ReduceInfectionPower" => script.food.reduce_infection_power = value.parse().unwrap_or(0.0),
        "Poison" => script.food.poison = is_true(value),
        "PoisonPower" => script.food.poison_power = int(value).unwrap_or_default() as i8,
        "PoisonDetectionLevel" => script.food.poison_level_for_recipe = int(value).unwrap_or_default(),
        "UseForPoison" => script.food.use_for_poison = int(value).unwrap_or_default() as i16,
        "HerbalistType" => script.food.herbalist_type = (!value.is_empty()).then(|| value.to_owned()),
        "DaysFresh" => script.food.days_fresh = value.parse::<f32>().ok().map(|days| days as i32),
        "DaysTotallyRotten" => {
            script.food.days_totally_rotten = value.parse::<f32>().ok().map(|days| days as i32);
        }
        "ReplaceOnRotten" => {
            script.food.replace_on_rotten = (!value.is_empty()).then(|| value.to_owned())
        }
        "CantBeFrozen" => script.food.cant_be_frozen = value.eq_ignore_ascii_case("true"),
        "Spice" => script.food.spice = value.eq_ignore_ascii_case("true"),
        "IsCookable" => script.food.is_cookable = value.eq_ignore_ascii_case("true"),
        "MinutesToCook" => script.food.minutes_to_cook = value.parse().ok(),
        "BadInMicrowave" => script.food.bad_in_microwave = value.eq_ignore_ascii_case("true"),
        "RemoveUnhappinessWhenCooked" => script.food.remove_unhappiness_when_cooked = is_true(value),
        "RemoveNegativeEffectOnCooked" => script.food.remove_negative_effect_on_cooked = is_true(value),
        "ReplaceOnCooked" => {
            script.food.replace_on_cooked = value.split(';').map(str::trim).filter(|name| !name.is_empty()).map(str::to_owned).collect();
        }
        "OnCooked" => script.food.on_cooked = (!value.is_empty()).then(|| value.to_owned()),
        "EvolvedRecipeName" => script.food.evolved_recipe_name = (!value.is_empty()).then(|| value.to_owned()),
        "AnimalFeedType" => script.animal_feed_type = (!value.is_empty()).then(|| value.to_owned()),
        "FoodType" => script.food.food_type = (!value.is_empty()).then(|| value.to_owned()),
        "EvolvedRecipe" => {
            script.food.evolved_ingredients.extend(value.split(';').filter_map(|entry| {
                let (recipe, use_spec) = entry.trim().rsplit_once(':')?;
                let (uses, flags) = use_spec.split_once('|').unwrap_or((use_spec, ""));
                Some(EvolvedIngredient {
                    recipe: recipe.trim().to_owned(),
                    uses: uses.trim().parse().ok()?,
                    cooked: flags.split('|').any(|flag| flag.trim() == "Cooked"),
                })
            }));
        }
        "MinutesToBurn" => script.food.minutes_to_burn = value.parse().ok(),
        "IsDung" => script.food.is_dung = is_true(value),
        "CantEat" => script.food.cant_eat = value.eq_ignore_ascii_case("true"),
        "DangerousUncooked" => {
            script.food.dangerous_uncooked = value.eq_ignore_ascii_case("true");
        }
        "BadCold" => script.food.bad_cold = is_true(value),
        "GoodHot" => script.food.good_hot = is_true(value),
        "ActivatedItem" => script.activated_item = is_true(value),
        "UseDelta" => script.use_delta = value.parse().ok(),
        "ColorRed" => script.color_rgb[0] = value.parse().unwrap_or(255),
        "ColorGreen" => script.color_rgb[1] = value.parse().unwrap_or(255),
        "ColorBlue" => script.color_rgb[2] = value.parse().unwrap_or(255),
        "Padlock" => script.padlock = is_true(value),
        "DigitalPadlock" => script.digital_padlock = is_true(value),
        "Map" => script.map = Some(value.to_owned()),
        "WorldObjectSprite" => script.world_object_sprite = Some(value.to_owned()),
        // The weapon keys.
        "MaxRange" => script.weapon.max_range = float(value),
        key if key.eq_ignore_ascii_case("MaxHitCount") => script.weapon.max_hit_count = int(value),
        key if key.eq_ignore_ascii_case("ProjectileCount") => script.weapon.projectile_count = int(value),
        "PhysicsObject" if !value.is_empty() => script.weapon.physics_object = Some(value.to_owned()),
        key if key.eq_ignore_ascii_case("triggerExplosionTimer") => script.weapon.throwable.trigger_timer = int(value),
        key if key.eq_ignore_ascii_case("ExplosionTimer") => {
            script.weapon.throwable.explosion_timer = int(value);
            script.weapon.explosion_timer = int(value);
        }
        "SensorRange" => script.weapon.throwable.sensor_range = int(value),
        "ExplosionPower" => script.weapon.throwable.explosion_power = int(value),
        "ExplosionRange" => script.weapon.throwable.explosion_range = int(value),
        "ExplosionDuration" => script.weapon.throwable.explosion_duration = int(value),
        "FireRange" => script.weapon.throwable.fire_range = int(value),
        "FireStartingEnergy" => script.weapon.throwable.fire_starting_energy = int(value),
        "FireStartingChance" => script.weapon.throwable.fire_starting_chance = int(value),
        "SmokeRange" => script.weapon.throwable.smoke_range = int(value),
        "NoiseRange" => script.weapon.throwable.noise_range = int(value),
        "NoiseDuration" => script.weapon.throwable.noise_duration = int(value),
        "ExtraDamage" => script.weapon.throwable.extra_damage = float(value),
        "ExplosionSound" => script.weapon.throwable.explosion_sound = Some(value.to_owned()),
        "CountDownSound" => script.weapon.throwable.countdown_sound = Some(value.to_owned()),
        "PlacedSprite" => script.weapon.throwable.placed_sprite = Some(value.to_owned()),
        "CanBePlaced" => script.weapon.throwable.placeable = is_true(value),
        "CanBeReused" => script.weapon.throwable.reusable = is_true(value),
        "RemoteController" => script.remote_controller = is_true(value),
        "RemoteRange" => script.remote_range = int(value),
        "CanBeRemote" => script.weapon.throwable.remote = is_true(value),
        "Ranged" => script.weapon.ranged = is_true(value),
        "RangeFalloff" => script.weapon.range_falloff = is_true(value),
        "TwoHandWeapon" => script.weapon.two_handed = is_true(value),
        key if key.eq_ignore_ascii_case("UseEndurance") => {
            script.weapon.use_endurance = Some(is_true(value))
        }
        key if key.eq_ignore_ascii_case("EnduranceMod") => script.weapon.endurance_mod = float(value),
        key if key.eq_ignore_ascii_case("StrainModifier") => script.weapon.strain_modifier = float(value),
        "CloseKillMove" => script.weapon.jaw_stab = value == "Jaw_Stab",
        "MinRange" => script.weapon.min_range = float(value),
        "SwingAnim" => script.weapon.swing_animation = Some(value.to_owned()),
        "IsAimedFirearm" => script.weapon.aimed_firearm = is_true(value),
        "AmmoBox" if !value.is_empty() => script.weapon.ammo_box = Some(value.to_owned()),
        "MagazineType" if !value.is_empty() => script.weapon.magazine_type = Some(value.to_owned()),
        "chamberRoundType" => {
            script.weapon.can_chamber_round = matches!(
                value,
                "LoadChamberHandgun" | "LoadChamberLeverAction" | "LoadChamberM16" | "LoadChamberRifle"
            )
        }
        "HaveChamber" => script.weapon.have_chamber = Some(is_true(value)),
        "AmmoPerShoot" => script.weapon.ammo_per_shot = int(value),
        "ManuallyRemoveSpentRounds" => script.weapon.manual_spent_rounds = is_true(value),
        "RackAfterShoot" => script.weapon.rack_after_shoot = is_true(value),
        "InsertAllBulletsReload" => script.weapon.insert_all_rounds = is_true(value),
        "JamGunChance" => script.weapon.jam_chance = float(value).unwrap_or(0.0),
        "WeaponReloadType" if !value.is_empty() => {
            script.weapon.reload_type = Some(value.to_owned())
        }
        "Categories" => {
            script.weapon_skill_categories = value.split(';').map(str::trim)
                .filter(|value| !value.is_empty()).map(str::to_owned).collect();
            script.weapon.melee = value.split(';').any(|category| !category.trim().is_empty());
            script.weapon.blunt = value
                .split(';')
                .any(|category| matches!(category.trim(), "base:blunt" | "base:smallblunt"));
        }
        "MinRangeRanged" => script.weapon.min_range_ranged = float(value),
        "ClipSize" => script.weapon.clip_size = int(value),
        "MinDamage" => script.weapon.min_damage = float(value),
        "KnockBackOnNoDeath" => script.weapon.knock_back_on_no_death = is_true(value),
        "MaxDamage" => script.weapon.max_damage = float(value),
        "TreeDamage" => script.weapon.tree_damage = int(value),
        "DoorDamage" => script.weapon.door_damage = int(value),
        "DoorHitSound" => script.weapon.door_hit_sound = Some(value.to_owned()),
        "CritDmgMultiplier" => script.weapon.critical_damage_multiplier = float(value),
        "RecoilDelay" => script.weapon.recoil_delay = int(value),
        key if key.eq_ignore_ascii_case("AimingTime") => script.weapon.aiming_time = int(value),
        key if key.eq_ignore_ascii_case("ReloadTime") => script.weapon.reload_time = int(value),
        "HitChance" => script.weapon.hit_chance = int(value),
        key if key.eq_ignore_ascii_case("AimingPerkHitChanceModifier") => {
            script.weapon.aiming_perk_hit_chance_modifier = float(value).unwrap_or_default();
        }
        "MinAngle" => script.weapon.min_angle = float(value),
        "MaxAngle" => script.weapon.max_angle = float(value),
        "FireMode" => script.weapon.fire_mode = Some(value.to_owned()),
        "CyclicRateMultiplier" => script.weapon.cyclic_rate_multiplier = float(value),
        "BloodLevel" => script.weapon.blood_level = float(value),
        "WeaponSprite" => script.weapon.weapon_sprite = Some(value.to_owned()),
        "MinSightRange" => script.weapon.min_sight_range = float(value),
        "MaxSightRange" => script.weapon.max_sight_range = float(value),
        "PartType" if !value.is_empty() => script.weapon_part.slot = Some(value.to_owned()),
        "MountOn" => {
            script.weapon_part.mount_on = value
                .split(';')
                .map(str::trim)
                .filter(|name| !name.is_empty())
                .map(str::to_owned)
                .collect()
        }
        "CanAttach" if !value.is_empty() => script.weapon_part.can_attach = Some(value.to_owned()),
        "CanDetach" if !value.is_empty() => script.weapon_part.can_detach = Some(value.to_owned()),
        "OnAttach" if !value.is_empty() => script.weapon_part.on_attach = Some(value.to_owned()),
        "OnDetach" if !value.is_empty() => script.weapon_part.on_detach = Some(value.to_owned()),
        "WeightModifier" => script.weapon_part.weight_modifier = float(value).unwrap_or(0.0),
        "MaxRangeModifier" => script.weapon_part.max_range = float(value).unwrap_or(0.0),
        "ReloadTimeModifier" => script.weapon_part.reload_time = int(value).unwrap_or(0),
        "RecoilDelayModifier" => script.weapon_part.recoil_delay = float(value).unwrap_or(0.0),
        "AimingTimeModifier" => script.weapon_part.aiming_time = int(value).unwrap_or(0),
        "HitChanceModifier" => script.weapon_part.hit_chance = int(value).unwrap_or(0),
        key if key.eq_ignore_ascii_case("LowLightBonus") => {
            script.weapon_part.low_light_bonus = float(value).unwrap_or_default();
        }
        "DamageModifier" => script.weapon_part.damage = float(value).unwrap_or(0.0),
        // The `DeviceData` keys.
        "DisplayName" => script.device.display_name = Some(value.to_owned()),
        "TwoWay" => script.device.two_way = is_true(value),
        "TransmitRange" => script.device.transmit_range = int(value),
        "MicRange" => script.device.mic_range = int(value),
        "BaseVolumeRange" => script.device.base_volume_range = float(value),
        "IsPortable" => script.device.is_portable = is_true(value),
        "IsTelevision" => script.device.is_television = is_true(value),
        "IsHighTier" => script.device.is_high_tier = is_true(value),
        "MinChannel" => script.device.min_channel = int(value),
        "MaxChannel" => script.device.max_channel = int(value),
        "UsesBattery" => script.device.uses_battery = is_true(value),
        "AcceptMediaType" => script.device.accept_media_type = int(value),
        "NoTransmit" => script.device.no_transmit = is_true(value),
        "UnhappyChange" => script.food.unhappy_change = value.parse().unwrap_or(0.0),
        "BoredomChange" => script.food.boredom_change = value.parse().unwrap_or(0.0),
        "StressChange" => script.food.stress_change = value.parse().unwrap_or(0.0),
        key if key.eq_ignore_ascii_case("FatigueChange") => {
            script.food.fatigue_change = value.parse().unwrap_or(0.0);
        }
        _ => {}
    }
}

fn is_true(value: &str) -> bool {
    value.eq_ignore_ascii_case("true")
}

fn float(value: &str) -> Option<f32> {
    value.parse().ok()
}

/// An integer key: a script that writes `10.0` for an int field still means 10.
fn int(value: &str) -> Option<i32> {
    value
        .parse::<i32>()
        .ok()
        .or_else(|| value.parse::<f32>().ok().map(|number| number as i32))
}

fn strip_block_comments(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(start) = rest.find("/*") {
        out.push_str(&rest[..start]);
        match rest[start + 2..].find("*/") {
            Some(end) => rest = &rest[start + 2 + end + 2..],
            None => return out,
        }
    }
    out.push_str(rest);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn firearm_vision_inputs_distinguish_safety_goggles_and_prescription_glasses() {
        let assets = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets/scripts/generated/items");
        let source = std::fs::read_to_string(assets.join("clothing.txt")).unwrap();
        let items = parse(&source);
        for (name, vision, aid) in [
            ("Glasses_SafetyGoggles", 0.75, false),
            ("Glasses_Prescription", 1.0, true),
        ] {
            let script = items.iter().find_map(|entry| match entry {
                Found::Item(item, script) if item.name == name => Some(script),
                _ => None,
            }).unwrap();
            assert_eq!(script.vision_modifier, vision);
            assert_eq!(script.visual_aid, aid);
        }
    }

    #[test]
    fn stock_firearm_and_sight_expose_their_separate_hit_chance_inputs() {
        let assets = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets/scripts/generated/items");
        let weapon_text = std::fs::read_to_string(assets.join("weapon.txt")).unwrap();
        let pistol = parse(&weapon_text).into_iter().find_map(|entry| match entry {
            Found::Item(name, script) if name.name == "Pistol" => Some(script),
            _ => None,
        }).unwrap();
        assert_eq!(pistol.weapon.aiming_perk_hit_chance_modifier, 4.0);
        assert_eq!(pistol.weapon_part.hit_chance, 0);

        let attachment_text = std::fs::read_to_string(assets.join("weaponpart.txt")).unwrap();
        let sight = parse(&attachment_text).into_iter().find_map(|entry| match entry {
            Found::Item(name, script) if name.name == "TritiumSights" => Some(script),
            _ => None,
        }).unwrap();
        assert_eq!(sight.weapon_part.low_light_bonus, 5.0);
        assert_eq!(sight.weapon.min_sight_range, Some(2.0));
        assert_eq!(sight.weapon.max_sight_range, Some(6.0));
        assert_eq!(sight.weapon.aiming_perk_hit_chance_modifier, 0.0);
    }

    #[test]
    fn stock_hit_counts_accept_generated_and_java_spellings() {
        let mut item = ItemScript::default();
        for (key, n) in [("MaxHitcount", 0), ("MaxHitCount", 3)] {
            apply_item_property(&mut item, &format!("{key} = {n},"));
            assert_eq!(item.weapon.max_hit_count, Some(n));
        }
        for (key, n) in [("Projectilecount", 9), ("ProjectileCount", 1)] {
            apply_item_property(&mut item, &format!("{key} = {n},"));
            assert_eq!(item.weapon.projectile_count, Some(n));
        }
    }

    #[test]
    fn throwable_physics_object_is_read_from_weapon_scripts() {
        let source = "module Base {\n item Molotov\n {\n ItemType = base:weapon,\n PhysicsObject = Base.Molotov,\n MaxRange = 8,\n FireRange = 6,\n FireStartingEnergy = 40,\n FireStartingChance = 50,\n triggerExplosionTimer = 50,\n CanBeRemote = true,\n ExtraDamage = 2.5,\n }\n }";
        let [Found::Item(_, script)]: [Found; 1] = parse(source).try_into().unwrap() else {
            panic!("expected one weapon script");
        };
        assert_eq!(script.weapon.physics_object.as_deref(), Some("Base.Molotov"));
        assert_eq!(script.weapon.max_range, Some(8.0));
        assert_eq!(script.weapon.throwable.fire_range, Some(6));
        assert_eq!(script.weapon.throwable.fire_starting_energy, Some(40));
        assert_eq!(script.weapon.throwable.fire_starting_chance, Some(50));
        assert_eq!(script.weapon.throwable.trigger_timer, Some(50));
        assert_eq!(script.weapon.throwable.extra_damage, Some(2.5));
        assert!(script.weapon.throwable.remote);
    }

    #[test]
    fn placed_explosion_timer_is_separate_from_projectile_fuse() {
        let source = "module Base {\n item Trap\n {\n ItemType = base:weapon,\n ExplosionTimer = 5,\n triggerExplosionTimer = 50,\n }\n }";
        let [Found::Item(_, script)]: [Found; 1] = parse(source).try_into().unwrap() else { panic!("expected item"); };
        assert_eq!(script.weapon.throwable.explosion_timer, Some(5));
        assert_eq!(script.weapon.explosion_timer, Some(5));
        assert_eq!(script.weapon.throwable.trigger_timer, Some(50));
    }

    #[test]
    fn firearm_timing_fields_are_case_insensitive_and_optional() {
        for (keys, expected) in [
            ("AimingTime = 25,\nReloadTime = 30,", (Some(25), Some(30))),
            ("Aimingtime = 25,\nReloadtime = 30,", (Some(25), Some(30))),
            ("aImInGtImE = 0,\nrElOaDtImE = 0,", (Some(0), Some(0))),
            ("", (None, None)),
        ] {
            let source = format!(
                "module Base {{\n item Pistol\n {{\n ItemType = base:weapon,\n {keys}\n }}\n }}"
            );
            let [Found::Item(_, script)]: [Found; 1] = parse(&source).try_into().unwrap() else {
                panic!("expected one weapon script");
            };
            assert_eq!(
                (script.weapon.aiming_time, script.weapon.reload_time),
                expected
            );
            let tail = crate::item_build::weapon_tail(&script);
            assert_eq!(
                (tail.aiming_time, tail.reload_time),
                (
                    expected.0.unwrap_or_default(),
                    expected.1.unwrap_or_default()
                )
            );
        }
    }

    #[test]
    fn deterministic_component_fill_uses_capacity_and_the_initial_percentage() {
        for (setting, expected) in [
            ("", 10.0),
            ("InitialPercent = 0.4,", 4.0),
            ("InitialPercentMin = 0.5,\nInitialPercentMax = 0.5,", 5.0),
        ] {
            let source = format!(
                "module Base {{\n item Jug\n {{\n component FluidContainer\n {{\n
                 Capacity = 10.0,\n {setting}\n Fluids\n {{\n fluid = Petrol:1.0,\n }}\n }}\n }}\n }}"
            );
            let [Found::Item(_, script)]: [Found; 1] = parse(&source).try_into().unwrap() else {
                panic!("expected one item script");
            };
            assert_eq!(
                script.fluid.unwrap().initial,
                Some(("Petrol".into(), expected))
            );
        }
    }

    const SAMPLE: &str = "
module Base
{
    /* item Commented { } */
    item Axe
    {
        Weight = 1,
    }
    item Hammer {
        Weight = 2,
    }
    entity WoodSign
    {
        component SpriteConfig
        {
            row = a,
        }
        component CraftRecipe
        {
            inputs
            {
                item 1 tags[base:hammer] mode:keep,
                item 3 [Base.Plank],
            }
        }
    }
    entity Drying
    {
        component SpriteOverlayConfig { }
    }
}
";

    #[test]
    fn definitions_are_top_level_blocks_only() {
        let found = parse(SAMPLE);
        let items: Vec<_> = found
            .iter()
            .filter_map(|f| match f {
                Found::Item(name, _) => Some(name.name.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(items, ["Axe", "Hammer"], "recipe inputs are not items");
    }

    #[test]
    fn an_items_class_weight_and_capacity_come_from_its_own_block() {
        let text = "
module Base
{
    item TinnedBeans
    {
        DisplayCategory = Food,
        ItemType = base:food,
        Weight = 0.8,
        ReduceInfectionPower = 50.0,
        component FluidContainer
        {
            Capacity = 99,
            Weight = 7,
        }
    }
    item Bag
    {
        ItemType = base:container,
        Capacity = 20,
        WeightReduction = 60,
        Weight = 0.5,
    }
    item Old
    {
        Type = Weapon,
    }
    item Plain
    {
    }
}
";
        let scripts: Vec<ItemScript> = parse(text)
            .into_iter()
            .filter_map(|found| match found {
                Found::Item(_, script) => Some(*script),
                _ => None,
            })
            .collect();
        assert_eq!(scripts[0].kind, "food");
        assert_eq!(scripts[0].weight, 0.8);
        assert_eq!(scripts[0].food.reduce_infection_power, 50.0);
        assert_eq!(
            scripts[0].capacity, 0,
            "a nested component's Capacity is not the item's"
        );
        assert_eq!(scripts[1].kind, "container");
        assert_eq!((scripts[1].capacity, scripts[1].weight_reduction), (20, 60));
        assert_eq!(scripts[2].kind, "weapon", "the older Type key still reads");
        assert_eq!(scripts[3].kind, "normal", "no key: a normal item");
    }

    #[test]
    fn fluid_properties_use_only_their_own_stock_sub_blocks() {
        let text = "
module Base
{
    fluid TestDrink
    {
        Categories
        {
            Beverage,
        }
        Properties
        {
            ThirstChange = -55.0,
            Calories = 200.0,
            alcohol = 0.04,
        }
        Poison
        {
            HungerChange = 99,
        }
    }
    fluid TaintedWater
    {
        Categories
        {
            Beverage,
            Hazardous,
        }
    }
}";
        let mut found = parse(text).into_iter();
        let Some(Found::Fluid(name, properties)) = found.next() else {
            panic!("missing drink script");
        };
        assert_eq!(name, "TestDrink");
        assert!(properties.beverage);
        assert!(!properties.hazardous);
        assert_eq!(properties.food.thirst_change, -55.0);
        assert_eq!(properties.food.calories, 200.0);
        assert_eq!(properties.food.hunger_change, 0.0);
        assert_eq!(properties.alcohol, 0.04);
        let Some(Found::Fluid(_, tainted)) = found.next() else {
            panic!("missing tainted water script");
        };
        assert!(tainted.beverage && tainted.hazardous);
    }

    #[test]
    fn a_comment_is_not_a_nested_block_and_a_component_is() {
        let text = "
module Base
{
    item Book
    {
        ItemType = base:literature,
        // a comment line inside the item
        NumberOfPages = 220,
        CanBeWrite = true,
    }
    item Bottle
    {
        Weight = 1,
        component FluidContainer
        {
            Capacity = 1,
        }
    }
    item Scripted
    {
        OnCreate = Recipe.OnCreate.Thing,
    }
}
";
        let scripts: Vec<ItemScript> = parse(text)
            .into_iter()
            .filter_map(|found| match found {
                Found::Item(_, script) => Some(*script),
                _ => None,
            })
            .collect();
        assert!(!scripts[0].complex);
        assert_eq!(
            (scripts[0].number_of_pages, scripts[0].can_be_write),
            (220, true)
        );
        assert!(
            !scripts[1].complex,
            "an entity component does not block a build"
        );
        assert_eq!(scripts[1].components, ["FluidContainer"]);
        assert!(
            !scripts[2].complex && scripts[2].on_create,
            "OnCreate is noted, not blocking"
        );
    }

    #[test]
    fn components_attach_to_their_entity() {
        let found = parse(SAMPLE);
        let entities: Vec<_> = found
            .iter()
            .filter_map(|f| match f {
                Found::Entity(name, c) => {
                    Some((name.name.as_str(), c.sprite_config, c.sprite_overlay_config))
                }
                _ => None,
            })
            .collect();
        assert_eq!(
            entities,
            [("WoodSign", true, false), ("Drying", false, true)]
        );
    }
}
