mod butchery;
mod removal;
#[cfg(test)]
mod carry_weight_tests;
mod eggs;
mod idle;
mod encounters;
mod pens;
mod predator;
pub(super) mod field_tools;
mod ranch;
mod roadside;
mod rivalry;
mod mating;
mod maturity;
mod migration;
mod tracks;
use tracks::TraceKind;
mod needs;
mod fleece;
mod dairy;
mod feeding;
mod grazing;
mod stress;
mod leading;
mod editor;
mod breeding_editor;
mod yield_editor;
mod hutch_editor;
mod nursing;
mod poultry_genetics;
mod pregnancy;
pub(super) mod trapping;
mod vermin;
mod trailer;

use super::animal_fixtures::HutchHost;
use super::topology::{At, Form, Object};
use super::{Game, Target};
use eggs::{EggLayer, Fertility};
use nec_game::inventory::ItemEdit;
use nec_game::loot::Rng;
use nec_persist::{Key, StoreWrite};
use nec_proto::animal::{self, Animal, Location};
use nec_proto::fluid::FluidContainer;
use nec_proto::inventory::ContainerId;
use nec_proto::item::ItemRecord;
use nec_proto::services::{put_i16, put_i32, put_i64, put_utf};
use nec_proto::timed_action::{self, Argument, TimedRequest};
use nec_proto::{PacketType, Reader};
use pregnancy::{authored_number, growth_day, LitterSize, Pregnancy};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::io;
use std::path::Path;

enum DeathFeedback {
    Editor,
    Story,
    Carried(i32),
    Roost(At),
    Animal(At, Vec<u8>),
    Vehicle(Vec<u8>),
    Trailer { durable: i32, grab: bool },
}

const PREFIX: &str = "m8:animal:";
const TRACK: &str = "m8:animal-tracks";
const TRACK_LIFETIME: f64 = 96.0;
const ANIMAL_CELL: i32 = 256;
const TRACK_SEARCH_MS: u64 = 500;
const STATE: &str = "m8:animal-cursor";

#[derive(Clone, Debug)]
struct Breed {
    milk_type: Option<String>,
    feathers: Option<(String, u16)>,
    corpse: animal::CorpseTextures,
    roster: Option<poultry_genetics::Roster>,
    texture: String,
    parts: butchery::Definition,
}

#[derive(Clone, Debug)]
pub(super) struct Species {
    breeds: HashMap<String, Breed>,
    kind: String,
    breed: String,
    texture: String,
    female: bool,
    juvenile: bool,
    fixed_juvenile_sex: Option<bool>,
    stage: Option<maturity::Stage>,
    min_age_for_baby: Option<i32>,
    min_age: i32,
    geriatric_age: i32,
    trailer_base_size: f32,
    size_days: Option<i32>,
    pregnancy_interval: i32,
    min_enclosure: u64,
    weight_range: Option<(f32, f32)>,
    carried_definition: Option<nec_game::inventory::CarriedAnimalDefinition>,
    wild: bool,
    can_be_milked: bool,
    min_milk: f32,
    milk: f32,
    wool: f32,
    eggs: Option<EggLayer>,
    mate: Option<String>,
    founder_roster: Option<poultry_genetics::Roster>,
    pregnant_period: Option<i32>,
    litter_size: LitterSize,
    weight: f32,
    young: Option<String>,
    dung: Option<String>,
    dung_chance: f32,
    attack_back: bool,
    hutch_hours: (u8, u8),
    stress_above_ground: bool,
    stress_under_rain: bool,
    rivalry: rivalry::Rivalry,
    attack_if_stressed: bool,
    can_thump: bool,
    attack_dist: f32,
    attack_damage: f32,
    knockdown: bool,
    laceration: bool,
    sit_randomly: bool,
    idle_animations: u8,
    sitting_animations: u8,
    happy_animations: u8,
    wander_mul: f32,
    pub(super) hunger_trigger: f32,
    hunger_boost: f32,
    pub(super) thirst_boost: f32,
    pub(super) eat_distance: f32,
    eat_grass: bool,
    trough_food: Vec<String>,
    breed_milk: Option<String>,
    can_be_skeleton: bool,
    eat_from_mother: bool,
    can_lead: bool,
    need_mom: bool,
    hunger_multiplier: f32,
    thirst_multiplier: f32,
    health_loss_multiplier: f32,
    wild_flee_timer: f32,
    butchery: butchery::Definition,
    blood_limits: Option<[f32; 4]>,
    trapping: Option<trapping::SpeciesData>,
}

#[derive(Clone)]
struct Spawn {
    key: String,
    kind: String,
    at: At,
    radius: i32,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
enum Place {
    Ground,
    Hutch(At),
    Trailer(i32),
    Item(i32),
    Hook(At),
    CarcassItem(i32),
    Dead,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub(super) struct Record {
    // IsoAnimal.invincible belongs to the active instance. Neither its
    // saved body nor AnimalPacket carries the debug toggle.
    #[serde(skip)]
    invincible: bool,
    // BaseAnimalBehavior.forcedOutsideHutch belongs to the current AI,
    // unlike the saved resident, roost and egg state.
    #[serde(skip)]
    forced_hutch: Option<(At, f64)>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    breed: Option<String>,
    id: i32,
    spawn: String,
    kind: String,
    position: [f32; 3],
    origin: At,
    wander: i32,
    direction: u8,
    place: Place,
    #[serde(default)]
    hutch_slot: Option<u8>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    nesting: Option<eggs::Nesting>,
    #[serde(default)]
    genome: Vec<Vec<u8>>,
    name: String,
    health: f32,
    pub(super) hunger: f32,
    pub(super) thirst: f32,
    stress: f32,
    #[serde(default)]
    pet_timer: f32,
    born: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    female: Option<bool>,
    #[serde(default)]
    initial_age_days: u8,
    #[serde(default)]
    domesticated: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    age_bonus: Option<maturity::AgeBonus>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    unloaded_hour: Option<u8>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pen_left_hour: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    shelter_unloaded_at: Option<f64>,
    #[serde(default)]
    promoted: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    body_size: Option<f32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    size_day: Option<i32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    body_weight: Option<f32>,
    updated: f64,
    #[serde(default)]
    next_dung: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pen_midnight: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    lactation: Option<dairy::Lactation>,
    milk: f32,
    wool: f32,
    eggs: i32,
    #[serde(default)]
    egg_day: Option<i64>,
    #[serde(default)]
    fertility: Option<Fertility>,
    // Stock saves the fertility timer even when disabled. Inactive
    // pregnancy time only survives while the animal remains in memory.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    inactive_fertility: Option<Box<Fertility>>,
    #[serde(skip)]
    inactive_pregnancy: Option<Box<Pregnancy>>,
    yield_at: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pregnant_until: Option<f64>,
    #[serde(default)]
    pregnancy: Option<Pregnancy>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    next_pregnancy: Option<f64>,
    #[serde(default)]
    mother: Option<i32>,
    tied: Option<(i32, i32)>,
    // Legacy, generated and cheat tethers did not spend a physical rope.
    #[serde(default)]
    tether_paid: bool,
    // Staff-set relationships follow the keeper, never a recycled online id.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    keeper_acceptance: BTreeMap<String, f32>,
    // Stock's generated post is a plain tile, not a special attachment
    // object. It cannot be resolved when the animal loads again.
    #[serde(skip)]
    story_stake: bool,
    // IsoAnimal.shouldBeSkeleton survives until setAnimalBodyData is called.
    // It does not kill the animal or change the appearance of a live peer.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    editor_skeleton: bool,
    #[serde(default)]
    carcass: Option<butchery::Carcass>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    trapped: Option<trapping::CaughtBody>,
}

impl Record {
    fn newborn(id: i16, kind: String, at: At, age: f64) -> Self {
        Self {
            invincible: false,
            forced_hutch: None,
            id: i32::from(id),
            spawn: String::new(),
            kind,
            position: [at.0 as f32 + 0.5, at.1 as f32 + 0.5, at.2 as f32],
            origin: at,
            wander: 8,
            direction: 0,
            place: Place::Ground,
            hutch_slot: None,
            nesting: None,
            genome: Vec::new(),
            name: String::new(),
            health: 1.0,
            hunger: 0.1,
            thirst: 0.1,
            stress: 0.1,
            pet_timer: 0.0,
            born: age,
            female: None,
            initial_age_days: 0,
            domesticated: false,
            age_bonus: None,
            unloaded_hour: None,
            pen_left_hour: None,
            shelter_unloaded_at: None,
            promoted: false,
            body_size: None,
            size_day: None,
            body_weight: None,
            breed: None,
            updated: age,
            next_dung: age + 24.0,
            pen_midnight: None,
            lactation: None,
            milk: 0.0,
            wool: 0.0,
            eggs: 0,
            egg_day: Some(0),
            fertility: None,
            inactive_fertility: None,
            inactive_pregnancy: None,
            yield_at: age + 24.0,
            pregnant_until: None,
            pregnancy: None,
            next_pregnancy: None,
            mother: None,
            tied: None,
            tether_paid: false,
            keeper_acceptance: BTreeMap::new(),
            story_stake: false,
            editor_skeleton: false,
            carcass: None,
            trapped: None,
        }
    }

    pub(super) fn at(&self) -> At {
        (
            self.position[0].floor() as i32,
            self.position[1].floor() as i32,
            self.position[2].floor() as i32,
        )
    }

    fn ground_reward(&self, corpse: i16) -> StoreWrite {
        let reward = match self.kind.as_str() {
            "hen" | "chick" | "cockerel" => "Base.ChickenWhole",
            "ewe" | "ram" | "lamb" => "Base.MuttonChop",
            "cow" | "bull" | "cowcalf" => "Base.Steak",
            "sow" | "boar" | "piglet" => "Base.PorkChop",
            "turkeyhen" | "gobblers" | "turkeypoult" => "Base.TurkeyWhole",
            _ => "Base.Venison",
        };
        StoreWrite::put(
            Key::Meta(butchery::reward_key(corpse)),
            reward.as_bytes().to_vec(),
        )
    }

    fn write(&self) -> Result<StoreWrite, &'static str> {
        Ok(StoreWrite::put(
            Key::Meta(format!("{PREFIX}{}", self.id)),
            if self.story_stake {
                let mut saved = self.clone();
                saved.tied = None;
                serde_json::to_vec(&saved)
            } else {
                serde_json::to_vec(self)
            }.map_err(|_| "invalid animal record")?,
        ))
    }

    fn breed<'a>(&'a self, species: &'a Species) -> &'a str {
        self.trapped.as_ref().map(|t| t.breed.as_str())
            .or(self.breed.as_deref()).unwrap_or(&species.breed)
    }

    fn roster<'a>(&self, species: &'a Species) -> Option<&'a poultry_genetics::Roster> {
        species.breeds.get(self.breed(species)).and_then(|b| b.roster.as_ref())
            .or(species.founder_roster.as_ref())
    }

    fn corpse_textures<'a>(&self, species: &'a Species) -> &'a animal::CorpseTextures {
        static EMPTY: std::sync::LazyLock<animal::CorpseTextures> = std::sync::LazyLock::new(Default::default);
        species.breeds.get(self.breed(species)).map_or(&EMPTY, |b| &b.corpse)
    }

    fn skin<'a>(&self, species: &'a Species) -> &'a str {
        let textures = species.breeds.get(self.breed(species))
            .map_or(species.texture.as_str(), |b| b.texture.as_str());
        textures.split(',').next().unwrap_or_default().trim()
    }

    fn parts<'a>(&self, species: &'a Species) -> &'a butchery::Definition {
        species.breeds.get(self.breed(species)).map_or(&species.butchery, |b| &b.parts)
    }

    fn weight(&self, species: &Species) -> f32 {
        self.trapped.as_ref().map_or(self.body_weight.unwrap_or(species.weight), |trapped| trapped.weight)
    }

    #[cfg(test)]
    fn view<'a>(
        &'a self,
        id: i16,
        species: &'a Species,
        location: Location,
        age: f64,
        moving: bool,
    ) -> Animal<'a> {
        self.view_at(id, species, location, age, moving, super::health::WorldStart::DEFAULT)
    }

    fn view_at<'a>(
        &'a self,
        id: i16,
        species: &'a Species,
        location: Location,
        age: f64,
        moving: bool,
        start: super::health::WorldStart,
    ) -> Animal<'a> {
        Animal {
            online_id: id,
            acceptance: None,
            durable_id: self.id,
            kind: &species.kind,
            breed: self.breed(species),
            name: &self.name,
            female: self.is_female(species),
            wild: self.is_wild(species),
            position: self.position,
            direction: self.direction,
            moving,
            sitting: false,
            eating: false,
            age_days: self.age_days(age),
            age_hours: self.age_hours(age),
            weight: self.weight(species),
            size: self.size(species),
            hungry: self.hunger,
            thirsty: self.thirst,
            stress: self.stress,
            pet_timer: self.pet_timer,
            health: self.health,
            wool: (species.wool > 0.0).then_some(self.wool),
            producing_milk: self.producing_milk(species),
            milk: self.milk,
            milk_removed: self.lactation.map_or(0, |state| i32::from(state.removed)),
            last_milk_millis: self.lactation.map_or(0, |state| Game::calendar_ms_from(state.last, start)),
            max_milk: self.lactation.map_or(if self.milk > 0. { species.milk } else { 0. }, |state| state.capacity),
            show_milk_capacity: false,
            eggs: species.eggs.as_ref().map(|_| self.eggs),
            pregnant_days: self.pregnancy.as_ref().map(|state| state.elapsed_days),
            mother_id: self.mother,
            mother_online_id: None,
            fertilized_hours: self.fertility.as_ref().map(|state| state.elapsed_hours),
            inactive_fertility_hours: self.inactive_fertility.as_ref().map_or(0, |f| f.elapsed_hours),
            show_breeding: true,
            sire_hours: None,
            item_id: match self.place {
                Place::Item(id) => id,
                _ => -1,
            },
            world_millis: (age * 3_600_000.0) as i64,
            location,
            tied: self.tied,
            migration: self.migration().unwrap_or(if species.wild && !vermin::rat(&self.kind) { "deer" } else { "" }),
            genome: &self.genome,
        }
    }
}

#[derive(Clone, Deserialize, Serialize)]
struct Track {
    #[serde(default)]
    kind: TraceKind,
    #[serde(default)]
    item: Option<i32>,
    at: At,
    direction: u8,
    animal: String,
    age: f64,
    #[serde(default)]
    revealed: bool,
    #[serde(default)]
    stock_direction: bool,
}

impl Track {
    fn footprint(&self) -> impl Iterator<Item = At> {
        // Stock uses the same long Y strip for all four cardinal directions.
        let (dx, dy) = match self.direction {
            1 | 3 => (4, 2),
            5 | 7 => (2, 4),
            _ => (1, 5),
        };
        let (x, y, _) = self.at;
        (x - dx..=x + dx).flat_map(move |a| (y - dy..=y + dy).map(move |b| (a, b, 0)))
    }

    fn encode(&self, out: &mut Vec<u8>, start: super::health::WorldStart) {
        put_utf(out, &self.animal);
        put_utf(out, self.kind.name());
        put_i32(out, self.at.0);
        put_i32(out, self.at.1);
        out.push(u8::from(self.kind == TraceKind::Footstep));
        if self.kind == TraceKind::Footstep {
            put_i32(out, i32::from(self.direction));
        }
        put_i64(out, Game::calendar_ms_from(self.age, start));
        out.push(u8::from(self.revealed));
    }
}

struct Footstep {
    walking: tracks::Walking,
    chance_to_find: f32,
    minimum_skill: u8,
    sprites: [String; 8],
}

impl Footstep {
    fn load(media: &Path) -> Option<Self> {
        let file = std::fs::read_to_string(
            media.join("lua/shared/Definitions/animal/AnimalTracksDefinitions.lua"),
        )
        .ok()?;
        let field = |key: &str| {
            file.lines().find_map(|line| {
                let (name, value) = line.trim().split_once('=')?;
                (name.trim() == key).then(|| {
                    value
                        .split("--")
                        .next()
                        .unwrap_or(value)
                        .trim()
                        .trim_end_matches(';')
                })
            })
        };
        let foot = "AnimalTracksDefinitions.trackType[\"footstep\"]";
        let deer = "AnimalTracksDefinitions.animallist[\"deer\"]";
        let chance = |path| {
            field(&format!("{path}.chanceToFindTrack"))?
                .parse::<f32>()
                .ok()
        };
        let parts: HashMap<_, _> = field(&format!("{foot}.sprites"))?
            .trim_matches(['{', '}'])
            .split(',')
            .filter_map(|entry| {
                entry
                    .split_once('=')
                    .map(|(key, value)| (key.trim(), value.trim().trim_matches('"')))
            })
            .collect();
        let directions = ["N", "NW", "W", "SW", "S", "SE", "E", "NE"];
        let sprites = directions
            .map(|direction| parts.get(direction).copied().unwrap_or_default().to_owned());
        if sprites.iter().any(String::is_empty) {
            return None;
        }
        Some(Self {
            walking: tracks::Walking::load(&field)?,
            chance_to_find: chance(foot)? + chance(deer)?,
            minimum_skill: field(&format!("{foot}.minskill"))?.parse().ok()?,
            sprites,
        })
    }

    fn discovery_odds(&self, level: u8, distance: f32) -> u32 {
        Self::odds(self.chance_to_find, level, distance)
    }

    fn odds(total: f32, level: u8, distance: f32) -> u32 {
        let chance = total * 0.7 / (f32::from(level) + 1.0);
        // The stock branch reuses the normalized distance for its close-range bonus.
        if distance < 20.0 {
            (chance / ((20.0 - distance) / 20.0 + 2.0) / 20.0).max(1.0) as u32
        } else {
            chance.max(1.0) as u32
        }
    }
}

fn animal_random_range(rng: &mut Rng, min: f32, max: f32) -> f32 {
    min + (max - min) * rng.below(1 << 16) as f32 / (1 << 16) as f32
}

pub struct AnimalRules {
    age_rate: u32,
    track_chance: u8,
    path_chance: u8,
    stats: f32,
    meta_stats: f32,
    tick_seasons: bool,
    sound_attracts: bool,
    meta_predator: bool,
}

impl Default for AnimalRules {
    fn default() -> Self {
        Self {
            age_rate: 1,
            track_chance: 4,
            path_chance: 4,
            stats: 1.0,
            meta_stats: 1.0,
            tick_seasons: true,
            sound_attracts: true,
            meta_predator: false,
        }
    }
}

impl AnimalRules {
    pub fn overlay(mut self, lua: &str) -> Self {
        self.apply(nec_game::population::sandbox_options(lua));
        self
    }

    fn apply<'a>(&mut self, values: impl Iterator<Item = (&'a str, &'a str)>) {
        for (key, value) in values {
            match key {
                "AnimalAgeModifier" => {
                    self.age_rate = match value {
                        "1" => 90,
                        "2" => 10,
                        "3" => 5,
                        "4" | "5" | "6" => 1,
                        _ => self.age_rate,
                    }
                }
                "AnimalPathChance" => {
                    self.path_chance = value.parse().unwrap_or(self.path_chance).clamp(1, 6)
                }
                "AnimalTrackChance" => {
                    self.track_chance = value.parse().unwrap_or(self.track_chance).clamp(1, 6)
                }
                "AnimalStatsModifier" => self.stats = needs::modifier(value),
                "AnimalMetaStatsModifier" => self.meta_stats = needs::modifier(value),
                "AnimalMetaPredator" => self.meta_predator = value == "true",
                "AnimalMatingSeason" => self.tick_seasons = value == "true",
                "AnimalSoundAttractZombies" => self.sound_attracts = value == "true",
                _ => {}
            }
        }
    }
}

impl Game {
    pub(super) fn apply_animal_options(&mut self, options: &std::collections::BTreeMap<String, String>) {
        self.animals.rules.apply(options.iter().map(|(k, v)| (k.as_str(), v.as_str())));
    }
}

#[derive(Clone, Copy)]
struct WildInjury {
    attacker: i16,
    started: f64,
    remaining: f64,
    sampled: f64,
}

impl WildInjury {
    fn new(attacker: i16, age: f64, maximum: f32, aiming: u8, roll: f32) -> Self {
        let ticks = maximum * (0.5 + 0.5 * roll) / (1. + f32::from(aiming) / 10.);
        Self { attacker, started: age, remaining: f64::from(ticks), sampled: age }
    }
}

impl Game {
    fn start_wild_injury(&mut self, id: i16, attacker: i16) {
        let record = &self.animals.records[&id];
        let Some(species) = self.animals.species.get(&record.kind) else { return };
        if !record.is_wild(species) || species.attack_back {
            return;
        }
        let aiming = self.bodies.get(&attacker).map_or(0, |body| {
            let xp = body.condition.other_skill_xp.get("Aiming").copied().unwrap_or_default();
            nec_proto::health::perk_level(xp, false)
        });
        let roll = self.craft_wear_rng.below(65536) as f32 / 65536.;
        let injury = WildInjury::new(attacker, self.world_age, species.wild_flee_timer, aiming, roll);
        self.animals.wild_injuries.insert(id, injury);
    }

    fn tick_wild_injuries(&mut self) {
        if self.animals.wild_injuries.is_empty() {
            return;
        }
        let age = self.world_age;
        let mut wounds = std::mem::take(&mut self.animals.wild_injuries);
        let mut marks = Vec::new();
        wounds.retain(|&id, wound| {
            let Some(record) = self.animals.records.get(&id) else { return false };
            if record.place != Place::Ground || record.health <= 0.
                || !self.animals.species.get(&record.kind).is_some_and(|s| record.is_wild(s))
                || !self.positions.contains_key(&wound.attacker)
                || age - wound.started > 1100. / 3600.
            {
                return false;
            }
            if age <= wound.sampled {
                return true;
            }
            let ticks = (age - wound.sampled) * 120. * self.sandbox.minutes_per_day();
            wound.sampled = age;
            wound.remaining -= ticks;
            if self.craft_wear_rng.below(5) == 0 {
                let (x, y, z) = record.at();
                for i in 0..3 {
                    if i == 0 || self.craft_wear_rng.below(2) == 0 {
                        let mut jitter = || self.craft_wear_rng.below(1600) as f32 / 1000. - 0.8;
                        marks.push(([x as f32 + jitter(), y as f32 + jitter(), z as f32],
                            self.craft_wear_rng.below(20) as u8, None));
                    }
                }
            }
            wound.remaining > 0. || self.kill_animal(id, wound.attacker).is_err()
        });
        self.animals.wild_injuries = wounds;
        if !marks.is_empty() {
            self.add_typed_floor_blood(marks.into_iter());
        }
    }
}

#[derive(Default)]
pub(super) struct Animals {
    hook_users: HashMap<At, i16>,
    display_names: HashMap<String, String>,
    records: BTreeMap<i16, Record>,
    burning_since: HashMap<i16, f64>,
    wild_injuries: HashMap<i16, WildInjury>,
    next_fire_check: f64,
    needs: HashMap<i32, needs::Needs>,
    idle: HashMap<i16, idle::Idle>,
    nursing: HashMap<i16, nursing::Visit>,
    pasture: grazing::Pasture,
    live_resistance: HashMap<i32, Option<f32>>,
    species: HashMap<String, Species>,
    vermin: Vec<vermin::Zone>,
    acceptance: HashMap<(i16,i16),f32>,
    flights: HashMap<i16, vermin::Flight>,
    pub(super) player_motion_ms: HashMap<i16, u64>,
    next_flight_step: u64,
    next_flight_check: u64,
    ranches: HashMap<(i32, i32), Vec<ranch::Ranch>>,
    pending_ranch_bodies: std::collections::BTreeSet<i16>,
    migration: HashMap<(i32,i32), Vec<migration::Group>>,
    paths: migration::generated::Generator,
    spawns: HashMap<(i32, i32), Vec<Spawn>>,
    founder_spawns: HashMap<String, String>,
    spawned: HashSet<String>,
    known: HashMap<i16, HashSet<i16>>,
    loaded_residents: HashSet<i16>,
    pending_vehicle_deaths: Vec<(u64, i16, Vec<u8>)>,
    view: HashMap<i16, AnimalView>,
    leads: HashMap<i16, i16>,
    follow: HashMap<i16, leading::Follow>,
    last_attack: HashMap<i16, u64>,
    pens: HashMap<u64, pens::Pen>,
    attacking: Option<i16>,
    rival_wait: HashMap<i16, u64>,
    rival_approach: HashMap<i16, (i16, Option<u64>)>,
    pursuing: HashMap<i16, i16>,
    player_cooldown: HashMap<i16, f64>,
    tracks: Vec<Track>,
    footstep: Option<Footstep>,
    last_track_search: HashMap<i16, u64>,
    next: i16,
    last_update: f64,
    simulation_wait_since: Option<u64>,
    next_relevance: u64,
    next_trailer_refresh: u64,
    trailer_arrivals: HashMap<(i16, i16), (i32, u64)>,
    next_floor_incubation: u64,
    trailer_egg_hour: Option<i64>,
    next_held_stress: u64,
    proximity_sample: Option<(u64, f64)>,
    running_stress: HashMap<i16, f32>,
    rules: AnimalRules,
}

struct AnimalChange {
    id: i16,
    record: Record,
    resistance: Option<(Option<f32>, needs::Needs)>,
    hutch_observers: Option<Vec<i16>>,
}

// Keep the original iteration order. A later animal may depend on the
// previous animal's committed position, milk, or access to a feeding site.
struct AnimalPass {
    now: u64,
    age: f64,
    speed: needs::Speed,
    attempted: HashSet<i16>,
    remaining: std::vec::IntoIter<(i16, Record)>,
    released: HashSet<At>,
    encounters: Vec<(i16, At)>,
    nursing: Vec<(i16, i16, bool)>,
}

pub(super) struct PendingAnimal {
    pass: AnimalPass,
    change: AnimalChange,
    idle: idle::Idle,
    result: nec_persist::CommitResult,
}

struct AnimalView {
    width: u8,
    center: Option<(i32, i32)>,
    streamed: HashSet<(i32, i32)>,
}

impl Default for AnimalView {
    fn default() -> Self {
        Self {
            width: 19,
            center: None,
            streamed: HashSet::new(),
        }
    }
}

pub(super) fn cell_active(
    loaded: &std::collections::HashSet<(i32, i32)>,
    positions: &std::collections::HashMap<i16, (f32, f32, f32)>,
    widths: &std::collections::BTreeMap<i16, u8>,
    sx: i32,
    sy: i32,
) -> bool {
    let (cx, cy) = (sx.div_euclid(64), sy.div_euclid(64));
    loaded.contains(&(cx, cy)) || positions.iter().any(|(actor, &(x, y, _))| {
        let dist = preload_distance(widths, *actor);
        server_cell_span(x, dist).contains(&cx) && server_cell_span(y, dist).contains(&cy)
    })
}

fn preload_distance(widths: &std::collections::BTreeMap<i16, u8>, actor: i16) -> f32 {
    f32::from(widths.get(&actor).copied().unwrap_or(21) / 2) * 8.0
}

fn server_cell_span(position: f32, radius: f32) -> std::ops::RangeInclusive<i32> {
    ((position - radius) / 64.0).floor() as i32..=((position + radius) / 64.0).floor() as i32
}

impl Animals {
    fn simulation_due(&mut self, age: f64, now: u64, writer_busy: impl FnOnce() -> bool) -> bool {
        // A periodic husbandry pass commits its results before publication.
        // Let an active writer finish while the server keeps receiving.
        // Retain the full elapsed age and bound the wait even under heavy I/O.
        const UPDATE_HOURS: f64 = 0.025;
        if age - self.last_update < UPDATE_HOURS {
            self.simulation_wait_since = None;
            return false;
        }
        if writer_busy() && now.saturating_sub(*self.simulation_wait_since.get_or_insert(now)) < 500 {
            return false;
        }
        self.simulation_wait_since = None;
        true
    }

    fn full_name(&self, record: &Record, species: &Species) -> String {
        let tr = |key: &str| self.display_names.get(key).cloned().unwrap_or_else(|| key.to_owned());
        let mut name = if record.name.is_empty() {
            let breed = record.breed(species);
            let kind = tr(&format!("IGUI_AnimalType_{}", record.kind));
            if breed.is_empty() {
                kind
            } else {
                tr("IGUI_AnimalFullName")
                    .replace("%1", &tr(&format!("IGUI_Breed_{breed}")))
                    .replace("%2", &kind)
            }
        } else {
            record.name.clone()
        };
        if record.is_wild(species) {
            name.push_str(&format!(" ({})", tr("IGUI_Animal_Wild")));
        }
        name
    }
}

fn animal_chunk_at(x: i32, y: i32) -> (i32, i32) {
    (x.div_euclid(8), y.div_euclid(8))
}

fn chunk_in_animal_grid(center: (i32, i32), radius: u32, chunk: (i32, i32)) -> bool {
    center.0.abs_diff(chunk.0) <= radius && center.1.abs_diff(chunk.1) <= radius
}

fn key_number(line: &str, key: &str) -> Option<i32> {
    line.split_once(key)?
        .1
        .split([',', '}'])
        .next()?
        .trim()
        .parse()
        .ok()
}

fn populate_species(media: &Path) -> HashMap<String, Species> {
    let mut output = HashMap::new();
    let path = media.join("lua/shared/Definitions/animal");
    let part_definitions = butchery::Definitions::load(media);
    let genes = poultry_genetics::Definitions::load(&path);
    let groups = [
        (
            "ChickenDefinitions.lua",
            "chicken",
            "rhodeisland",
            "hen",
            "cockerel",
            "chick",
            false,
            2.0,
        ),
        (
            "CowDefinitions.lua",
            "cow",
            "holstein",
            "cow",
            "bull",
            "cowcalf",
            false,
            500.0,
        ),
        (
            "SheepDefinitions.lua",
            "sheep",
            "suffolk",
            "ewe",
            "ram",
            "lamb",
            false,
            65.0,
        ),
        (
            "PigDefinitions.lua",
            "pig",
            "landrace",
            "sow",
            "boar",
            "piglet",
            false,
            160.0,
        ),
        (
            "DeerDefinitions.lua",
            "deer",
            "whitetailed",
            "doe",
            "buck",
            "fawn",
            true,
            75.0,
        ),
        (
            "TurkeyDefinitions.lua",
            "turkey",
            "eastern",
            "turkeyhen",
            "gobblers",
            "turkeypoult",
            false,
            7.0,
        ),
        ("RabbitDefinitions.lua", "rabbit", "swamp", "rabdoe", "rabbuck", "rabkitten", false, 0.0),
        ("MouseDefinitions.lua", "mouse", "golden", "mousefemale", "mouse", "mousepups", false, 0.0),
        ("RatDefinitions.lua", "rat", "grey", "ratfemale", "rat", "ratbaby", true, 0.0),
        ("RaccoonDefinitions.lua", "raccoon", "grey", "raccoonsow", "raccoonboar", "raccoonkit", false, 0.0),
    ];
    for (file, group, preferred, female, male, young, wild, weight) in groups {
        let Ok(text) = std::fs::read_to_string(path.join(file)) else {
            continue;
        };
        let selected = if text.contains(&format!(".breeds[\"{preferred}\"].name")) {
            preferred.to_owned()
        } else {
            let pattern = format!("breeds[\"{group}\"].breeds[\"");
            let Some(breed) = text
                .lines()
                .filter_map(|line| line.split_once(&pattern))
                .find_map(|(_, tail)| tail.split_once("\"].name").map(|(name, _)| name.to_owned()))
            else {
                continue;
            };
            breed
        };
        for (kind, is_female) in [(female, true), (male, false), (young, true)] {
            if !text.contains(&format!("AnimalDefinitions.animals[\"{kind}\"] =")) {
                continue;
            }
            let get = |field: &str, prefix: &str| {
                text.lines().find_map(|line| {
                    let search = format!("{prefix}.{field} = ");
                    Some(
                        line.trim()
                            .strip_prefix(&search)?
                            .split("--")
                            .next()?
                            .trim()
                            .trim_end_matches(';')
                            .trim_matches('"')
                            .to_owned(),
                    )
                })
            };
            let prefix = format!("AnimalDefinitions.breeds[\"{group}\"].breeds[\"");
            let breeds = text.lines().filter_map(|line| {
                let (name, _) = line.trim().strip_prefix(&prefix)?.split_once("\"].name ")?;
                let key = format!("{prefix}{name}\"]");
                let field = if kind == young { "textureBaby" } else if is_female { "texture" } else { "textureMale" };
                let texture = get(field, &key).or_else(|| get("texture", &key))?;
                let roster = genes.as_ref().and_then(|definitions| {
                    if !matches!(group, "cow" | "sheep" | "pig" | "rabbit") { return None; }
                    definitions.trapped_roster(&text, group, name, kind).ok()
                });
                let sex = if kind == young { "Baby" } else if is_female { "Female" } else { "Male" };
                let corpse = animal::CorpseTextures {
                    icon: get(&format!("invIcon{sex}Dead"), &key).unwrap_or_default(),
                    rotten: get("rottenTexture", &key).unwrap_or_default(),
                    skeleton: get(&format!("invIcon{sex}Skel"), &key).unwrap_or_default(),
                };
                let milk_type = get("milkType", &key);
                let feathers = get("featherItem", &key)
                    .zip(get("maxFeather", &key).and_then(|n| n.parse().ok()))
                    .filter(|_| kind != young);
                Some((name.to_owned(), Breed { corpse, texture, roster, milk_type, feathers, parts: part_definitions.for_species(kind, name) }))
            }).collect();
            let texture = get(
                if kind == young {
                    "textureBaby"
                } else if is_female {
                    "texture"
                } else {
                    "textureMale"
                },
                &format!("AnimalDefinitions.breeds[\"{group}\"].breeds[\"{selected}\"]"),
            )
            .unwrap_or_default();
            let get_num = |field| {
                get(field, &format!("AnimalDefinitions.animals[\"{kind}\"]"))
                    .and_then(|number| authored_number(&number))
                    .unwrap_or(0.0)
            };
            let juvenile = kind == young;
            let prefix = format!("AnimalDefinitions.animals[\"{kind}\"]");
            let fixed_juvenile_sex = if !juvenile {
                None
            } else if get("female", &prefix).as_deref() == Some("true") {
                Some(true)
            } else if get("male", &prefix).as_deref() == Some("true") {
                Some(false)
            } else {
                None
            };
            let stage = juvenile
                .then(|| {
                    let stage = maturity::authored_stage(&text, group, female, male, young);
                    if stage.is_none() {
                        eprintln!("m8: {file} {kind} maturity disabled: invalid or missing stage");
                    }
                    stage
                })
                .flatten();
            let members = [female, male, young];
            let authored = |key: &str| maturity::animal_number(&text, kind, &members, key);
            let carried_definition = authored("minSize")
                .zip(authored("maxSize"))
                .filter(|&(min, max)| min > 0.0 && max >= min)
                .map(|(min_size, max_size)| {
                    let roster = format!("AnimalDefinitions.genome[\"{group}\"].genes");
                    let has_size_gene = get("genes", &prefix).as_deref() == Some(&roster)
                        && text.contains(&format!("{roster}[\"maxSize\"]"));
                    let size_gene_range = genes.as_ref()
                        .filter(|_| has_size_gene)
                        .and_then(poultry_genetics::Definitions::size_gene_range);
                    nec_game::inventory::CarriedAnimalDefinition {
                        base_encumbrance: authored("baseEncumbrance").unwrap_or(1.0),
                        min_size,
                        max_size,
                        juvenile,
                        size_gene_range,
                    }
                });
            let min_age_for_baby = (!juvenile)
                .then(|| maturity::mating_days(&text, kind, &members))
                .flatten();
            if !juvenile && min_age_for_baby.is_none() && weight > 0.0 {
                eprintln!(
                    "m8: {file} {kind} promoted mating disabled: invalid or missing minAgeForBaby"
                );
            }
            let pregnant_period = get_num("pregnantPeriod") as i32;
            let litter_size = get("babyNbr", &format!("AnimalDefinitions.animals[\"{kind}\"]"))
                .map(|range| {
                    LitterSize::parse(&range).unwrap_or_else(|| {
                        eprintln!("m8: invalid {file} babyNbr for {kind}: {range:?}");
                        LitterSize::default()
                    })
                })
                .unwrap_or_default();
            let eggs_per_day = get_num("eggsPerDay") as i32;
            let eggs = get("eggType", &format!("AnimalDefinitions.animals[\"{kind}\"]"))
                .filter(|_| eggs_per_day > 0)
                .map(|item| EggLayer {
                    item,
                    eggs_per_day,
                    laying_month: get_num("layEggPeriodStart") as i32,
                    hatch_hours: get_num("timeToHatch") as i32,
                    fertility_hours: get_num("fertilizedTimeMax") as i32,
                    child: get(
                        "babyType",
                        &format!("AnimalDefinitions.animals[\"{kind}\"]"),
                    ),
                });
            let mate = get("mate", &format!("AnimalDefinitions.animals[\"{kind}\"]"));
            let founder_roster = genes.as_ref().and_then(|genes| {
                if kind == young
                    || !matches!(
                        (group, selected.as_str()),
                        ("chicken", "rhodeisland") | ("turkey", "meleagris")
                    )
                {
                    return None;
                }
                match genes.roster(&text, group, &selected, kind) {
                    Ok(roster) => Some(roster),
                    Err(reason) => {
                        eprintln!("m8: {file} {kind} founder genome disabled: {reason}");
                        None
                    }
                }
            });
            let trapping = (weight == 0.0).then(|| {
                trapping::SpeciesData::read(&text, group, kind, young, min_age_for_baby, &authored, genes.as_ref())
            }).flatten();
            let weight = trapping.as_ref().map_or_else(
                || if juvenile { weight * 0.25 } else { weight },
                |data| data.average_weight(),
            );
            output.insert(
                kind.to_owned(),
                Species {
                    kind: kind.to_owned(),
                    breeds,
                    breed: selected.clone(),
                    texture,
                    female: is_female,
                    juvenile,
                    fixed_juvenile_sex,
                    stage,
                    min_age_for_baby,
                    min_age: maturity::minimum_age(&text, kind, &members, group, young),
                    geriatric_age: authored("maxAgeGeriatric").unwrap_or_default() as i32,
                    trailer_base_size: maturity::animal_number(
                        &text,
                        kind,
                        &members,
                        "trailerBaseSize",
                    )
                    .filter(|value| *value > 0.0)
                    .unwrap_or(weight),
                    pregnancy_interval: authored("timeBeforeNextPregnancy").unwrap_or_default() as i32,
                    min_enclosure: authored("minEnclosureSize").unwrap_or_default() as u64,
                    weight_range: authored("minWeight").zip(authored("maxWeight"))
                        .filter(|(lo, hi)| *lo > 0. && hi >= lo),
                    size_days: maturity::size_days(&text, group, kind),
                    carried_definition,
                    wild,
                    can_be_milked: maturity::animal_field(&text, kind, &members, "canBeMilked") == Some("true"),
                    min_milk: get_num("minMilk"),
                    milk: get_num("maxMilk"),
                    wool: maturity::animal_number(&text, kind, &members, "maxWool").unwrap_or_default(),
                    eggs,
                    mate,
                    founder_roster,
                    pregnant_period: (is_female && !wild && pregnant_period > 0)
                        .then_some(pregnant_period),
                    litter_size,
                    weight,
                    young: (kind == female).then_some(young.to_owned()),
                    dung: get("dung", &format!("AnimalDefinitions.animals[\"{kind}\"]"))
                        .filter(|name| name.starts_with("Dung_"))
                        .map(|name| format!("Base.{name}")),
                    dung_chance: authored("dungChancePerDay").unwrap_or(50.0).clamp(0.0, 100.0),
                    attack_back: get(
                        "attackBack",
                        &format!("AnimalDefinitions.animals[\"{kind}\"]"),
                    )
                    .as_deref()
                        == Some("true"),
                    hutch_hours: (
                        authored("enterHutchTime").unwrap_or_default() as u8,
                        authored("exitHutchTime").unwrap_or_default() as u8,
                    ),
                    stress_above_ground: maturity::animal_field(&text, kind, &members, "stressAboveGround") == Some("true"),
                    stress_under_rain: maturity::animal_field(&text, kind, &members, "stressUnderRain") == Some("true"),
                    rivalry: rivalry::Rivalry {
                        start: authored("matingPeriodStart").unwrap_or_default() as u8,
                        end: authored("matingPeriodEnd").unwrap_or_default() as u8,
                        disabled: maturity::animal_field(&text, kind, &members, "dontAttackOtherMale") == Some("true"),
                        timer: authored("attackTimer").unwrap_or(1500.),
                    },
                    attack_if_stressed: get(
                        "attackIfStressed",
                        &format!("AnimalDefinitions.animals[\"{kind}\"]"),
                    )
                    .as_deref()
                        == Some("true"),
                    can_thump: !wild
                        && get(
                            "canThump",
                            &format!("AnimalDefinitions.animals[\"{kind}\"]"),
                        )
                        .as_deref()
                            != Some("false"),
                    attack_dist: authored("attackDist").unwrap_or(1.0),
                    attack_damage: authored("baseDmg").unwrap_or(0.5),
                    knockdown: maturity::animal_field(&text, kind, &members, "knockdownAttack") == Some("true"),
                    laceration: maturity::animal_field(&text, kind, &members, "canDoLaceration") == Some("true"),
                    sit_randomly: maturity::animal_field(&text, kind, &members, "sitRandomly") == Some("true"),
                    idle_animations: maturity::animal_number(&text, kind, &members, "idleTypeNbr").unwrap_or_default() as u8,
                    sitting_animations: maturity::animal_number(&text, kind, &members, "sittingTypeNbr").unwrap_or_default() as u8,
                    happy_animations: maturity::animal_number(&text, kind, &members, "happyAnim").unwrap_or_default() as u8,
                    wander_mul: maturity::animal_number(&text, kind, &members, "wanderMul").unwrap_or(400.0),
                    hunger_trigger: authored("thirstHungerTrigger").unwrap_or(0.1),
                    eat_distance: authored("distToEat").unwrap_or(2.),
                    eat_grass: maturity::animal_field(&text, kind, &members, "eatGrass") == Some("true"),
                    trough_food: maturity::animal_field(&text, kind, &members, "eatTypeTrough")
                        .map(|v| v.trim_matches('"').split(',').map(|s| s.trim().to_owned()).collect())
                        .unwrap_or_default(),
                    can_be_skeleton: ["bodyModelSkel", "textureSkeleton"].iter().all(|field|
                        get(field, &format!("AnimalDefinitions.animals[\"{kind}\"]")).is_some()),
                    breed_milk: get(
                        "milkType",
                        &format!(r#"AnimalDefinitions.breeds["{group}"].breeds["{selected}"]"#),
                    ),
                    thirst_boost: authored("thirstBoost").filter(|v| *v > 0.0).unwrap_or(1.0),
                    hunger_boost: authored("hungerBoost").filter(|v| *v > 0.0).unwrap_or(1.0),
                    can_lead: maturity::animal_field(&text, kind, &members, "canBeAttached") == Some("true"),
                    need_mom: maturity::animal_field(&text, kind, &members, "needMom") != Some("false"),
                    eat_from_mother: maturity::animal_field(&text, kind, &members, "eatFromMother") == Some("true"),
                    hunger_multiplier: maturity::animal_number(&text, kind, &members, "hungerMultiplier").unwrap_or(0.0),
                    thirst_multiplier: maturity::animal_number(&text, kind, &members, "thirstMultiplier").unwrap_or(0.0),
                    wild_flee_timer: get_num("wildFleeTimeUntilDeadTimer"),
                    health_loss_multiplier: maturity::animal_number(&text, kind, &members, "healthLossMultiplier")
                        .filter(|value| value.is_finite() && *value >= 0.0).unwrap_or(0.05),
                    butchery: part_definitions.for_species(kind, &selected),
                    blood_limits: authored("minWeight").zip(authored("maxWeight"))
                        .zip(authored("minBlood").zip(authored("maxBlood")))
                        .map(|((lo, hi), (min, max))| [lo, hi, min, max]),
                    trapping,
                },
            );
        }
    }
    output
}

fn zone_polygon(line: &str) -> Option<Vec<(i32, i32)>> {
    let points = line.split_once("points = {")?.1.split_once('}')?.0;
    let mut values = points.split(',').map(|s| s.trim().parse::<i32>().ok());
    let mut polygon = Vec::new();
    while let Some(x) = values.next() {
        polygon.push((x?, values.next()??));
    }
    (polygon.len() >= 3).then_some(polygon)
}

fn spawn_bounds(line: &str, ranch: bool) -> Option<(i32, i32, i32, i32)> {
    if ranch && line.contains("geometry = \"polygon\"") {
        // IsoMetaGrid.registerGeometryZone now computes bounds without
        // a stroke width. RandomizedRanchBase designates the entire box.
        let points = zone_polygon(line)?;
        let (mut x, mut y) = points[0];
        let (mut right, mut bottom) = (x, y);
        for (px, py) in points {
            x = x.min(px);
            y = y.min(py);
            right = right.max(px);
            bottom = bottom.max(py);
        }
        return Some((x, y, right.checked_sub(x)?.checked_add(1)?, bottom.checked_sub(y)?.checked_add(1)?));
    }
    Some((
        key_number(line, " x = ")?,
        key_number(line, " y = ")?,
        key_number(line, "width = ")?,
        key_number(line, "height = ")?,
    ))
}

fn zone_spawns(media: &Path, maps: &str, vermin: &mut Vec<vermin::Zone>, ranches: &mut HashMap<(i32, i32), Vec<ranch::Ranch>>) -> HashMap<(i32, i32), Vec<Spawn>> {
    let definitions = ranch::Definitions::load(media);
    let mut result: HashMap<(i32, i32), Vec<Spawn>> = HashMap::new();
    for map in maps.split(';').map(str::trim) {
        let Ok(zones) = std::fs::read_to_string(media.join("maps").join(map).join("objects.lua"))
        else {
            continue;
        };
        for line in zones.lines() {
            if let Some(zone) = vermin::Zone::parse(line) { vermin.push(zone); }
            let ranch = line.contains("type = \"Ranch\"");
            let wild = line.contains("type = \"Forest\"");
            if !ranch && !wild {
                continue;
            }
            let Some((x, y, width, height)) = spawn_bounds(line, ranch) else {
                continue;
            };
            let key = format!("{map}:{x}:{y}:{width}:{height}");
            let hash = key
                .bytes()
                .fold(0_u32, |h, b| h.rotate_left(5) ^ u32::from(b));
            if wild && (width < 30 || height < 30 || hash % 23 != 0) {
                continue;
            }
            let name = line
                .split_once("name = \"")
                .and_then(|(_, tail)| tail.split_once('"'))
                .map_or("", |(name, _)| name);
            if ranch {
                if let Some(row) = ranch::Ranch::parse(&definitions, name, &key, (x, y, 0), width, height) {
                    let center = ((x + width / 2).div_euclid(8), (y + height / 2).div_euclid(8));
                    ranches.entry(center).or_default().push(row);
                }
            }
            // Keep the earlier pair keys for saved founder migration only.
            let kinds: &[&str] = if wild {
                &["doe", "buck"]
            } else if name.starts_with("chicken") {
                &["hen", "cockerel"]
            } else if name.starts_with("cow") {
                &["cow", "bull"]
            } else if name.starts_with("sheep") {
                &["ewe", "ram"]
            } else if name.starts_with("pig") {
                &["sow", "boar"]
            } else {
                continue;
            };
            for (offset, &kind) in kinds.iter().enumerate() {
                let at = (x + width / 2 + offset as i32 * 2, y + height / 2, 0);
                let bucket = (at.0.div_euclid(8), at.1.div_euclid(8));
                result.entry(bucket).or_default().push(Spawn {
                    key: format!("{key}:{kind}"),
                    kind: kind.to_owned(),
                    at,
                    radius: (width.min(height) / 2).clamp(5, 25),
                });
            }
        }
    }
    result
}

impl Game {
    /// Apply a prepared animal impact once. The caller must supply the
    /// resistance allele selected for this animal at the time of impact.
    pub(super) fn commit_projectile_animal_damage(
        &mut self, durable_id: i32, item_id: i32, attacker: i16,
        hit: f32, resistance: Option<f32>, time_multiplier: f32, ultra_speed_exempt: bool,
    ) -> Result<(), &'static str> {
        let marker = Key::Meta(format!("throw:animal-injury:{item_id}:{durable_id}"));
        if self.inventory.store().get(&marker).is_some() { return Ok(()); }
        let (id, mut animal) = self.animals.records.iter().find(|(_, record)| record.id == durable_id)
            .map(|(&id, record)| (id, record.clone())).ok_or("animal victim unavailable")?;
        if !matches!(animal.place, Place::Ground) || animal.health <= 0.0 { return Err("animal victim no longer available"); }
        let species = self.animals.species.get(&animal.kind).ok_or("animal species unavailable")?;
        let damage = nec_game::thrown::animal_explosion_health_loss(hit, species.health_loss_multiplier, resistance, time_multiplier, ultra_speed_exempt);
        if !damage.is_finite() || damage < 0.0 { return Err("invalid animal explosion damage"); }
        let writes = vec![StoreWrite::put(marker, vec![1])];
        if animal.invincible {
            // A retry after the toggle changes must not replay this impact.
            self.inventory.apply_item_edits(&[], writes).map_err(|_| "saving protected animal impact")?;
        } else if damage >= animal.health {
            self.kill_animal_with_records(id, attacker, None, writes)?;
        } else {
            animal.health -= damage;
            animal.stress = (animal.stress + 0.2).min(1.0);
            self.commit_animal(id, animal, &[], writes)?;
            self.emit_animal_alert(id, attacker);
            self.publish_animal(id, true);
            self.animal_defends(id, attacker);
        }
        Ok(())
    }
    /// Stable identities of living ground animals in explosion squares at the
    /// impact instant; the caller commits this with the projectile transition.
    pub(super) fn projectile_animal_victims(&self, squares: &[(nec_game::thrown::BlastMode, nec_game::thrown::BlastSquare)]) -> Result<Vec<(i32, Option<f32>)>, &'static str> {
        let mut victims: Vec<_> = self.animals.records.values()
            .filter(|record| matches!(record.place, Place::Ground) && record.health > 0.0)
            .filter(|record| squares.iter().any(|(mode, square)| *mode == nec_game::thrown::BlastMode::Explosion && square.at == record.at()))
            .map(|record| Ok((record.id, match self.animals.live_resistance.get(&record.id) {
                Some(value) => *value,
                None => Self::select_animal_resistance(record)?,
            }))).collect::<Result<Vec<_>, &'static str>>()?;
        victims.sort_by_key(|victim| victim.0);
        Ok(victims)
    }

    pub(super) fn animal_list(&self) -> String {
        use std::fmt::Write;
        let mut result = String::from("Server animals list:\n");
        let known: std::collections::BTreeSet<_> = self.animals.known.values().flatten().collect();
        for id in known {
            let Some(record) = self.animals.records.get(id) else { continue };
            let Some(species) = self.animals.species.get(&record.kind) else { continue };
            let breed = record.breed(species);
            let place = if matches!(record.place, Place::Hutch(_)) { "hutch" } else { "world" };
            writeln!(result, "* {id} {} {breed} {place}", species.kind).unwrap();
        }
        result
    }

    pub(super) fn animal_statistics(&self) -> (usize, usize) {
        let objects = self.sensor_animal_positions().filter(|[x, y, _]| {
            self.loaded_server_cells.contains(&(
                (x.floor() as i32).div_euclid(64), (y.floor() as i32).div_euclid(64),
            ))
        }).count();
        let instances = self.animals.known.values().flatten().collect::<HashSet<_>>().len();
        (objects, instances)
    }

    pub(super) fn sensor_animal_positions(&self) -> impl Iterator<Item = [f32; 3]> + '_ {
        self.animals.records.values().filter(|record| matches!(record.place, Place::Ground) && record.health > 0.0).map(|record| record.position)
    }
    /// Persisted expression survives both a world reload and inventory transfer.
    fn restored_animal_resistance(record: &Record) -> Result<Option<f32>, &'static str> {
        for bytes in &record.genome {
            let mut reader = nec_proto::Reader::new(bytes);
            let gene = nec_proto::animal::AnimalGene::read(&mut reader).map_err(|_| "invalid animal genome")?;
            reader.finish().map_err(|_| "invalid animal genome tail")?;
            if gene.name.eq_ignore_ascii_case("resistance") {
                return Ok(Some(gene.expressed().value));
            }
        }
        Ok(None)
    }
    fn select_animal_resistance(record: &Record) -> Result<Option<f32>, &'static str> {
        for bytes in &record.genome {
            let mut reader = nec_proto::Reader::new(bytes);
            let gene = nec_proto::animal::AnimalGene::read(&mut reader).map_err(|_| "invalid animal genome")?;
            reader.finish().map_err(|_| "invalid animal genome tail")?;
            if gene.name.eq_ignore_ascii_case("resistance") {
                let mut rng = nec_game::loot::Rng::new(record.id as u32 as u64 ^ (gene.id as u32 as u64).rotate_left(19));
                return Ok(Some(gene.alleles[poultry_genetics::select_live_allele(&gene, &mut rng)].value));
            }
        }
        Ok(None)
    }
    pub(super) fn projectile_animal_resistance(&self, durable_id: i32) -> Result<Option<f32>, &'static str> {
        let record = self.animals.records.values().find(|record| record.id == durable_id).ok_or("animal victim unavailable")?;
        match self.animals.live_resistance.get(&durable_id) {
            Some(value) => Ok(*value),
            None => Self::select_animal_resistance(record),
        }
    }
    pub(super) fn reload_animal_definitions(&mut self, media: &Path) -> io::Result<()> {
        let species = populate_species(media);
        if !self.animals.species.keys().all(|kind| species.contains_key(kind)) {
            return Err(io::Error::other("animal definitions lost a loaded species"));
        }
        self.inventory.set_carried_animal_definitions(
            species.values().filter_map(|s| Some((s.kind.clone(), s.carried_definition?))),
        );
        self.animals.species = species;
        self.animals.footstep = Footstep::load(media);
        Ok(())
    }

    pub fn load_animals(
        &mut self,
        media: Option<&Path>,
        maps: &str,
        rules: AnimalRules,
    ) -> io::Result<()> {
        if let Some(media) = media {
            self.animals.species = populate_species(media);
            self.animals.display_names = nec_game::language::read(media, "IG_UI.json")
                .unwrap_or_default();
            self.animals.display_names.retain(|key, _| {
                key.starts_with("IGUI_AnimalType_") || key.starts_with("IGUI_Breed_")
                    || matches!(key.as_str(), "IGUI_AnimalFullName" | "IGUI_Animal_Wild" | "IGUI_Item_AnimalCorpse")
            });
            self.inventory.set_carried_animal_definitions(
                self.animals.species.values()
                    .filter_map(|species| Some((species.kind.clone(), species.carried_definition?))),
            );
            self.animals.vermin.clear();
            self.animals.ranches.clear();
            (self.animals.migration, self.animals.paths) =
                migration::load(media, maps, self.zombie_seed, self.map_seed())?;
            self.animals.spawns = zone_spawns(media, maps, &mut self.animals.vermin, &mut self.animals.ranches);
            self.animals.founder_spawns = self
                .animals
                .spawns
                .values()
                .flatten()
                .filter(|spawn| {
                    self.animals
                        .species
                        .get(&spawn.kind)
                        .is_some_and(|species| species.founder_roster.is_some()
                            || species.breeds.values().any(|b| b.roster.is_some()))
                })
                .map(|spawn| (spawn.key.clone(), spawn.kind.clone()))
                .collect();
            self.animals.spawns.retain(|_, rows| {
                rows.retain(|s| matches!(s.kind.as_str(), "doe" | "buck"));
                !rows.is_empty()
            });
            self.animals.footstep = Footstep::load(media);
        }
        self.load_pasture()?;
        self.load_pens()?;
        self.animals.rules = rules;
        self.animals.last_update = self.world_age;
        for (name, bytes) in self.inventory.store().meta_entries(PREFIX)? {
            let Ok(id) = name.trim_start_matches(PREFIX).parse() else {
                continue;
            };
            let mut record: Record = serde_json::from_slice(&bytes)?;
            let genes = needs::Needs::read(&record, true).map_err(io::Error::other)?;
            if let Some(species) = self.animals.species.get(&record.kind) {
                record.clamp_size(species, genes);
            }
            self.animals.needs.insert(record.id, genes);
            self.animals.live_resistance.insert(record.id, Self::restored_animal_resistance(&record).map_err(io::Error::other)?);
            record.migrate_pregnancy(self.animals.species.get(&record.kind), self.world_age);
            self.animals.next = self.animals.next.max(id);
            if record.pending_ranch_body() {
                self.animals.pending_ranch_bodies.insert(id);
            }
            if !record.spawn.is_empty() {
                self.animals.spawned.insert(record.spawn.clone());
            }
            self.animals.records.insert(id, record);
        }
        if let Some(bytes) = self
            .inventory
            .store()
            .meta(STATE)
            .and_then(|value| value.try_into().ok())
        {
            self.animals.next = self.animals.next.max(i16::from_be_bytes(bytes));
        }
        if let Some(bytes) = self.inventory.store().meta(TRACK) {
            self.animals.tracks = serde_json::from_slice(&bytes)?;
            let mut migrated = false;
            for track in &mut self.animals.tracks {
                if !track.stock_direction {
                    track.direction = match track.direction {
                        2 => 6,
                        6 => 2,
                        other => other,
                    };
                    track.stock_direction = true;
                    migrated = true;
                }
            }
            if migrated && !self.persist_animal_tracks(self.animals.tracks.clone()) {
                return Err(io::Error::other(
                    "could not migrate stored track directions",
                ));
            }
        }
        self.load_animal_fixtures()?;
        self.migrate_poultry_founders().map_err(io::Error::other)?;
        self.migrate_nest_eggs().map_err(io::Error::other)?;
        Ok(())
    }

    pub fn set_animal_view_width(&mut self, actor: i16, width: u8) {
        self.animals.view.entry(actor).or_default().width = width.clamp(1, 19);
        self.send_pens(actor);
    }

    /// A zero-CRC request needs a full baseline. Until it is sent, object
    /// indices from an earlier visit are invalid for this peer alone.
    pub(crate) fn begin_chunk_baseline(&mut self, actor: i16, wx: i32, wy: i32) {
        if let Some(view) = self.animals.view.get_mut(&actor) {
            view.streamed.remove(&(wx, wy));
        }
    }

    fn note_animal_chunk(&mut self, actor: i16, wx: i32, wy: i32) {
        let view = self.animals.view.entry(actor).or_default();
        if view.streamed.len() >= 1_024 {
            let center = view.center.unwrap_or((wx, wy));
            view.streamed
                .retain(|&chunk| chunk_in_animal_grid(center, 15, chunk));
        }
        view.streamed.insert((wx, wy));
    }

    pub(super) fn update_loaded_server_cells(&mut self) {
        let players: Vec<_> = self
            .positions
            .iter()
            .map(|(actor, &(x, y, _))| {
                let preload = preload_distance(&self.population_history.view_widths, *actor);
                let relevance = f32::from(self.player_relevant_range(*actor)) * 8.0;
                (x, y, preload, relevance)
            })
            .collect();
        let connecting = &self.population_history.connect_areas;
        // Stock registers both connectArea and relevantPos for the loading slot.
        let retention_positions = players.iter().map(|&(x, y, _, range)| (x, y, range))
            .chain(connecting.iter().map(|(&id, &((x, y), _))| {
                (x, y, f32::from(self.player_relevant_range(id)) * 8.0)
            })).collect::<Vec<_>>();

        // ServerMap.outsidePlayerInfluence retains a loaded cell when any corner
        // is relevant to a connection, even after characterIn stops preloading it.
        let loaded = self.loaded_server_cells.len();
        let mut departed = std::collections::HashSet::new();
        self.loaded_server_cells.retain(|&(cx, cy)| {
            let keep = retention_positions.iter().any(|&(x, y, range)| {
                let corner_in_range = |cell, player: f32| {
                    let start = cell as f32 * 64.0;
                    (start - player).abs().min((start + 64.0 - player).abs()) <= range
                };
                corner_in_range(cx, x) && corner_in_range(cy, y)
            }) || connecting.values().any(|&((x, y), width)| {
                let covers_corner = |cell, position: f32| {
                    let width = i32::from(width);
                    let first = (position.floor() as i32).div_euclid(8) - width / 2;
                    let corners = [cell * 8, (cell + 1) * 8];
                    corners.into_iter().any(|corner| (first..first + width).contains(&corner))
                };
                covers_corner(cx, x) && covers_corner(cy, y)
            });
            if !keep { departed.insert((cx, cy)); }
            keep
        });
        if self.loaded_server_cells.len() != loaded {
            for record in self.animals.records.values_mut().filter(|r| r.story_stake) {
                let (x, y, _) = record.at();
                if !self.loaded_server_cells.contains(&(x.div_euclid(64), y.div_euclid(64))) {
                    record.tied = None;
                    record.story_stake = false;
                }
            }
        }
        let mut arriving = Vec::new();
        for (x, y, dist, _) in players {
            for cx in server_cell_span(x, dist) {
                for cy in server_cell_span(y, dist) {
                    if !self.loaded_server_cells.contains(&(cx, cy)) {
                        arriving.push((cx, cy));
                    }
                }
            }
        }
        // ServerMap.characterIn uses chunk coordinates and strict edge checks
        // for connections whose character is still loading.
        for &((x, y), width) in connecting.values() {
            let span = |position: f32| {
                let chunk = (position.floor() as i32).div_euclid(8);
                let cell = chunk.div_euclid(8);
                let offset = chunk.rem_euclid(8);
                let radius = i32::from(width / 2);
                cell - i32::from(offset < radius)..=cell + i32::from(offset > 8 - radius)
            };
            for cx in span(x) {
                for cy in span(y) {
                    if !self.loaded_server_cells.contains(&(cx, cy)) {
                        arriving.push((cx, cy));
                    }
                }
            }
        }
        // Squares loaded together must not depend on player iteration order.
        for &cell in &arriving {
            self.erosion_cells.observe(cell, &self.loaded_server_cells);
        }
        // Remove expired objects on load only. A second viewer of an
        // already loaded square must see the same object indices.
        if loaded != self.loaded_server_cells.len() {
            self.floor_checked_chunks.retain(|&(wx, wy)| {
                self.loaded_server_cells.contains(&(wx.div_euclid(8), wy.div_euclid(8)))
            });
        }
        for &(cx, cy) in &arriving {
            for wx in cx * 8..cx * 8 + 8 {
                for wy in cy * 8..cy * 8 + 8 {
                    if let Err(error) = self.prepare_floor_items(wx, wy) {
                        eprintln!("{error}");
                    }
                }
            }
        }
        self.release_story_chunks();
        self.note_story_arrivals(&arriving);
        if !arriving.is_empty() {
            self.loaded_server_cells.extend(arriving.iter().copied());
            self.prepare_streamed_ranches();
        }
        self.generator_cells_arriving(&arriving);
        self.check_arriving_rooms(&arriving);
        // A cell may have been preloaded again during the same update.
        departed.retain(|cell| !self.loaded_server_cells.contains(cell));
        if !departed.is_empty() {
            self.unload_floor_blood(&departed);
            self.zombies.stage_unloaded_cells(&departed);
            self.save_pending_ordinary();
        }
    }

    /// Includes retained cells and preloads for positions received since the last tick.
    pub(super) fn server_cell_loaded(&self, sx: i32, sy: i32) -> bool {
        cell_active(&self.loaded_server_cells, &self.positions, &self.population_history.view_widths, sx, sy)
    }

    pub(super) fn recenter_animal_view(&mut self, actor: i16, x: f32, y: f32) {
        let Some(view) = self.animals.view.get_mut(&actor) else {
            return;
        };
        let center = animal_chunk_at(x.floor() as i32, y.floor() as i32);
        let radius = u32::from(view.width / 2);
        if let Some(previous) = view.center.replace(center).filter(|&old| old != center) {
            // Keep newly streamed neighbor chunks while the player's position catches up.
            view.streamed.retain(|&chunk| {
                !chunk_in_animal_grid(previous, radius, chunk)
                    || chunk_in_animal_grid(center, radius, chunk)
            });
        }
    }

    pub fn animal_chunk(&mut self, actor: i16, wx: i32, wy: i32) {
        self.note_animal_chunk(actor, wx, wy);
        self.inventory.discover_floor_incubation(wx, wy);
        if let Err(error) = self.generate_animal_paths((wx.div_euclid(32), wy.div_euclid(32))) {
            eprintln!("m8: delaying animal path generation at {wx},{wy}: {error}");
        }
        if let Some(groups) = self.animals.migration.remove(&(wx, wy)) {
            for group in groups {
                if let Err(error) = group.populate(self) {
                    eprintln!("m8: delaying migration at {wx},{wy}: {error}");
                    self.animals.migration.entry((wx, wy)).or_default().push(group);
                }
            }
        }
        if let Some(ranches) = self.animals.ranches.remove(&(wx, wy)) {
            for ranch in ranches {
                if !ranch.fully_streamed(self) {
                    self.animals.ranches.entry((wx, wy)).or_default().push(ranch);
                } else if let Err(error) = ranch.populate(self) {
                    eprintln!("m8: delaying ranch at {wx},{wy}: {error}");
                    self.animals.ranches.entry((wx, wy)).or_default().push(ranch);
                }
            }
        }
        let Some(spawns) = self.animals.spawns.remove(&(wx, wy)) else {
            return;
        };
        let mut retry = Vec::new();
        for spawn in spawns {
            if self.animals.spawned.contains(&spawn.key) {
                continue;
            }
            let Some(species) = self.animals.species.get(&spawn.kind) else {
                continue;
            };
            let hash = spawn
                .key
                .bytes()
                .fold(0_u32, |h, b| h.wrapping_mul(31).wrapping_add(u32::from(b)));
            let chance = [0, 0, 15, 30, 60, 90, 100, 100][usize::from(self.sandbox.animal_ranch_chance)];
            if !species.wild && hash % 100 >= chance {
                continue;
            }
            if self.site(spawn.at).is_none() || self.water_tile(spawn.at) {
                continue;
            }
            let Some(id) = self.animals.next.checked_add(1) else {
                break;
            };
            let at = spawn.at;
            let record = Record {
                invincible: false,
                forced_hutch: None,
                id: i32::from(id),
                spawn: spawn.key.clone(),
                kind: spawn.kind.clone(),
                position: [at.0 as f32 + 0.5, at.1 as f32 + 0.5, at.2 as f32],
                origin: at,
                wander: spawn.radius,
                direction: 0,
                place: Place::Ground,
                hutch_slot: None,
                nesting: None,
                genome: Vec::new(),
                name: String::new(),
                health: 1.0,
                hunger: 0.1,
                thirst: 0.1,
                stress: 0.1,
                pet_timer: 0.0,
                born: self.world_age - 2_400.0,
                female: None,
                initial_age_days: 0,
                domesticated: false,
                age_bonus: None,
                unloaded_hour: None,
                pen_left_hour: None,
                shelter_unloaded_at: None,
                promoted: false,
                body_size: None,
                size_day: None,
                body_weight: None,
                breed: None,
                updated: self.world_age,
                next_dung: self.world_age + 24.0,
                pen_midnight: None,
                lactation: None,
                milk: species.milk * 0.4,
                wool: species.wool * 0.4,
                eggs: 0,
                egg_day: Some(growth_day(self.world_age, self.world_age - 2_400.0)),
                fertility: None,
                inactive_fertility: None,
                inactive_pregnancy: None,
                yield_at: self.world_age + 24.0,
                pregnant_until: None,
                pregnancy: None,
                next_pregnancy: None,
                mother: None,
                tied: None,
                tether_paid: false,
                keeper_acceptance: BTreeMap::new(),
                story_stake: false,
                editor_skeleton: false,
                carcass: None,
                trapped: None,
            };
            if self.commit_animal(id, record, &[], Vec::new()).is_err() {
                retry.push(spawn);
            }
        }
        if !retry.is_empty() {
            self.animals.spawns.insert((wx, wy), retry);
        }
    }

    pub fn recover_dropped_animals(
        &mut self,
        wx: i32,
        wy: i32,
        floor: &mut [nec_game::inventory::SquareFloor],
    ) {
        for ((x, y, z), items) in floor {
            let at = (wx * 8 + i32::from(*x), wy * 8 + i32::from(*y), *z);
            let Some(prefix) = self.inventory.ground_objects(at.0, at.1, at.2) else {
                continue;
            };
            let mut remaining = 0;
            items.retain(|item| {
                let index = i16::try_from(prefix + remaining).ok();
                if let Some(index) = index.filter(|_| self.place_dropped_animal(at, &item.record)) {
                    self.announce_streamed_floor_item(
                        at,
                        PacketType::RemoveItemFromSquare,
                        nec_proto::inventory::encode_remove_item_from_square(
                            at.0, at.1, at.2 as i8, index,
                        ),
                    );
                    false
                } else {
                    remaining += 1;
                    true
                }
            });
        }
    }

    pub(super) fn place_dropped_animal(&mut self, at: At, item: &ItemRecord) -> bool {
        if !self
            .inventory
            .catalog()
            .info(item.registry_id())
            .is_some_and(|info| info.full_type == "Base.Animal")
        {
            return false;
        }
        let Some((id, mut record)) = self.animals.records.iter().find_map(|(&id, record)| {
            matches!(record.place, Place::Item(item_id) if item_id == item.id())
                .then_some((id, record.clone()))
        }) else {
            return false;
        };
        if self.water_tile(at) || self.site(at).is_none() {
            return false;
        }
        let floor = ContainerId::Floor {
            x: at.0,
            y: at.1,
            z: at.2 as i8,
            squares: Vec::new(),
        };
        record.position = [at.0 as f32 + 0.5, at.1 as f32 + 0.5, at.2 as f32];
        record.origin = at;
        record.place = Place::Ground;
        record.hutch_slot = None;
        let edits = [ItemEdit {
            container: floor,
            remove: Some(item.id()),
            insert: None,
        }];
        let promoted = self.stage_animal_maturity(&mut record);
        let writes = promoted
            .then(|| self.world_age_write())
            .into_iter()
            .collect();
        if self.commit_animal(id, record, &edits, writes).is_err() {
            return false;
        }
        self.animals.next_relevance = 0;
        if promoted {
            self.publish_animal_baseline(id);
        } else {
            self.publish_animal(id, true);
        }
        true
    }

    pub(super) fn stage_hutch_release(&self, at: At, writes: &mut Vec<StoreWrite>) -> Result<Vec<(i16, Record)>, &'static str> {
        let exit = (at.0, at.1 + 1, at.2);
        let mut released = Vec::new();
        for (&id, animal) in self.animals.records.iter().filter(|(_, a)| a.place == Place::Hutch(at)) {
            let mut record = animal.clone();
            record.place = Place::Ground;
            record.position = [exit.0 as f32, exit.1 as f32, exit.2 as f32];
            record.origin = exit;
            record.nesting = None;
            record.hutch_slot = None;
            record.shelter_unloaded_at = None;
            record.unloaded_hour = None;
            record.pen_left_hour = None;
            writes.push(record.write()?);
            released.push((id, record));
        }
        Ok(released)
    }

    pub(super) fn finish_hutch_release(&mut self, released: Vec<(i16, Record)>) {
        for (id, record) in released {
            let actors = self.known_animal_recipients(id);
            self.animals.loaded_residents.remove(&id);
            self.animals.records.insert(id, record);
            self.unlink_hutch_animal(id, actors);
        }
    }

    fn unlink_hutch_animal(&mut self, id: i16, actors: Vec<i16>) {
        let payload = animal::update_deleted(&[id]);
        for actor in actors {
            if let Some(known) = self.animals.known.get_mut(&actor) {
                known.remove(&id);
            }
            self.push_ordered_animal_update(actor, payload.clone());
        }
        self.animals.next_relevance = 0;
    }

    fn commit_animal(
        &mut self,
        id: i16,
        record: Record,
        edits: &[ItemEdit],
        mut extra: Vec<StoreWrite>,
    ) -> Result<(), &'static str> {
        let change = self.prepare_animal_change(id, record, &mut extra)?;
        self.inventory
            .apply_item_edits(edits, extra)
            .map_err(|_| "animal action transaction failed")?;
        self.install_animal_change(change);
        Ok(())
    }

    fn prepare_animal_change(
        &mut self,
        id: i16,
        mut record: Record,
        extra: &mut Vec<StoreWrite>,
    ) -> Result<AnimalChange, &'static str> {
        if self.animals.records.get(&id).is_some_and(|old| old.place != record.place) {
            record.shelter_unloaded_at = None;
            record.unloaded_hour = None;
            record.pen_left_hour = None;
            record.pen_midnight = None;
        }
        if !matches!(record.place, Place::Hutch(_)) || record.health <= 0. {
            record.nesting = None;
        }
        if record.health <= 0. || !matches!(record.place, Place::Ground | Place::Hutch(_))
            || self.animals.records.get(&id).is_some_and(|old| {
                matches!(old.place, Place::Hutch(_)) && old.place != record.place
            })
        {
            record.forced_hutch = None;
        }
        if self.known_ranch_founder(&record) {
            self.stage_poultry_founder_genome(&mut record);
        }
        // Time spent as an inventory item is not time in the new enclosure.
        if self.animals.records.get(&id).is_some_and(|old| {
            matches!(old.place, Place::Item(_)) && !matches!(record.place, Place::Item(_))
        }) {
            record.updated = self.world_age;
        }
        let resistance = if self
            .animals
            .records
            .get(&id)
            .is_none_or(|old| old.genome != record.genome)
        {
            Some((
                Self::select_animal_resistance(&record)?,
                needs::Needs::read(&record, false)?,
            ))
        } else {
            None
        };
        if let Some((_, genes)) = resistance {
            if let Some(species) = self.animals.species.get(&record.kind) {
                record.clamp_size(species, genes);
            }
        }
        let hutch_departure =
            self.animals.records.get(&id).is_some_and(|old| {
                matches!(old.place, Place::Hutch(_)) && old.place != record.place
            });
        let hutch_observers = hutch_departure.then(|| self.known_animal_recipients(id));
        extra.push(record.write()?);
        if id > self.animals.next {
            extra.push(StoreWrite::put(
                Key::Meta(STATE.to_owned()),
                id.to_be_bytes().to_vec(),
            ));
        }
        Ok(AnimalChange { id, record, resistance, hutch_observers })
    }

    fn install_animal_change(&mut self, change: AnimalChange) {
        let AnimalChange { id, record, resistance, hutch_observers } = change;
        if let Some((resistance, needs)) = resistance {
            self.animals.live_resistance.insert(record.id, resistance);
            self.animals.needs.insert(record.id, needs);
        }
        self.animals.next = self.animals.next.max(id);
        if !record.spawn.is_empty() {
            self.animals.spawned.insert(record.spawn.clone());
        }
        if !matches!(record.place, Place::Ground) || record.tied.is_some() {
            self.animals.idle.remove(&id);
            self.animals.pursuing.remove(&id);
        }
        self.animals.records.insert(id, record);
        if let Some(hutch_observers) = hutch_observers {
            self.unlink_hutch_animal(id, hutch_observers);
        }
    }

    fn visible_animal(&self, actor: i16, record: &Record) -> bool {
        if record.pending_ranch_body() { return false; }
        let at = match record.place {
            Place::Item(_) | Place::CarcassItem(_) | Place::Dead => return false,
            Place::Trailer(persistent) => {
                let Some(position) = self
                    .vehicle_for_animal(actor, persistent)
                    .and_then(|id| self.animal_trailer_position(id))
                    .and_then(super::topology::position_square)
                else {
                    return false;
                };
                position
            }
            Place::Ground => record.at(),
            Place::Hutch(at) | Place::Hook(at) => at,
        };
        let Some(view) = self.animals.view.get(&actor) else {
            return false;
        };
        let Some(&(x, y, _)) = self.positions.get(&actor) else {
            return false;
        };
        let center = animal_chunk_at(x.floor() as i32, y.floor() as i32);
        let chunk = animal_chunk_at(at.0, at.1);
        view.streamed.contains(&chunk)
            && chunk_in_animal_grid(center, u32::from(view.width / 2), chunk)
            && self.near_site(actor, at, 75.0)
    }

    fn animal_location(&self, actor: i16, record: &Record) -> Option<Location> {
        match record.place {
            Place::Ground | Place::Hook(_) => Some(Location::Ground),
            Place::Hutch(at) => {
                if let Some(nest) = record.nesting {
                    return Some(Location::Hutch(nest.index, 255));
                }
                let slot = record.hutch_slot.unwrap_or_else(|| {
                    self.animals
                        .records
                        .values()
                        .filter(|animal| {
                            matches!(animal.place, Place::Hutch(pos) if pos == at)
                                && animal.id < record.id
                        })
                        .count()
                        .min(19) as u8
                });
                Some(Location::Hutch(255, slot))
            }
            Place::Trailer(durable) => {
                Some(Location::Trailer(self.vehicle_for_animal(actor, durable)?))
            }
            Place::Item(_) | Place::CarcassItem(_) | Place::Dead => None,
        }
    }

    fn animal_mother_online_id(&self, child: &Record) -> Option<i16> {
        let mother = child.mother?;
        let records = &self.animals.records;
        // The ids normally coincide, but restored animals can use a different slot.
        if let Ok(id) = i16::try_from(mother) {
            if records.get(&id).is_some_and(|a| a.id == mother) {
                return Some(id);
            }
        }
        records.iter().find_map(|(&id, a)| (a.id == mother).then_some(id))
    }

    fn animal_update(&mut self, actor: i16, full: &[i16], delta: &[i16], reliable: bool) {
        self.animal_update_with_idle(actor, full, delta, reliable, None);
    }

    fn animal_update_with_idle(&mut self, actor: i16, full: &[i16], delta: &[i16], reliable: bool,
        animation: Option<(i16, &str)>) {
        self.restore_keeper_acceptance(actor, full);
        let staff = self.has_capability(actor, "AnimalCheats");
        let husbandry = self.bodies.get(&actor)
            .map_or(0, |b| nec_proto::health::perk_level(b.condition.husbandry_xp, false));
        let selected = |ids: &[i16]| -> Vec<(i16, &Record, &Species, Location)> {
            ids.iter()
                .filter_map(|&id| {
                    let record = self.animals.records.get(&id)?;
                    if !self.visible_animal(actor, record) {
                        return None;
                    }
                    let species = self.animals.species.get(&record.kind)?;
                    Some((id, record, species, self.animal_location(actor, record)?))
                })
                .collect()
        };
        let baselines = selected(full);
        let deltas = selected(delta);
        let mut hook_baselines = Vec::new();
        let mut lead_baselines = Vec::new();
        if baselines.is_empty() && deltas.is_empty() {
            return;
        }
        let ordered = reliable && !baselines.is_empty();
        let mut out = vec![0; 4];
        put_i32(&mut out, baselines.len() as i32);
        for (id, record, species, location) in baselines {
            if !self.animals.known.get(&actor).is_some_and(|known| known.contains(&id)) {
                if let Some(&owner) = self.animals.leads.get(&id) {
                    lead_baselines.push((id, owner));
                }
            }
            let mut view = record.view_at(id, species, location, self.world_age, false, self.start);
            view.acceptance = self.receiver_acceptance(actor, id, record, staff);
            self.animal_detail_flags(&mut view, staff, husbandry);
            view.mother_online_id = self.animal_mother_online_id(record);
            view.eating = self.animals.nursing.get(&id).is_some_and(|visit| visit.eating);
            if matches!(location, Location::Ground) {
                if let Some(idle) = self.animals.idle.get(&id) {
                    view.sitting = idle.sitting;
                    view.eating |= idle.eating_at.is_some() || idle.grazing.is_some();
                    view.moving &= idle.moved && !idle.sitting && !view.eating;
                }
            }
            if let Location::Trailer(vehicle) = location {
                view.position = self
                    .animal_trailer_position(vehicle)
                    .unwrap_or(view.position);
            }
            if let Place::Hook(at) = record.place {
                view.health = 1.0; // The stock hook renderer uses a stationary IsoAnimal model.
                view.size = view.size.min(record.hook_size(species));
                view.hook_baseline(at, &record.butchery_data(species, self.world_age), &mut out);
                if let Some(sync) = self.butchery_hook_sync(at, record.carcass.as_ref()) {
                    hook_baselines.push(sync);
                }
            } else {
                view.baseline(&mut out);
            }
        }
        put_i32(&mut out, deltas.len() as i32);
        for (id, record, species, location) in deltas {
            put_i16(&mut out, id);
            let mut view = record.view_at(id, species, location, self.world_age, true, self.start);
            view.acceptance = self.receiver_acceptance(actor, id, record, staff);
            self.animal_detail_flags(&mut view, staff, husbandry);
            view.mother_online_id = self.animal_mother_online_id(record);
            view.eating = self.animals.nursing.get(&id).is_some_and(|visit| visit.eating);
            if matches!(location, Location::Ground) {
                if let Some(idle) = self.animals.idle.get(&id) {
                    view.sitting = idle.sitting;
                    view.eating |= idle.eating_at.is_some() || idle.grazing.is_some();
                    view.moving &= idle.moved && !idle.sitting && !view.eating;
                }
            }
            if let Location::Trailer(vehicle) = location {
                view.position = self
                    .animal_trailer_position(vehicle)
                    .unwrap_or(view.position);
            }
            if matches!(record.place, Place::Hook(_)) {
                view.health = 1.0;
                view.moving = false;
            }
            let attacking = self.animals.attacking == Some(id);
            if attacking {
                view.moving = false;
            }
            let action = animation.filter(|(subject, _)| *subject == id).map(|(_, action)| action);
            view.network_with_idle(false, attacking, action, &mut out);
        }
        if ordered {
            self.push_ordered_animal_update(actor, out);
        } else {
            self.push(
                Target::Player(actor),
                if reliable {
                    PacketType::AnimalUpdateReliable
                } else {
                    PacketType::AnimalUpdateUnreliable
                },
                out,
            );
        }
        for (id, owner) in lead_baselines {
            self.send_lead(actor, id, owner, false);
        }
        for sync in hook_baselines {
            self.push(Target::Player(actor), PacketType::SyncIsoObject, sync);
        }
    }

    pub fn on_animal_packet(&mut self, actor: i16, kind: PacketType, bytes: &[u8]) {
        if self.dead.contains(&actor) || !self.positions.contains_key(&actor) {
            return;
        }
        match kind {
            PacketType::AnimalUpdateReliable | PacketType::AnimalUpdateUnreliable => {
                let Ok(ids) = animal::animal_requests(bytes) else {
                    return;
                };
                let mut ids: Vec<_> = ids
                    .into_iter()
                    .filter(|id| {
                        self.animals
                            .records
                            .get(id)
                            .is_some_and(|record| self.visible_animal(actor, record))
                    })
                    .take(64)
                    .collect();
                ids.sort_unstable();
                ids.dedup();
                self.animal_update(actor, &ids, &[], true);
                self.animals.known.entry(actor).or_default().extend(ids);
            }
            PacketType::SyncZone => self.sync_pen(actor, bytes),
            PacketType::AnimalCommand => self.on_animal_genome(actor, bytes),
            PacketType::AnimalEvent => self.on_animal_event(actor, bytes),
            PacketType::AnimalTracks => {
                let mut r = Reader::new(bytes);
                let (Ok(slot), Ok(())) = (r.i16(), r.finish()) else {
                    return;
                };
                if self.slots.get(&actor).copied() != Some(slot) {
                    return;
                }
                self.reveal_animal_track(actor);
            }
            _ => {}
        }
    }

    fn on_animal_genome(&mut self, actor: i16, bytes: &[u8]) {
        if !self.has_capability(actor, "AnimalCheats")
            || self.dead.contains(&actor) || self.pending_player_deaths.contains_key(&actor)
        {
            return;
        }
        let mut r = Reader::new(bytes);
        let (Ok(14), Ok(0), Ok(id), Ok(count)) = (r.u8(), r.u8(), r.i16(), r.i32()) else {
            return;
        };
        if !(1..=animal::MAX_ANIMAL_GENES as i32).contains(&count)
            || !self.animals.known.get(&actor).is_some_and(|ids| ids.contains(&id))
        {
            return;
        }
        let Some(mut record) = self.animals.records.get(&id).cloned() else {
            return;
        };
        if count as usize != record.genome.len() || record.health <= 0.
            || !matches!(record.place, Place::Ground)
            || !self.near_site(actor, record.at(), 8.0)
            || !self.house_interaction_allowed(actor, record.at().0, record.at().1)
        {
            return;
        }
        // The UI edits existing alleles. The map can serialize them in
        // another order, but it never replaces the roster or its IDs.
        let mut original = HashMap::new();
        for encoded in &record.genome {
            let Ok(gene) = animal::AnimalGene::read(&mut Reader::new(encoded)) else { return };
            original.insert(gene.id, gene);
        }
        let mut genes = Vec::new();
        for _ in 0..count {
            let start = r.consumed();
            let Ok(gene) = animal::AnimalGene::read(&mut r) else {
                return;
            };
            let Some(old) = original.remove(&gene.id) else { return };
            if old.name != gene.name || gene.name.len() > 96 || gene.name.is_empty()
                || gene.alleles.iter().all(|a| a.used)
                || (old.alleles.iter().any(|a| a.used) && !gene.alleles.iter().any(|a| a.used))
            {
                return;
            }
            for (allele, prior) in gene.alleles.iter().zip(old.alleles) {
                if allele.name != prior.name || allele.ratio != prior.ratio
                    || allele.name.len() > 96
                    || allele.disorder.len() > 96
                    || !allele.value.is_finite()
                    || !allele.ratio.is_finite()
                    || allele.value.abs() > 10_000.0
                    || allele.ratio.abs() > 10_000.0
                {
                    return;
                }
            }
            genes.push(bytes[start..r.consumed()].to_vec());
        }
        if r.finish().is_err() {
            return;
        }
        let at = record.at();
        record.genome = genes;
        if self.commit_animal(id, record, &[], Vec::new()).is_ok() {
            // Like AnimalCommandPacket.processServer, exclude the sender.
            // Parsing an echo replaces its live gene objects while the
            // open ISAnimalGenomeUI still holds the previous allele list.
            for peer in self.m8_recipients(at, 75.0) {
                if peer != actor && self
                    .animals
                    .known
                    .get(&peer)
                    .is_some_and(|ids| ids.contains(&id))
                {
                    self.push(
                        Target::Player(peer),
                        PacketType::AnimalCommand,
                        bytes.to_vec(),
                    );
                }
            }
        }
    }

    fn on_animal_event(&mut self, actor: i16, bytes: &[u8]) {
        // The only client input used here is an alert about the sender's own
        // approach. Position, state and recipients are taken from the registry.
        let mut r = Reader::new(bytes);
        let (Ok(0), Ok(id), Ok(alerted), Ok(x), Ok(y), Ok(z), Ok(parameter), Ok(true), Ok(())) = (
            r.u8(),
            r.i16(),
            r.i16(),
            r.f32(),
            r.f32(),
            r.f32(),
            r.utf(),
            r.bool(),
            r.finish(),
        ) else {
            return;
        };
        if (alerted != actor && self.slots.get(&actor).copied() != Some(alerted))
            || !parameter.is_empty()
        {
            return;
        }
        let Some(mut record) = self.animals.records.get(&id).cloned() else {
            return;
        };
        if !matches!(record.place, Place::Ground)
            || record.stress > 0.65
            || !self.near_site(actor, record.at(), 5.0)
            || (x - record.position[0]).hypot(y - record.position[1]) > 2.0
            || ![x, y, z].iter().all(|coord| coord.is_finite())
            || z.floor() as i32 != record.at().2
        {
            return;
        }
        record.stress = (record.stress + 0.15).min(1.0);
        let at = record.at();
        if self.house_interaction_allowed(actor, at.0, at.1)
            && self.commit_animal(id, record, &[], Vec::new()).is_ok()
        {
            self.emit_animal_alert(id, actor);
            self.publish_animal(id, false);
        }
    }

    fn emit_animal_alert(&mut self, id: i16, actor: i16) {
        let Some(record) = self.animals.records.get(&id) else {
            return;
        };
        let mut body = vec![0];
        put_i16(&mut body, id);
        put_i16(&mut body, actor);
        for coord in record.position {
            body.extend(coord.to_be_bytes());
        }
        put_utf(&mut body, "");
        body.push(1);
        let recipients = self.m8_recipients(record.at(), 75.0);
        for observer in recipients {
            if self
                .animals
                .known
                .get(&observer)
                .is_some_and(|ids| ids.contains(&id))
            {
                self.push(
                    Target::Player(observer),
                    PacketType::AnimalEvent,
                    body.clone(),
                );
            }
        }
    }

    pub(super) fn leave_animals(&mut self, actor: i16) {
        self.leave_animal_fixtures(actor);
        self.animals.pursuing.retain(|_, who| *who != actor);
        self.animals.acceptance.retain(|&(_, who), _| who != actor);
        self.animals.known.remove(&actor);
        self.animals.trailer_arrivals.retain(|&(peer, _), _| peer != actor);
        self.animals.player_motion_ms.remove(&actor);
        self.animals.pending_vehicle_deaths.retain(|(_, player, _)| *player != actor);
        self.animals.view.remove(&actor);
        let led: Vec<_> = self.animals.leads.iter()
            .filter_map(|(&id, &who)| (who == actor).then_some(id)).collect();
        for id in led {
            self.change_lead(id, None);
        }
        self.animals.last_track_search.remove(&actor);
    }

    fn publish_animal(&mut self, id: i16, reliable: bool) {
        self.publish_known_animal(id, false, reliable);
    }

    fn publish_animal_baseline(&mut self, id: i16) {
        self.publish_known_animal(id, true, true);
    }

    fn publish_known_animal(&mut self, id: i16, baseline: bool, reliable: bool) {
        for actor in self.known_animal_recipients(id) {
            if baseline {
                self.animal_update(actor, &[id], &[], reliable);
            } else {
                self.animal_update(actor, &[], &[id], reliable);
            }
        }
    }

    fn known_animal_recipients(&self, id: i16) -> Vec<i16> {
        self.animals
            .known
            .iter()
            .filter_map(|(&actor, known)| known.contains(&id).then_some(actor))
            .collect()
    }

    fn push_ordered_animal_update(&mut self, actor: i16, payload: Vec<u8>) {
        // A hutch unlink and its prior and replacement baselines must share
        // the ordered stream used by inventory and world placement.
        self.outbox.push(super::Outgoing {
            target: Target::Player(actor),
            kind: PacketType::AnimalUpdateReliable,
            payload,
            ordered_with_profile: true,
        });
    }

    // IsoObject.transmitCompleteItemToClients uses XY relevance. One
    // terrain baseline contains all floors, including roofs above the actor.
    fn streamed_recipients(&self, at: At) -> impl Iterator<Item = i16> + '_ {
        let chunk = animal_chunk_at(at.0, at.1);
        self.positions.iter().filter_map(move |(&actor, &(x, y, _))| {
            let range = f32::from(self.player_relevant_range(actor)) * 8.;
            ((x - at.0 as f32).abs() <= range
                && (y - at.1 as f32).abs() <= range
                && self.animals.view.get(&actor).is_some_and(|v| v.streamed.contains(&chunk)))
                .then_some(actor)
        })
    }

    pub(super) fn has_streamed_recipient(&self, at: At) -> bool {
        self.streamed_recipients(at).next().is_some()
    }

    pub(super) fn announce_streamed_floor_item(&mut self, at: At, kind: PacketType, payload: Vec<u8>) {
        let recipients: Vec<_> = self.streamed_recipients(at).collect();
        for actor in recipients {
            self.push(Target::Player(actor), kind, payload.clone());
        }
    }

    fn reveal_animal_track(&mut self, actor: i16) {
        let (x, y, z) = self.positions[&actor];
        let at = (x.floor() as i32, y.floor() as i32, 0);
        if z.floor() != 0.0 || self.site(at).is_none() {
            return;
        }
        let Some(footstep) = &self.animals.footstep else {
            return;
        };
        let Some(mut body) = self.bodies.get(&actor).cloned() else {
            return;
        };
        let skill = nec_proto::health::perk_level(body.condition.tracking_xp, false);
        let radius = 20.0 + f32::from(skill) * 2.0;
        let now = self.now_ms();
        let new_search = self
            .animals
            .last_track_search
            .get(&actor)
            .is_none_or(|last| now.saturating_sub(*last) >= TRACK_SEARCH_MS);
        if new_search {
            self.animals.last_track_search.insert(actor, now);
        }
        let mut rng = Rng::new(self.zombie_seed ^ now.rotate_left(17) ^ u64::from(actor as u16));
        let mut ids = self
            .next_object_id()
            .into_iter()
            .flat_map(|first| first..i32::MAX);
        let mut rows = BTreeMap::new();
        let mut replies = Vec::new();
        let mut edits = Vec::new();
        let mut drops = BTreeMap::<At, Vec<_>>::new();
        let mut all = self.animals.tracks.clone();
        let mut xp = 0.0;
        for track in &mut all {
            let range = (at.0.abs_diff(track.at.0) as f32).hypot(at.1.abs_diff(track.at.1) as f32);
            if track.at.2 != 0
                || range > radius
                || track.at.0.div_euclid(ANIMAL_CELL) != at.0.div_euclid(ANIMAL_CELL)
                || track.at.1.div_euclid(ANIMAL_CELL) != at.1.div_euclid(ANIMAL_CELL)
                || self.world_age - track.age >= TRACK_LIFETIME
            {
                continue;
            }
            let evidence = footstep.walking.item(track);
            let minimum = evidence.map_or(footstep.minimum_skill, |e| e.minimum);
            if !track.revealed && (!new_search || skill < minimum) {
                continue;
            }
            let odds = evidence.map_or_else(|| footstep.discovery_odds(skill, range),
                |e| Footstep::odds(e.chance, skill, range));
            if !track.revealed && rng.below(odds) != 0 {
                if rng.below(10) == 0 {
                    xp += animal_random_range(&mut rng, 2.0, 4.0);
                }
                continue;
            }
            if let Some(evidence) = evidence {
                if !track.revealed {
                    if self.site(track.at).is_none() {
                        continue;
                    }
                    let Some(reg) = self.inventory.catalog().lookup(&evidence.item) else { continue };
                    let id = self.inventory.allocate_container_id();
                    track.revealed = true;
                    track.item = Some(id);
                    let mut bytes = vec![];
                    track.encode(&mut bytes, self.start);
                    let Some(item) = self.inventory.build_item(reg, id)
                        .and_then(|item| item.with_animal_track(&bytes)) else { return };
                    drops.entry(track.at).or_default().push(item);
                    xp += animal_random_range(&mut rng, 7.0, 15.0);
                } else {
                    let (x, y, z) = track.at;
                    let floor = ContainerId::Floor { x, y, z: z as i8, squares: vec![] };
                    if !self.inventory.items_in(&floor).is_ok_and(|items| {
                        items.iter().any(|i| Some(i.id()) == track.item)
                    }) {
                        continue;
                    }
                }
            } else if !track.revealed {
                let Some(sprite) = footstep
                    .sprites
                    .get(usize::from(track.direction))
                    .and_then(|name| self.map.as_ref()?.tiles().sprite_id(name))
                else {
                    continue;
                };
                // AnimalTracks.addToWorld persists a scatter of prints. The
                // discovery packet separately creates a client-only center.
                let mut placed = false;
                for pos in track.footprint() {
                    if self.site(pos).is_none() || (placed && rng.below(6) != 0) {
                        continue;
                    }
                    let square = rows.entry(pos).or_insert_with(|| self.objects_on_site(pos));
                    if square.len() >= super::topology::MAX_DYNAMIC_OBJECTS {
                        continue;
                    }
                    let Some(id) = ids.next() else { break };
                    track.revealed = true;
                    let mut bytes = Vec::new();
                    track.encode(&mut bytes, self.start);
                    square.push(Object {
                        id,
                        name: "IsoAnimalTrack".to_owned(),
                        sprite,
                        health: 1,
                        max_health: 1,
                        form: Form::Fixture {
                            class: 39,
                            special: true,
                            header: 0,
                            body: bytes,
                        },
                    });
                    placed = true;
                }
                if !placed {
                    continue;
                }
                xp += animal_random_range(&mut rng, 7.0, 15.0);
            }
            replies.push(track.clone());
        }
        if rows.is_empty() && drops.is_empty() && xp == 0.0 {
            self.send_track_replies(actor, replies);
            return;
        }
        let Ok(bytes) = serde_json::to_vec(&all) else {
            return;
        };
        let mut records = vec![StoreWrite::put(Key::Meta(TRACK.to_owned()), bytes)];
        if xp > 0.0 {
            self.award_xp(actor, &mut body.condition, "Tracking", xp.min(50.0));
            let Some(write) = self.profile_write(actor, &body) else {
                return;
            };
            records.push(write);
        }
        let mut announcements = Vec::new();
        for (pos, items) in drops {
            let Some(site) = self.site(pos) else { return };
            let count = site.sprites.len() + rows.get(&pos)
                .map_or_else(|| self.objects_on_site(pos).len(), Vec::len);
            let Ok(first) = self.append_topology_drops(pos, count, &items, &mut edits) else { return };
            announcements.push((pos, first, items));
        }
        if self.commit_topologies(rows.into_iter().collect(), &edits, records).is_err() {
            return;
        }
        for (pos, first, items) in announcements {
            self.tell_topology_drops(pos, first, items);
        }
        self.animals.tracks = all;
        self.send_track_replies(actor, replies);
        if xp > 0.0 {
            let update = body.condition.player_xp(actor);
            self.bodies.insert(actor, body);
            self.push(Target::Player(actor), PacketType::PlayerXp, update);
        }
    }

    fn send_track_replies(&mut self, actor: i16, replies: Vec<Track>) {
        for track in replies {
            let mut reply = actor.to_be_bytes().to_vec();
            track.encode(&mut reply, self.start);
            if let Some(item) = track.item {
                put_i32(&mut reply, item);
            }
            // AnimalTracksPacket keeps the searcher's ID for nearby clients.
            for recipient in self.m8_recipients(track.at, 88.0) {
                // The native OnAnimalTracks callback dereferences the searcher.
                // Keep physical drops public even when their finder is invisible.
                if recipient == actor || self.can_see_player(recipient, actor) {
                    self.push(Target::Player(recipient), PacketType::AnimalTracks, reply.clone());
                }
            }
        }
    }

    fn persist_animal_tracks(&mut self, tracks: Vec<Track>) -> bool {
        let Ok(bytes) = serde_json::to_vec(&tracks) else {
            return false;
        };
        if self
            .inventory
            .store_mut()
            .commit(&[StoreWrite::put(Key::Meta(TRACK.to_owned()), bytes)])
            .is_err()
        {
            return false;
        }
        self.animals.tracks = tracks;
        true
    }

    fn debug_animal_track(&mut self, track: &Track, added: bool) {
        let mut body = vec![u8::from(added)];
        if added {
            track.encode(&mut body, self.start);
        } else {
            put_i32(&mut body, track.at.0);
            put_i32(&mut body, track.at.1);
        }
        let actors: Vec<_> = self
            .positions
            .keys()
            .copied()
            .filter(|&actor| self.has_capability(actor, "AnimalCheats"))
            .collect();
        for actor in actors {
            self.push(
                Target::Player(actor),
                PacketType::ManageAnimalTrackOnWorldMap,
                body.clone(),
            );
        }
    }

    fn expire_animal_tracks(&mut self) {
        let expired = self
            .animals
            .tracks
            .partition_point(|track| self.world_age - track.age >= TRACK_LIFETIME);
        if expired == 0 {
            return;
        }
        let removed = self.animals.tracks[..expired].to_vec();
        if self.persist_animal_tracks(self.animals.tracks[expired..].to_vec()) {
            for track in removed {
                self.debug_animal_track(&track, false);
            }
        }
    }

    fn tick_hutch_dirt(&mut self, previous: f64) {
        let mut sites = HashMap::new();
        for (&id, animal) in &self.animals.records {
            if let Place::Hutch(at) = animal.place {
                let (count, observed, seated) = sites.entry(at).or_insert((0_u32, false, 0_u32));
                *count += 1;
                *seated += u32::from(animal.nesting.is_some());
                *observed |= self.animals.known.values().any(|ids| ids.contains(&id));
            }
        }
        let hours = (self.world_age.floor() - previous.floor()).clamp(0., 168.) as u32;
        // Approximate the dedicated owner's 10 updates/s in one simulation slice.
        let ticks = ((self.world_age - previous).clamp(0., 0.1)
            * self.sandbox.minutes_per_day() * 25.).round() as u32;
        for (at, (count, observed, seated)) in sites {
            let mut add = [0_u32; 2];
            if observed {
                // IsoHutch.updateAnimalInside rolls once per nesting hen per owner tick.
                for _ in 0..ticks.saturating_mul(seated) {
                    add[1] += u32::from(self.spawn_roll() % 300 == 0);
                }
                let period = 8000_u32.saturating_sub(count * 100).max(4500);
                if (self.spawn_roll() as f64 / (u32::MAX as f64 + 1.0))
                    < 1.0 - (1.0 - 1.0 / period as f64).powi(ticks as i32)
                {
                    add[0] = 1;
                }
            } else {
                // IsoHutch.doMeta rolls floor and nest separately per elapsed hour.
                let period = 25_u32.saturating_sub(count).clamp(1, 10);
                for _ in 0..hours {
                    for amount in &mut add {
                        *amount += u32::from(self.spawn_roll() % period == 0);
                    }
                }
            }
            self.advance_hutch_dirt(at, add);
        }
    }

    // IsoAnimal runs FireCheck on the server. Animal updates carry health and
    // motion, unlike the owner-simulated zombie packet with its own fire bit.
    pub(super) fn tick_animal_fires(&mut self, sources: bool) {
        let age = self.world_age;
        if (!sources && self.animals.burning_since.is_empty()) || age < self.animals.next_fire_check {
            return;
        }
        let seconds_per_hour = self.sandbox.minutes_per_day() * 2.5;
        self.animals.next_fire_check = age + 0.1 / seconds_per_hour;
        let mut burning = std::mem::take(&mut self.animals.burning_since);
        if sources {
            for (&id, animal) in &self.animals.records {
                if matches!(animal.place, Place::Ground) && animal.health > 0.0
                    && !burning.contains_key(&id)
                    && self.live_flame_contact(animal.at())
                    && (self.animals.loaded_residents.contains(&id)
                        || self.animals.known.values().any(|known| known.contains(&id)))
                {
                    burning.insert(id, age - 0.1 / seconds_per_hour);
                }
            }
        }
        for (id, last) in burning {
            let Some(mut animal) = self.animals.records.get(&id).cloned() else {
                continue;
            };
            if !matches!(animal.place, Place::Ground) || animal.health <= 0.0 || animal.invincible {
                continue;
            }
            // ReduceHealthWhenBurning uses 90% of fireKillRate for animals.
            // GameTime.getMultiplier integrates 60 * 0.8 per real second.
            let elapsed = (age - last).max(0.0) * seconds_per_hour;
            animal.health -= (elapsed * 48.0 * 0.0038 * 0.9) as f32;
            if animal.health <= 0.0 {
                if self.kill_animal(id, -1).is_err() {
                    self.animals.burning_since.insert(id, last);
                }
                continue;
            }
            let at = animal.at();
            let free = animal.tied.is_none();
            if self.commit_animal(id, animal, &[], Vec::new()).is_err() {
                self.animals.burning_since.insert(id, last);
                continue;
            }
            self.animals.burning_since.insert(id, age);
            if free && !self.animals.flights.contains_key(&id) {
                let mut offset = || self.craft_wear_rng.below(20) as i32 - 10;
                let goal = (at.0 + offset(), at.1 + offset());
                self.start_escape(id, vermin::Flight::new(goal));
            }
            self.publish_animal(id, true);
        }
    }

    pub(super) fn tick_animals(&mut self, now: u64) {
        self.flush_vehicle_animal_deaths(now);
        self.expire_animal_tracks();
        self.tick_butchery();
        if now >= self.animals.next_floor_incubation {
            self.animals.next_floor_incubation = now.saturating_add(300);
            self.tick_floor_incubation();
            let hour = self.world_age.floor() as i64;
            if self.animals.trailer_egg_hour.replace(hour).is_some_and(|last| hour > last) {
                self.tick_trailer_eggs();
            }
        }
        let age = self.world_age;
        let simulate = self.animals.simulation_due(age, now, || {
            self.inventory.store().periodic_write_busy()
        });
        if self.animals.records.is_empty() {
            // A nest can outlive the last animal in the save.
            if simulate {
                self.animals.last_update = age;
                self.tick_nest_incubation(age);
            }
            return;
        }
        self.sample_animal_proximity(now);
        let attempted = if simulate {
            self.tick_animal_maturity()
        } else {
            HashSet::new()
        };
        if now >= self.animals.next_relevance {
            self.flush_ranch_bodies();
            self.expire_leads();
            self.animals.next_relevance = now + 300;
            let actors: Vec<_> = self
                .positions
                .iter()
                .map(|(&actor, &(x, y, _))| (actor, x, y))
                .collect();
            for (actor, x, y) in actors {
                self.recenter_animal_view(actor, x, y);
                let known = self.animals.known.get(&actor).cloned().unwrap_or_default();
                let visible: HashSet<_> = self
                    .animals
                    .records
                    .iter()
                    .filter_map(|(&id, record)| self.visible_animal(actor, record).then_some(id))
                    .collect();
                let mut removed: Vec<_> = known.difference(&visible).copied().collect();
                removed.sort_unstable();
                if !removed.is_empty() {
                    self.push(
                        Target::Player(actor),
                        PacketType::AnimalOwnership,
                        animal::ownership_deleted(&removed),
                    );
                }
                let mut added: Vec<_> = visible.difference(&known).copied().collect();
                added.sort_unstable();
                for &id in &added {
                    if let Place::Trailer(durable) = self.animals.records[&id].place {
                        self.animals.trailer_arrivals.insert((actor, id), (durable, now.saturating_add(1200)));
                    }
                }
                for group in added.chunks(20) {
                    self.animal_update(actor, group, &[], true);
                }
                self.animals.known.insert(actor, visible);
            }
        }
        self.refresh_trailer_arrivals(now);
        // A trailer baseline can arrive before the vehicle is loaded on a
        // joining client. BaseVehicle.update keeps sending animal state even
        // for dead occupants, which no longer get husbandry updates.
        if now >= self.animals.next_trailer_refresh {
            self.animals.next_trailer_refresh = now.saturating_add(2_100);
            let cargo: Vec<_> = self.animals.records.iter()
                .filter_map(|(&id, record)| {
                    (record.health <= 0.0 && matches!(record.place, Place::Trailer(_))).then_some(id)
                })
                .collect();
            for id in cargo {
                self.publish_animal(id, false);
            }
        }
        self.tick_wild_injuries();
        self.tick_animal_flights(now);
        if now >= self.animals.next_held_stress {
            self.animals.next_held_stress = now.saturating_add(5_001);
            self.tick_held_stress();
        }
        if !simulate {
            return;
        }
        let speed = self.animal_speed();
        self.tick_hutch_dirt(self.animals.last_update);
        self.animals.last_update = age;
        let animals: Vec<_> = self
            .animals
            .records
            .iter()
            .map(|(&id, record)| (id, record.clone()))
            .collect();
        self.advance_herd(AnimalPass {
            now, age, speed, attempted, remaining: animals.into_iter(),
            released: HashSet::new(), encounters: Vec::new(), nursing: Vec::new(),
        });
    }

    pub(super) fn resolve_animals(&mut self, wait: bool) -> bool {
        use std::sync::mpsc::TryRecvError;
        while let Some(pending) = self.pending_animal.take() {
            let result = if wait {
                pending.result.recv().ok()
            } else {
                match pending.result.try_recv() {
                    Ok(result) => Some(result),
                    Err(TryRecvError::Disconnected) => None,
                    Err(TryRecvError::Empty) => {
                        self.pending_animal = Some(pending);
                        return true;
                    }
                }
            };
            let PendingAnimal { pass, change, idle, .. } = *pending;
            match result {
                Some(Ok(())) => {
                    let id = change.id;
                    self.install_animal_change(change);
                    self.animals.running_stress.remove(&id);
                    self.animals.loaded_residents.remove(&id);
                    self.animals.idle.insert(id, idle);
                    self.animals.nursing.remove(&id);
                    self.publish_animal(id, false);
                }
                Some(Err(error)) => eprintln!("saving animal {}: {error}", change.id),
                None => eprintln!("animal writer stopped during simulation"),
            }
            let now = pass.now;
            self.advance_herd(pass);
            if self.pending_animal.is_none() {
                self.finish_after_animals(now);
            }
        }
        false
    }

    fn advance_herd(&mut self, mut pass: AnimalPass) {
        let (now, age, speed) = (pass.now, pass.age, pass.speed);
        while let Some((id, mut record)) = pass.remaining.next() {
            if pass.attempted.contains(&id) {
                continue;
            }
            let Some(species) = self.animals.species.get(&record.kind).cloned() else {
                continue;
            };
            if record.health <= 0.0 || matches!(
                record.place,
                Place::Dead | Place::Item(_) | Place::CarcassItem(_) | Place::Hook(_)
            ) {
                continue;
            }
            let elapsed = (age - record.updated).clamp(0.0, 168.0) as f32;
            if elapsed == 0.0 {
                continue;
            }
            let observed = self.animals.known.values().any(|ids| ids.contains(&id));
            // Capture even a same-hour departure once, without accelerating
            // the rest of the off-screen simulation.
            if !observed && elapsed < 0.5 && !self.animals.loaded_residents.contains(&id) {
                continue;
            }
            let newly_domesticated = record.migration().is_some() && !species.wild
                && matches!(record.place, Place::Ground)
                && pens::area(&self.animals.pens, record.at()).is_some();
            record.domesticated |= newly_domesticated;
            if !observed && record.pen_midnight.is_none() && species.dung.is_some()
                && matches!(record.place, Place::Ground) && !record.is_wild(&species)
                && pens::area(&self.animals.pens, record.at()).is_some()
            {
                record.pen_midnight = Some(pens::next_midnight(record.updated));
            }
            self.advance_animal_age(&mut record, &species, observed);
            let mut track = None;
            let now_at = record.at();
            let mut next = now_at;
            let mut returning = None;
            let hash =
                ((record.id as u64).wrapping_mul(0x9e37_79b1) ^ age.to_bits()).rotate_left(11);
            let mut idle = self.idle_cycle(id, &record, &species, speed, observed, hash);
            let eating_at = self.animals.idle.get(&id).and_then(|state| state.eating_at);
            let grazing = self.animals.idle.get(&id).and_then(|state| state.grazing);
            idle.eating_at = None;
            idle.grazing = None;
            if eating_at.is_some() || grazing.is_some() {
                idle.destination = None;
            }
            let mother = self.nursing_mother(
                id, &record, &species, observed, self.animals.nursing.contains_key(&id),
            );
            let hourly = record.updated.floor() < age.floor();
            if mother.is_some() || self.animals.nursing.values().any(|visit| visit.mother == id) {
                idle = idle::Idle::default();
            }
            if self.animals.flights.contains_key(&id) {
                idle.destination = None;
            } else if observed && record.tied.is_none() && matches!(record.place, Place::Ground) {
                if let Some(&actor) = self.animals.leads.get(&id) {
                    idle = idle::Idle::default();
                    if let Some(step) = self.lead_step(id, actor, &record, now) {
                        next = step;
                        record.direction = if next.0 > now_at.0 { 6 } else if next.0 < now_at.0 {
                            2
                        } else if next.1 > now_at.1 { 4 } else { 0 };
                    }
                } else if let Some(host) = self.return_hutch(&record, &species) {
                    idle = idle::Idle::default();
                    let door = (host.0, host.1 + 1, host.2);
                    if now_at == door {
                        returning = Some(host);
                    } else {
                        let mut route = vermin::Flight::new((door.0, door.1));
                        let mut passable = self.animal_step_checker();
                        if let Some(step) = route.step(now_at, |from, to| {
                            pens::connected(&self.animals.pens, now_at, to) && passable(from, to)
                        }) {
                            next = step;
                            record.direction = if next.0 > now_at.0 { 6 } else if next.0 < now_at.0 {
                                2
                            } else if next.1 > now_at.1 { 4 } else { 0 };
                        }
                    }
                } else if let Some((x, y)) = idle.destination {
                    let (dx, dy) = (x - now_at.0, y - now_at.1);
                    if dx.abs() > dy.abs() {
                        next.0 += dx.signum();
                        record.direction = if dx > 0 { 6 } else { 2 };
                    } else {
                        next.1 += dy.signum();
                        record.direction = if dy > 0 { 4 } else { 0 };
                    }
                }
                // Idle movement must respect the same authored fences and
                // closed gates as a bird walking home. Topology alone covers
                // player-built objects but misses static map edges.
                if next != now_at
                    && self.animal_step_checker()(now_at, next)
                    && !self.water_tile(next)
                    && (if vermin::rat(&record.kind) {
                        self.vermin_free(next)
                    } else {
                        self.site(next).is_some_and(|square| square.room.is_none())
                    })
                {
                    record.position = [next.0 as f32 + 0.5, next.1 as f32 + 0.5, next.2 as f32];
                    if record.is_wild(&species) && !vermin::rat(&record.kind) {
                        let group = record.migration().unwrap_or("deer");
                        if let Some(def) = &self.animals.footstep {
                            let mut roll = Rng::new(hash ^ self.zombie_seed ^ 0x747261636b);
                            track = def.walking.roll(group, self.animals.rules.track_chance, &mut roll)
                                .map(|kind| Track::moving(kind, group, now_at, record.direction, age, &mut roll));
                        }
                    }
                }
            }
            idle.moved = self.animals.flights.contains_key(&id) || record.at() != now_at;
            if !idle.moved || idle.destination == Some((next.0, next.1)) {
                idle.destination = None;
            }
            if observed {
                self.hutch_exposure(&mut record, elapsed);
            }
            let mut trailer_edits = Vec::new();
            let mut exposure = self.predator_hours(&mut record, &species, observed, age);
            if record.health > 0.0 {
                let meals = if observed && matches!(record.place, Place::Trailer(_)) {
                    self.trailer_meals(&mut record, &species, speed, age, mother.is_some())
                } else {
                    None
                };
                if let Some(edits) = meals {
                    // Food and exposure were processed together hour by hour.
                    exposure = 0;
                    trailer_edits = edits;
                } else {
                    self.tick_animal_needs(&mut record, &species, observed, speed, age, idle.sitting);
                }
            }
            if record.health > 0. && self.predator_strikes(&record, &species, age, exposure) {
                if matches!(record.place, Place::Trailer(_)) {
                    // Keep the resident and any consumed cargo in one transaction.
                    record.health = 0.;
                } else {
                    let _ = self.commit_predator_death(id, record, age);
                    continue;
                }
            }
            if record.health > 0. && record.age_days(age) > record.age_days(record.updated) {
                let genes = self
                    .animals
                    .needs
                    .get(&record.id)
                    .copied()
                    .or_else(|| needs::Needs::read(&record, false).ok())
                    .unwrap_or_default();
                self.grow_in_pen(&mut record, &species, genes, age);
            }
            record.updated = age;
            if record.health <= 0.0 {
                if matches!(record.place, Place::Ground) {
                    let _ = self.commit_animal_body(id, record, -1, None, Vec::new());
                } else if self.commit_animal(id, record, &trailer_edits, Vec::new()).is_ok() {
                    self.publish_trailer_meals(&trailer_edits);
                }
                continue;
            }
            // Show the native eat action first. Re-read the shared trough on
            // completion so another animal or a player can take the last portion.
            let can_feed = mother.is_none() && observed && !record.is_wild(&species)
                && matches!(record.place, Place::Ground)
                && !self.animals.leads.contains_key(&id)
                && !self.animals.flights.contains_key(&id);
            let visit = can_feed.then(|| self.animal_trough_visit(&record, &species))
                .flatten()
                .filter(|meal| {
                    if eating_at == Some(meal.at) {
                        true
                    } else {
                        idle.eating_at = Some(meal.at);
                        idle.sitting = false;
                        idle.destination = None;
                        false
                    }
                });
            if let Some(ref trough) = visit {
                record.hunger = (record.hunger - trough.hunger).max(0.0);
                record.thirst = (record.thirst - trough.thirst).max(0.0);
            }
            if observed && !record.is_wild(&species) {
                match record.place {
                    Place::Hutch(_) => self.update_hutch_stress(&mut record, &species, elapsed),
                    Place::Ground => {
                        // IsoAnimal.update decrements petTimer by the same GameTime
                        // multiplier used by the live ground stress calculation.
                        let ticks = elapsed * 120. * self.sandbox.minutes_per_day() as f32;
                        record.pet_timer = (record.pet_timer - ticks).max(0.);
                        self.update_ground_stress(&mut record, &species, elapsed);
                        if let Some(&points) = self.animals.running_stress.get(&id) {
                            self.change_animal_stress(&mut record, points);
                        }
                    }
                    Place::Trailer(durable) => {
                        if let Some(kmh) = self.animal_trailer_speed(durable) {
                            self.update_trailer_stress(&mut record, elapsed, kmh);
                        }
                    }
                    _ => {}
                }
            }
            let due_to_yield = record.thirst < 0.6 && record.hunger < 0.6 && age >= record.yield_at;
            if due_to_yield {
                record.yield_at = age + 24.0;
            }
            record.advance_fertility(&species, age);
            let mating = self.attempt_mating(&mut record, &species, age, hash);
            if let Some(pregnancy) = &mut record.pregnancy {
                pregnancy.advance(age, record.born);
            }
            let mut extra: Vec<_> = mating.into_iter().collect();
            let mut bite = None;
            if can_feed && visit.is_none() && idle.eating_at.is_none()
                && self.can_graze(&record, &species)
            {
                let at = record.at();
                if grazing == Some(at) {
                    let Some(staged) = self.stage_grazing(at, &mut extra) else { continue };
                    record.hunger = (record.hunger - 0.15).max(0.);
                    bite = Some((at, staged));
                } else {
                    idle.grazing = Some(at);
                    idle.sitting = false;
                    idle.destination = None;
                }
            }
            if let Some(ref trough) = visit {
                let Ok(write) = trough.write() else { continue };
                extra.push(write);
            }
            let previous_nest = record.nesting.is_some();
            let Ok(nest_changed) = self.tick_nesting(&mut record, &species, observed, due_to_yield) else {
                continue;
            };
            if let Some(at) = returning {
                record.hutch_slot = self.free_hutch_slots(at).next();
                record.place = Place::Hutch(at);
                record.position = [at.0 as f32 + 0.5, at.1 as f32 + 0.5, at.2 as f32];
            }
            // IsoHutch.checkAnimalExitHutch releases through the main door.
            // Both stock hutches use enterSpot (0, 1). Do not use the egg hatch.
            if let Place::Hutch(at) = record.place {
                if observed && self.hutch_exit_due(&record, &species) && self.hutch_door_open(at)
                    && !pass.released.contains(&at) && nest_changed.is_none() && record.nesting.is_none()
                {
                    let exit = (at.0, at.1 + 1, at.2);
                    if self.site(exit).is_some() && self.animal_topology_allows_standing(exit) {
                        record.place = Place::Ground;
                        record.hutch_slot = None;
                        record.origin = exit;
                        record.position = [exit.0 as f32 + 0.5, exit.1 as f32 + 0.5, exit.2 as f32];
                        pass.released.insert(at);
                    }
                }
            }
            if let Some((at, state)) = &nest_changed {
                let Ok(write) = state.write(*at) else {
                    continue;
                };
                extra.push(write);
            }
            let litter = self.stage_mammal_birth(&record, &species, age);
            if let Some(children) = &litter {
                let Ok(writes) = children
                    .iter()
                    .map(|(_, child)| child.write())
                    .collect::<Result<Vec<_>, _>>()
                else {
                    continue;
                };
                extra.extend(writes);
                if let Some((next, _)) = children.last() {
                    extra.push(StoreWrite::put(
                        Key::Meta(STATE.to_owned()),
                        next.to_be_bytes().to_vec(),
                    ));
                }
                if !children.is_empty() && species.pregnancy_interval > 0 {
                    let scale = [0.01_f32, 0.2, 0.7, 1., 2., 3.][usize::from(self.sandbox.animal_pregnancy_time.clamp(1,6)-1)];
                    record.next_pregnancy = Some(age + 24. * f64::from((species.pregnancy_interval as f32 * scale) as i32));
                }
                self.start_lactation(&mut record, &species, age);
                record.pregnancy = None;
            }
            let tracks = track.as_ref().and_then(|track| {
                if self.animals.tracks.iter().any(|old| old.at == track.at) {
                    return None;
                }
                let mut tracks = self.animals.tracks.clone();
                let removed = (tracks.len() >= 2_000).then(|| tracks.remove(0));
                tracks.push(track.clone());
                let bytes = serde_json::to_vec(&tracks).ok()?;
                extra.push(StoreWrite::put(Key::Meta(TRACK.to_owned()), bytes));
                Some((tracks, removed, track))
            });
            let mut edits = visit
                .as_ref()
                .map_or_else(Vec::new, |trough| trough.edits.clone());
            edits.extend_from_slice(&trailer_edits);
            let dung = if observed && matches!(record.place, Place::Ground) {
                self.due_animal_dung(&mut record, &species, age, &mut edits)
            } else {
                None
            };
            let changed_seat = previous_nest != record.nesting.is_some();
            let consider_attack = observed
                && record.tied.is_none()
                && matches!(record.place, Place::Ground)
                && (!species.female && !self.animals.pens.is_empty()
                    || species.attack_if_stressed && record.stress > 0.8
                    || self.animals.pursuing.contains_key(&id)
                    || species.can_thump
                        && next != now_at
                        && record.at() == now_at
                        && (record.stress >= 0.8 || record.hunger >= 0.9 || record.thirst >= 0.9));
            // Only a routine observed ground update has no related actions
            // to settle. Preserve the inline transaction for all other cases.
            let plain = observed && matches!(record.place, Place::Ground)
                && matches!(self.animals.records.get(&id).map(|old| &old.place), Some(Place::Ground))
                && !consider_attack && !changed_seat && !newly_domesticated
                && mother.is_none() && returning.is_none() && tracks.is_none()
                && litter.is_none() && nest_changed.is_none() && dung.is_none()
                && visit.is_none() && bite.is_none() && edits.is_empty() && extra.is_empty();
            let Ok(change) = self.prepare_animal_change(id, record, &mut extra) else { continue };
            if plain && extra.len() == 1 {
                match self.inventory.queue_animal_refresh(extra[0].clone()) {
                    Ok(Some(result)) => {
                        self.pending_animal = Some(Box::new(PendingAnimal { pass, change, idle, result }));
                        return;
                    }
                    Ok(None) => {}
                    Err(error) => {
                        eprintln!("queueing animal {id}: {error}");
                        continue;
                    }
                }
            }
            if self.inventory.apply_item_edits(&edits, extra).is_ok() {
                self.install_animal_change(change);
                self.animals.running_stress.remove(&id);
                self.publish_trailer_meals(&trailer_edits);
                if observed && matches!(self.animals.records[&id].place, Place::Hutch(_) | Place::Trailer(_)) {
                    self.animals.loaded_residents.insert(id);
                } else {
                    self.animals.loaded_residents.remove(&id);
                }
                if observed && matches!(self.animals.records[&id].place, Place::Ground) {
                    self.animals.idle.insert(id, idle);
                } else {
                    self.animals.idle.remove(&id);
                    self.animals.pursuing.remove(&id);
                }
                if let Some(parent) = mother {
                    if observed || hourly {
                        pass.nursing.push((id, parent, observed));
                    }
                } else {
                    self.animals.nursing.remove(&id);
                }
                if consider_attack {
                    pass.encounters.push((id, next));
                }
                if let Some((at, index, item)) = dung {
                    let body = super::ground_add_packet(
                        self.inventory.world_hours(),
                        at.0,
                        at.1,
                        at.2,
                        index as i32,
                        (0.5, 0.5, 0.0),
                        item,
                    );
                    self.announce_m8_square(at, PacketType::AddItemToMap, body);
                }
                if let Some((at, staged)) = bite {
                    self.finish_grazing(at, staged);
                }
                if let Some(trough) = visit {
                    self.publish_animal_trough_visit(trough);
                }
                if let Some((at, state)) = nest_changed {
                    self.publish_hutch_state(at, state);
                }
                if let Some(children) = litter {
                    if let Some((next, _)) = children.last() {
                        self.animals.next = *next;
                        self.animals.next_relevance = 0;
                    }
                    self.animals.records.extend(children);
                }
                if let Some((tracks, removed, added)) = tracks {
                    self.animals.tracks = tracks;
                    if let Some(track) = removed {
                        self.debug_animal_track(&track, false);
                    }
                    self.debug_animal_track(added, true);
                }
                // Only the full record carries wild status and migration identity.
                if returning.is_some() || newly_domesticated {
                    self.publish_animal_baseline(id);
                } else if observed {
                    self.publish_animal(id, changed_seat);
                }
            }
        }
        // Use the committed herd, so a later copy from the hourly snapshot
        // cannot overwrite the mother's milk or a sibling's earlier draw.
        self.tick_nursing(pass.nursing);
        self.tick_nest_incubation(age);
        let mut encounters = pass.encounters;
        encounters.sort_unstable();
        self.animals.rival_approach.retain(|id, (peer, _)| {
            encounters.binary_search_by_key(id, |e| e.0).is_ok()
                && encounters.binary_search_by_key(peer, |e| e.0).is_ok()
        });
        for (id, proposed) in encounters {
            self.resolve_animal_encounter(id, proposed, now);
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
struct ItemRef(ContainerId, i32);

#[derive(Clone, Debug, PartialEq)]
struct EggTimer {
    remaining: usize,
    end_ms: u64,
}

pub(super) const NEST_STEP_MS: u64 = 10 * timed_action::DURATION_UNIT_MS as u64;

#[derive(Clone, Debug, PartialEq)]
enum Operation {
    Pet,
    PetApplied,
    Feed(ItemRef),
    Water(ItemRef),
    Milk(ItemRef, bool),
    Lure(ItemRef),
    Shear(ItemRef, u64),
    Lead(bool),
    Tie(timed_action::ObjectRef, bool),
    Pickup,
    PutHutch(At),
    Trailer {
        vehicle: i16,
        remove: bool,
        grab: bool,
    },
    Kill,
    KillCarried(i32),
    // Instant gathering is a finite job. Ordinary gathering polls until empty.
    Egg(At, usize, HutchHost, Option<EggTimer>),
    GrabRoost(At, u8, HutchHost),
    Hutch(At, &'static str),
    CleanNest(At, HutchHost, u64),
    CleanHutchFloor(At, ItemRef, ItemRef, Option<ItemRef>),
    Trough(nec_proto::timed_action::ObjectRef, Option<ItemRef>),
    DropCarcass(ItemRef, butchery::FollowUp),
    Bones((i16, u8)),
    Butcher((i16, u8)),
    ButcherHook(butchery::Job),
    PickUpCarcass(i16, u8),
}

#[derive(Clone, Debug, PartialEq)]
pub(super) struct Job {
    id: i16,
    target: Option<(String, Place)>,
    operation: Operation,
    pub duration: i64,
}

impl Job {
    pub(super) fn targets_trough(&self, target: nec_proto::timed_action::ObjectRef) -> bool {
        matches!(&self.operation, Operation::Trough(object, _) if *object == target)
    }

    pub(super) fn set_gather_end(&mut self, end: u64) {
        match &mut self.operation {
            Operation::ButcherHook(hook) => hook.end_ms = end,
            Operation::Egg(_, _, _, Some(timer)) => timer.end_ms = end,
            Operation::CleanNest(_, _, deadline) => *deadline = end,
            _ => {}
        }
    }

    pub(super) fn cleaning_nest(&self) -> Option<(At, HutchHost, u64)> {
        match self.operation {
            Operation::CleanNest(at, host, deadline) => Some((at, host, deadline)),
            _ => None,
        }
    }

    pub(super) fn egg_deadline(&self) -> Option<u64> {
        match &self.operation {
            Operation::Egg(_, _, _, Some(timer)) => Some(timer.end_ms),
            _ => None,
        }
    }

    pub fn first_delay(&self) -> Option<u64> {
        if self.operation == Operation::Pet {
            return Some(3_000);
        }
        self.interval()
    }

    pub fn interval(&self) -> Option<u64> {
        match self.operation {
            Operation::ButcherHook(ref hook) if hook.gathering() => Some(600),
            Operation::Pet => Some(5_000), // remaining duration after pettingFinished
            Operation::Shear(_, interval) => Some(interval),
            Operation::Water(_) => Some(400),
            Operation::CleanHutchFloor(..) => Some(400),
            Operation::Egg(_, _, _, Some(_)) => Some(20),
            Operation::Milk(..) | Operation::Egg(..) => Some(800),
            Operation::Trough(_, Some(_)) => Some(200),
            Operation::Lure(_) => Some(2_000),
            _ => None,
        }
    }

    pub fn handles(kind: &str) -> bool {
        matches!(
            kind,
            "ISPetAnimal"
                | "ISFeedAnimalFromHand"
                | "ISGiveWaterToAnimal"
                | "ISMilkAnimal"
                | "ISLureAnimal"
                | "ISShearAnimal"
                | "ISAttachAnimalToPlayer"
                | "ISAttachAnimalToTree"
                | "ISPickupAnimal"
                | "ISPutAnimalInHutch"
                | "ISHutchGrabAnimal"
                | "ISHutchGrabCorpseAction"
                | "ISAddAnimalInTrailer"
                | "ISRemoveAnimalFromTrailer"
                | "ISKillAnimal"
                | "ISKillAnimalInInventory"
                | "ISHutchGrabEgg"
                | "ISHutchCleanFloor"
                | "ISHutchCleanNest"
                | "ISToggleHutchDoor"
                | "ISToggleHutchEggHatchDoor"
                | "ISAddWaterToTrough"
                | "ISEmptyWaterInTrough"
                | "ISButcherAnimal"
                | "ISGetAnimalBones"
                | "ISDropAnimalCorpseAndThen"
        ) || butchery::Job::handles(kind)
    }
}

impl Game {
    pub(super) fn hutch_occupants(&self, at: At) -> usize {
        self.animals
            .records
            .values()
            .filter(|record| matches!(record.place, Place::Hutch(pos) if pos == at))
            .count()
    }

    fn free_hutch_slots(&self, at: At) -> impl Iterator<Item = u8> {
        let occupied: HashSet<_> = self
            .animals
            .records
            .values()
            .filter(|record| matches!(record.place, Place::Hutch(pos) if pos == at))
            .enumerate()
            .map(|(fallback, record)| record.hutch_slot.unwrap_or(fallback as u8))
            .collect();
        (0..20).filter(move |slot| !occupied.contains(slot))
    }

    fn get_carried_animal(&self, actor: i16) -> Option<i16> {
        let hands = self.hands.get(&actor)?;
        self.animals
            .records
            .iter()
            .find_map(|(&id, record)| match record.place {
                Place::Item(item) if item == hands.0 || item == hands.1 => Some(id),
                _ => None,
            })
    }

    pub(super) fn prepare_animal_action(
        &mut self,
        actor: i16,
        request: &TimedRequest,
    ) -> Result<Job, &'static str> {
        let args = timed_action::arguments(&request.arguments)
            .map_err(|_| "invalid animal action arguments")?;
        let named = |name| Argument::named(&args, name);
        let item = |key| -> Option<ItemRef> {
            let Argument::Item(container, id) = named(key)? else {
                return None;
            };
            let mut container = container.clone();
            self.resolve_container_player(actor, &mut container);
            Some(ItemRef(container, *id))
        };
        let mut id = match named("animal") {
            Some(Argument::Animal(id)) => *id,
            Some(Argument::Item(_, item)) => self
                .animals
                .records
                .iter()
                .find_map(|(&id, record)| {
                    matches!(record.place, Place::Item(id) if id == *item).then_some(id)
                })
                .unwrap_or(-1),
            _ => -1,
        };
        let vehicle = || match named("vehicle") {
            Some(Argument::Vehicle(id)) => Some(*id),
            _ => None,
        };
        let hutch = || {
            let Some(Argument::Object(object)) = named("hutch") else {
                return Err("hutch is missing");
            };
            let at = (object.x, object.y, i32::from(object.z));
            self.hutch_host(at)
                .filter(|(index, _)| *index as i16 == object.index)
                .map(|_| at)
                .ok_or("hutch is unavailable")
        };
        let required = |key| item(key).ok_or("missing husbandry equipment");
        let (operation, time) = match request.kind.as_str() {
            "ISPetAnimal" => (Operation::Pet, 400),
            "ISFeedAnimalFromHand" => (Operation::Feed(required("food")?), 150),
            "ISGiveWaterToAnimal" => (Operation::Water(required("item")?), 40),
            "ISMilkAnimal" => {
                let all = named("all").and_then(Argument::boolean).unwrap_or(false);
                // The context menu passes nil for All. The radial menu can supply a bucket.
                let bucket = match item("bucket") {
                    Some(bucket) => bucket,
                    None if all => self.first_milk_container(actor, id)?,
                    None => return Err("missing husbandry equipment"),
                };
                (Operation::Milk(bucket, all), 40)
            }
            "ISLureAnimal" => (Operation::Lure(required("item")?), 100),
            "ISShearAnimal" => {
                let tool = required("shear")?;
                let period = self.shear_period(actor, id, &tool)?;
                (Operation::Shear(tool, period), 0)
            }
            "ISAttachAnimalToPlayer" => (
                Operation::Lead(named("remove").and_then(Argument::boolean).unwrap_or(false)),
                30,
            ),
            "ISAttachAnimalToTree" => {
                let Some(Argument::Object(tree)) = named("tree") else {
                    return Err("tree target missing");
                };
                (
                    Operation::Tie(
                        *tree,
                        named("remove").and_then(Argument::boolean).unwrap_or(false),
                    ),
                    30,
                )
            }
            "ISPickupAnimal" => (Operation::Pickup, 30),
            "ISPutAnimalInHutch" => {
                id = self.get_carried_animal(actor).ok_or("animal is not held")?;
                (Operation::PutHutch(hutch()?), 40)
            }
            "ISHutchGrabAnimal" | "ISHutchGrabCorpseAction" => {
                let at = hutch()?;
                let index = named("index")
                    .and_then(Argument::number)
                    .filter(|n| n.is_finite() && n.fract() == 0.0 && (0.0..20.0).contains(n))
                    .ok_or("invalid hutch animal index")? as usize;
                id = self
                    .animals
                    .records
                    .iter()
                    .filter(|(_, record)| matches!(record.place, Place::Hutch(pos) if pos == at))
                    .enumerate()
                    .find_map(|(fallback, (&id, record))| {
                        (record.nesting.is_none() && usize::from(record.hutch_slot.unwrap_or(fallback as u8)) == index)
                            .then_some(id)
                    })
                    .ok_or("animal is no longer in this hutch")?;
                if request.kind == "ISHutchGrabCorpseAction" {
                    // The client serializes the character, slot and hutch only.
                    // Bind the actual resident now, before the timed action runs.
                    let Some(Argument::Player(player, slot)) = named("character") else {
                        return Err("missing hutch keeper");
                    };
                    if args.len() != 3 || *player != actor
                        || self.slots.get(&actor).copied() != Some(i16::from(*slot))
                    {
                        return Err("invalid hutch keeper");
                    }
                    let host = self.hutch_identity(at).ok_or("hutch is unavailable")?;
                    self.check_roost_carcass(actor, id, at, index as u8, host)?;
                    (Operation::GrabRoost(at, index as u8, host), 100)
                } else {
                    (Operation::Pickup, 150)
                }
            }
            "ISAddAnimalInTrailer" => (
                Operation::Trailer {
                    vehicle: vehicle().ok_or("trailer missing")?,
                    remove: false,
                    grab: false,
                },
                80,
            ),
            "ISRemoveAnimalFromTrailer" => (
                Operation::Trailer {
                    vehicle: vehicle().ok_or("trailer missing")?,
                    remove: true,
                    grab: named("grab").and_then(Argument::boolean).unwrap_or(false),
                },
                80,
            ),
            "ISKillAnimal" => (Operation::Kill, 80),
            "ISKillAnimalInInventory" => {
                let Some(Argument::Player(player, slot)) = named("character") else {
                    return Err("missing animal caretaker");
                };
                let Some(ItemRef(ContainerId::PlayerInventory { player: owner }, item_id)) = item("animalItem") else {
                    return Err("missing carried animal");
                };
                if *player != actor || owner != actor || self.slots.get(&actor) != Some(&i16::from(*slot)) {
                    return Err("invalid animal caretaker");
                }
                id = self.animals.records.iter().find_map(|(&id, record)| {
                    (record.place == Place::Item(item_id)).then_some(id)
                }).ok_or("unknown carried animal")?;
                (Operation::KillCarried(item_id), 80)
            }
            "ISHutchGrabEgg" => {
                let [(Argument::Text(character), Argument::Player(player, slot)), (Argument::Text(nestbox), Argument::NestBox(nest)), (Argument::Text(hutch_key), Argument::Object(_))] =
                    args.as_slice()
                else {
                    return Err("invalid stock egg collection arguments");
                };
                if (character.as_str(), nestbox.as_str(), hutch_key.as_str())
                    != ("character", "nestbox", "hutch")
                    || *player != actor
                    || self.slots.get(&actor).copied() != Some(i16::from(*slot))
                {
                    return Err("invalid stock egg collection arguments");
                }
                if !(0..4).contains(nest) {
                    return Err("invalid egg nest index");
                }
                let nest = *nest as usize;
                let at = hutch()?;
                let host = self.hutch_identity(at).ok_or("hutch is unavailable")?;
                let state = self.check_collect_nest_egg(actor, at, nest, host)?;
                // ISHutchGrabEgg:getDuration uses one unit per egg plus five
                // units of padding. serverStart still schedules separate events.
                let count = self.instant_actions_enabled(actor).then_some(state.eggs[nest].len());
                let timer = count.map(|remaining| EggTimer { remaining, end_ms: 0 });
                (Operation::Egg(at, nest, host, timer), count.map_or(40, |n| n as i64 + 5))
            }
            "ISHutchCleanFloor" => (
                Operation::CleanHutchFloor(
                    hutch()?,
                    required("water")?,
                    required("mop")?,
                    item("bleach"),
                ),
                150,
            ),
            "ISHutchCleanNest" => {
                let at = hutch()?;
                let dirt = self.hutch_nest_dirt(at);
                if dirt <= 0. || !self.near_site(actor, at, 3.0)
                    || !self.house_interaction_allowed(actor, at.0, at.1)
                {
                    return Err("nest is clean or out of reach");
                }
                let host = self.hutch_identity(at).ok_or("missing nest host")?;
                (Operation::CleanNest(at, host, 0), (dirt * 10.) as i64 + 5)
            }
            "ISToggleHutchDoor" => (Operation::Hutch(hutch()?, "door"), 20),
            "ISToggleHutchEggHatchDoor" => (Operation::Hutch(hutch()?, "hatch"), 30),
            "ISAddWaterToTrough" | "ISEmptyWaterInTrough" => {
                let Some(Argument::Object(object)) = named("objectTo").or_else(|| named("object"))
                else {
                    return Err("trough reference missing");
                };
                if self.timed.iter().any(|action| {
                    matches!(&action.effect, super::Effect::FluidEmpty(job) if job.targets_trough(*object))
                        || matches!(&action.effect, super::Effect::FluidTransfer(job) if job.targets_trough(*object))
                }) {
                    return Err("feeding trough already being emptied");
                }
                let source = if request.kind == "ISAddWaterToTrough" {
                    Some(required("itemFrom")?)
                } else {
                    None
                };
                (Operation::Trough(*object, source), 40)
            }
            "ISGrabCorpseAction" => {
                let Some(Argument::Corpse(body, kind)) = named("corpseBody") else {
                    return Err("animal carcass missing");
                };
                self.find_butchery_body(actor, (*body, *kind))
                    .ok_or("animal carcass is unavailable")?;
                (Operation::PickUpCarcass(*body, *kind), 5)
            }
            "ISDropAnimalCorpseAndThen" | "ISGetAnimalBones" => {
                if !matches!(named("character"), Some(Argument::Player(who, 0)) if self.wire_player_is(actor, *who)) {
                    return Err("wrong carcass actor");
                }
                if request.kind == "ISGetAnimalBones" {
                    let Some(Argument::Corpse(body, kind)) = named("body") else {
                        return Err("missing animal skeleton");
                    };
                    let identity = (*body, *kind);
                    self.check_animal_bones(actor, identity)?;
                    (Operation::Bones(identity), 150)
                } else {
                    let source = item("item").ok_or("missing carried body")?;
                    let next = match named("andThen") {
                        Some(Argument::Text(s)) if s == "butcher" => butchery::FollowUp::Butcher,
                        Some(Argument::Text(s)) if s == "getBones" => butchery::FollowUp::Bones,
                        _ => return Err("invalid carcass action"),
                    };
                    self.check_carcass_drop(actor, &source, next)?;
                    (Operation::DropCarcass(source, next), 10)
                }
            }
            "ISButcherAnimal" => {
                let Some(Argument::Corpse(body, kind)) = named("body") else {
                    return Err("animal corpse missing");
                };
                let identity = (*body, *kind);
                self.find_butchery_body(actor, identity)
                    .ok_or("animal corpse not nearby")?;
                let skill = self
                    .bodies
                    .get(&actor)
                    .map_or(0, |b| i64::from(b.condition.skill_level("Butchering")));
                (Operation::Butcher(identity), 900 - 20 * skill)
            }
            _ if butchery::Job::handles(&request.kind) => {
                let (job, time) = self.prepare_butchery(actor, &request.kind, &args)?;
                (Operation::ButcherHook(job), time)
            }
            _ => return Err("unknown animal action"),
        };
        if id < 0
            && !matches!(
                operation,
                Operation::Egg(..)
                    | Operation::Hutch(..)
                    | Operation::CleanNest(..)
                    | Operation::CleanHutchFloor(..)
                    | Operation::Butcher(..)
                    | Operation::Bones(..)
                    | Operation::DropCarcass(..)
                    | Operation::ButcherHook(..)
                    | Operation::PickUpCarcass(..)
                    | Operation::Trough(..)
            )
        {
            return Err("animal identity missing");
        }
        // Check need when accepting a keeper's action. Another keeper may
        // satisfy it before this action's completion or first water event.
        if let Some(record) = self.animals.records.get(&id) {
            match &operation {
                Operation::Water(_) if record.thirst <= 0. => return Err("animal is not thirsty"),
                Operation::Feed(_) if record.hunger <= 0. => {
                    return Err("animal is full")
                }
                _ => {}
            }
        }
        let mut job = Job {
            id,
            target: self
                .animals
                .records
                .get(&id)
                .map(|record| (record.kind.clone(), record.place.clone())),
            operation,
            duration: time * 20,
        };
        if job.interval().is_some() && !matches!(job.operation,
            Operation::ButcherHook(_) | Operation::Pet | Operation::Egg(_, _, _, Some(_)))
        {
            job.duration = -1;
        }
        Ok(job)
    }

    pub(super) fn cancel_animal_action(&mut self, job: &Job) {
        if let Operation::ButcherHook(hook) = &job.operation {
            self.stop_gathering(hook);
        }
    }

    pub(super) fn advance_animal_action(
        &mut self,
        actor: i16,
        job: &mut Job,
    ) -> Result<bool, &'static str> {
        if job.operation == Operation::Pet {
            self.finish_animal_action(actor, job.clone())?;
            job.operation = Operation::PetApplied;
            return Ok(true);
        }
        if let Operation::ButcherHook(ref mut hook) = job.operation {
            let result = if self.now_ms() >= hook.end_ms {
                Ok(false)
            } else {
                self.gather_blood_tick(actor, hook)
            };
            if result != Ok(true) {
                self.stop_gathering(hook);
            }
            return result;
        }
        if let Operation::Lure(ref bait) = job.operation {
            return self.lure_animal(actor, job.id, bait);
        }
        if let Operation::CleanHutchFloor(at, ref water, ref mop, ref bleach) = job.operation {
            return self.clean_hutch_floor(
                actor,
                at,
                (&water.0, water.1),
                (&mop.0, mop.1),
                bleach.as_ref().map(|source| (&source.0, source.1)),
            );
        }
        if let Operation::Milk(ref mut bucket, all) = job.operation {
            if self.milk_breaks(actor, job.id) {
                self.finish_animal_action(actor, job.clone())?;
                return Ok(false);
            }
            if !self.prepare_milk_bucket(actor, job.id, bucket, all)? {
                return Ok(false);
            }
        }
        self.finish_animal_action(actor, job.clone())?;
        if let Operation::Egg(_, _, _, Some(timer)) = &mut job.operation {
            timer.remaining -= 1;
            if timer.remaining == 0 { return Ok(false); }
        }
        let more = match &job.operation {
            Operation::Shear(tool, _) => !self.animals.flights.contains_key(&job.id)
                && self.shear_period(actor, job.id, tool).is_ok(),
            Operation::Egg(at, nest, host, _) => self
                .check_collect_nest_egg(actor, *at, *nest, *host)
                .is_ok(),
            Operation::Water(source) => {
                self.animals
                    .records
                    .get(&job.id)
                    .is_some_and(|record| record.thirst > 0.0)
                    && self
                        .own_inventory_item(actor, &source.0, source.1)
                        .and_then(|item| self.inventory_fluid(&item))
                        .is_some_and(|fluid| fluid.amount() > 0.0)
            }
            Operation::Milk(bucket, all) => {
                let mut next = bucket.clone();
                if self.prepare_milk_bucket(actor, job.id, &mut next, *all)? {
                    job.operation = Operation::Milk(next, *all);
                    true
                } else {
                    false
                }
            }
            Operation::Trough(object, Some(source)) => {
                self.trough_has_space(*object)
                    && self
                        .own_inventory_item(actor, &source.0, source.1)
                        .and_then(|item| self.inventory_fluid(&item))
                        .is_some_and(|fluid| fluid.amount() > 0.0)
            }
            _ => false,
        };
        Ok(more)
    }

    fn first_milk_container(&mut self, actor: i16, animal: i16) -> Result<ItemRef, &'static str> {
        let record = self.animals.records.get(&animal).ok_or("animal missing")?;
        let kind = milk_kind(&record.kind);
        let bag = ContainerId::PlayerInventory { player: actor };
        // Stock getFirstAvailableFluidContainer includes full containers of this
        // milk type. ISMilkAnimal then looks for room only in that item type.
        let items = self
            .inventory
            .items_in(&bag)
            .map_err(|_| "inventory unavailable")?;
        let first = items
            .iter()
            .find(|item| {
                self.inventory_fluid(item).is_some_and(|fluid| {
                    fluid.amount() == 0.0 || fluid.ingredients().all(|(name, _)| name == Some(kind))
                })
            })
            .ok_or("no compatible milk container")?;
        Ok(ItemRef(bag, first.id()))
    }

    fn prepare_milk_bucket(
        &mut self,
        actor: i16,
        animal: i16,
        bucket: &mut ItemRef,
        all: bool,
    ) -> Result<bool, &'static str> {
        let record = self.animals.records.get(&animal).ok_or("animal missing")?;
        let species = self
            .animals
            .species
            .get(&record.kind)
            .ok_or("species missing")?;
        if species.milk <= 0.0 {
            return Err("species cannot be milked");
        }
        if record.milk < 0.1 || !matches!(record.kind.as_str(), "cow" | "ewe") {
            return Ok(false);
        }
        let fluid_type = milk_kind(&record.kind);
        let eligible = |fluid: FluidContainer| {
            fluid.amount() < fluid.capacity()
                && fluid
                    .ingredients()
                    .all(|(kind, _)| kind == Some(fluid_type))
        };
        let item = self
            .own_inventory_item(actor, &bucket.0, bucket.1)
            .ok_or("milk bucket no longer owned")?;
        if self.inventory_fluid(&item).is_some_and(eligible) {
            return Ok(true);
        }
        let item = if all {
            let first = self.first_milk_container(actor, animal)?;
            self.own_inventory_item(actor, &first.0, first.1)
                .ok_or("milk container missing")?
        } else {
            item
        };
        let container = ContainerId::PlayerInventory { player: actor };
        let items = self
            .inventory
            .items_in(&container)
            .map_err(|_| "milking containers unavailable")?;
        let replacement = items.into_iter().find(|candidate| {
            item.registry_id() == candidate.registry_id()
                && self.inventory_fluid(candidate).is_some_and(eligible)
        });
        if let Some(candidate) = replacement {
            *bucket = ItemRef(container, candidate.id());
            return Ok(true);
        }
        Ok(false)
    }

    fn lure_animal(&mut self, actor: i16, id: i16, bait: &ItemRef) -> Result<bool, &'static str> {
        let item = self
            .own_inventory_item(actor, &bait.0, bait.1)
            .ok_or("missing lure item")?;
        if self.dead.contains(&actor)
            || self.hands.get(&actor).is_none_or(|hands| hands.0 != bait.1)
            || !self.animal_feed(&item)
        {
            return Err("animal lure needs a suitable held item");
        }
        let mut record = self
            .animals
            .records
            .get(&id)
            .cloned()
            .ok_or("animal missing")?;
        let at = record.at();
        if !matches!(record.place, Place::Ground)
            || record.tied.is_some()
            || self
                .animals
                .leads
                .get(&id)
                .is_some_and(|holder| *holder != actor)
            || !self.near_site(actor, at, 12.0)
            || !self.house_interaction_allowed(actor, at.0, at.1)
        {
            return Err("animal cannot be lured");
        }
        if self.near_site(actor, at, 2.0) {
            return Ok(false);
        }
        let (x, y, _) = self.positions[&actor];
        let dx = (x - record.position[0]).signum() as i32;
        let dy = (y - record.position[1]).signum() as i32;
        let step = [
            (at.0 + dx, at.1 + dy, at.2),
            (at.0 + dx, at.1, at.2),
            (at.0, at.1 + dy, at.2),
        ]
        .into_iter()
        .find(|&tile| {
            tile != at
                && self.site(tile).is_some_and(|site| site.room.is_none())
                && self.house_interaction_allowed(actor, tile.0, tile.1)
                && !self.water_tile(tile)
                && self.objects_on_site(tile).is_empty()
        });
        if let Some(tile) = step {
            record.position = [tile.0 as f32 + 0.5, tile.1 as f32 + 0.5, tile.2 as f32];
            self.commit_animal(id, record, &[], Vec::new())?;
            self.publish_animal(id, false);
            Ok(!self.near_site(actor, tile, 2.0))
        } else {
            Ok(false)
        }
    }

    fn animal_feed(&self, item: &ItemRecord) -> bool {
        self.inventory
            .catalog()
            .info(item.registry_id())
            .is_some_and(|info| {
                info.script.tags.iter().any(|tag| tag == "base:animalfeed")
                    || [
                        "AnimalFeed",
                        "Hay",
                        "Grass",
                        "Maize",
                        "Corn",
                        "Apple",
                        "Carrot",
                        "Wheat",
                        "Egg",
                        "Worm",
                        "Broccoli",
                    ]
                    .iter()
                    .any(|name| info.full_type.contains(name))
            })
    }

    fn check_roost_carcass(
        &self, actor: i16, id: i16, at: At, index: u8, host: HutchHost,
    ) -> Result<(), &'static str> {
        let record = self.animals.records.get(&id).ok_or("missing resident")?;
        if self.dead.contains(&actor)
            || !self.near_site(actor, at, 3.5)
            || !self.house_interaction_allowed(actor, at.0, at.1)
            || self.hutch_identity(at) != Some(host)
            || !self.hutch_door_open(at)
            || !self.animals.known.get(&actor).is_some_and(|known| known.contains(&id))
            || record.place != Place::Hutch(at)
            || record.nesting.is_some()
            || record.hutch_slot != Some(index)
            || record.health != 0.
        {
            return Err("roost carcass unavailable");
        }
        Ok(())
    }

    pub(super) fn finish_animal_action(
        &mut self,
        actor: i16,
        job: Job,
    ) -> Result<(), &'static str> {
        if self.dead.contains(&actor) {
            return Err("actor is dead");
        }
        match job.operation {
            Operation::PetApplied => return Ok(()),
            Operation::DropCarcass(source, next) => return self.drop_carcass(actor, source, next),
            Operation::Bones(identity) => return self.take_animal_bones(actor, identity),
            Operation::Butcher(identity) => return self.butcher_animal(actor, identity),
            Operation::ButcherHook(hook) => return self.finish_butchery(actor, hook),
            Operation::PickUpCarcass(body, kind) => {
                return self.pick_up_carcass(actor, (body, kind));
            }
            _ => {}
        }
        if let Operation::Hutch(at, kind) = job.operation {
            return self.hutch_change(actor, at, kind);
        }
        if let Operation::Trough(object, source) = job.operation {
            return self.finish_trough_water(
                actor,
                object,
                source.map(|ItemRef(container, id)| (container, id)),
            );
        }
        if let Operation::Egg(at, nest, host, _) = job.operation {
            return self.collect_nest_egg(actor, at, nest, host);
        }
        let id = job.id;
        let mut record = self
            .animals
            .records
            .get(&id)
            .cloned()
            .ok_or("unknown animal")?;
        if job
            .target
            .as_ref()
            .is_some_and(|(kind, place)| record.kind != *kind || record.place != *place)
        {
            return Err("animal kind or ownership changed during the action");
        }
        let species = self
            .animals
            .species
            .get(&record.kind)
            .cloned()
            .ok_or("unknown animal species")?;
        if let Operation::GrabRoost(at, index, host) = job.operation {
            self.check_roost_carcass(actor, id, at, index, host)?;
            record.hutch_slot = None;
            record.forced_hutch = None;
            return self.commit_animal_body(id, record, actor, Some(DeathFeedback::Roost(at)), vec![]);
        }
        if let Operation::KillCarried(item_id) = job.operation {
            let source = ContainerId::PlayerInventory { player: actor };
            if record.place != Place::Item(item_id) || record.health <= 0.0
                || self.own_inventory_item(actor, &source, item_id).is_none()
            {
                return Err("animal is no longer carried");
            }
            let &(x, y, z) = self.positions.get(&actor).ok_or("missing caretaker position")?;
            record.position = [x, y, z];
            let name = self.animals.full_name(&record, &species);
            self.commit_animal_body(id, record, actor, Some(DeathFeedback::Carried(item_id)), Vec::new())?;
            self.announce_animal_death(actor, &name);
            return Ok(());
        }
        let at = record.at();
        let previous_hutch = match record.place {
            Place::Hutch(at) => Some(at),
            _ => None,
        };
        let previous_trailer = match record.place {
            Place::Trailer(durable) => Some(durable),
            _ => None,
        };
        let carried = if let Place::Item(item) = record.place {
            self.own_inventory_item(actor, &ContainerId::PlayerInventory { player: actor }, item)
        } else {
            None
        };
        let trailer_care = matches!(job.operation, Operation::Feed(_) | Operation::Water(_))
            && matches!(record.place, Place::Trailer(_));
        let trailer_ok = match (record.place.clone(), &job.operation) {
            (Place::Trailer(durable), _) if trailer_care => self
                .vehicle_for_animal(actor, durable)
                .filter(|&runtime| self.animal_trailer(actor, runtime).is_some())
                .and_then(|runtime| self.animal_trailer_entry(runtime))
                .is_some_and(|entry| self.near_site(actor, entry, 2.0)),
            (
                Place::Trailer(durable),
                Operation::Trailer {
                    vehicle: runtime,
                    remove: true,
                    ..
                },
            ) => self
                .animal_trailer(actor, *runtime)
                .is_some_and(|(id, _, _)| id == durable),
            (Place::Trailer(_), _) => false,
            _ => true,
        };
        if !trailer_ok
            || (record.health <= 0.0 && (previous_trailer.is_none() || trailer_care))
            || !self.house_interaction_allowed(actor, at.0, at.1)
            || (!self.near_site(actor, at, 3.5)
                && !trailer_care
                && carried.is_none()
                && !matches!(
                    (&record.place, &job.operation),
                    (Place::Trailer(_), Operation::Trailer { remove: true, .. })
                        | (Place::Ground, Operation::Trailer { remove: false, .. })
                ))
        {
            return Err("animal is no longer available");
        }
        let mut edits = Vec::new();
        let main = ContainerId::PlayerInventory { player: actor };
        let mut lead = None;
        let mut tree_update = None;
        let mut grip = None;
        let mut promoted = false;
        let mut trailer_arrival = false;
        let mut native_trailer_landing = false;
        match job.operation {
            Operation::Pet if !record.is_wild(&species) => return self.pet_animal(actor, id, record),
            Operation::Feed(source) => return self.hand_care(actor, id, record, &species, source, false),
            Operation::Water(source) => return self.hand_care(actor, id, record, &species, source, true),
            Operation::Milk(bucket, _) => return self.milk_once(actor, id, record, &species, bucket),
            Operation::Shear(tool, _) => return self.shear_once(actor, id, record, &tool),
            Operation::Lead(remove) if record.place == Place::Ground => {
                if remove {
                    if self.animals.leads.get(&id) != Some(&actor) {
                        return Err("actor does not own the lead");
                    }
                    lead = Some(false);
                } else {
                    if self.animals.leads.contains_key(&id) || record.tied.is_some() {
                        return Err("animal is already attached");
                    }
                    let cheat = self.player_animal_cheat(actor);
                    if !species.can_lead && !cheat {
                        return Err("animal cannot be led");
                    }
                    let rope = if cheat {
                        self.lead_ropes(actor).first().copied().unwrap_or(-1)
                    } else {
                        self.available_lead(actor).ok_or("animal lead is unavailable")?
                    };
                    let secondary = self.hands.get(&actor).map_or(-1, |h| h.1);
                    grip = Some((rope, secondary));
                    record.tied = None;
                    lead = Some(true);
                }
            }
            Operation::Tie(tree, remove) if record.place == Place::Ground => {
                if !species.can_lead && !self.player_animal_cheat(actor) {
                    return Err("animal cannot be tethered");
                }
                grip = self.prepare_tree_lead(actor, id, tree, remove, &mut record, &mut edits)?;
                tree_update = Some((!remove).then_some(tree));
                lead = Some(remove);
            }
            Operation::Pickup
                if species.weight < 20.0
                    && carried.is_none()
                    && !matches!(record.place, Place::Item(_)) =>
            {
                let (item_id, edit) = self.carry_animal(actor, id, &mut record, &species)?;
                edits.push(edit);
                grip = Some((item_id, item_id));
                lead = Some(false);
            }
            Operation::PutHutch(at)
                if matches!(
                    species.kind.as_str(),
                    "hen" | "cockerel" | "chick" | "turkeyhen" | "gobblers" | "turkeypoult"
                ) =>
            {
                let item = carried.ok_or("animal inventory item is missing")?;
                if !self.hutch_can_accept(at, &species.kind)
                    || !self.near_site(actor, at, 3.0)
                    || !self.house_interaction_allowed(actor, at.0, at.1)
                {
                    return Err("hutch is not eligible");
                }
                record.hutch_slot = Some(self.free_hutch_slots(at).next().ok_or("hutch is full")?);
                record.place = Place::Hutch(at);
                record.position = [at.0 as f32 + 0.5, at.1 as f32 + 0.5, at.2 as f32];
                edits.push(ItemEdit {
                    container: main.clone(),
                    remove: Some(item.id()),
                    insert: None,
                });
                grip = Some((-1, -1));
            }
            Operation::Trailer {
                vehicle,
                remove,
                grab,
            } => {
                let (durable, position, capacity) = self
                    .animal_trailer(actor, vehicle)
                    .ok_or("vehicle is not an available trailer")?;
                if remove && !matches!(record.place, Place::Trailer(id) if id == durable) {
                    return Err("animal is not in the named trailer");
                }
                if !remove {
                    let holder = self.animals.leads.get(&id).copied();
                    match record.place {
                        Place::Ground if holder.is_none_or(|owner| owner == actor)
                            && record.tied.is_none()
                            && self.trailer_reaches_animal(vehicle, at, holder == Some(actor)) => {}
                        Place::Item(_) if carried.is_some() => {}
                        _ => return Err("trailer cannot carry this animal"),
                    }
                    record.position = position;
                    record.place = Place::Trailer(durable);
                    promoted = self.stage_animal_maturity(&mut record);
                    trailer_arrival = true;
                    let admission = self
                        .animals
                        .species
                        .get(&record.kind)
                        .ok_or("unknown animal species")?;
                    let occupied: f32 = self
                        .animals
                        .records
                        .values()
                        .filter(|other| matches!(other.place, Place::Trailer(id) if id == durable))
                        .filter_map(|other| {
                            self.animals
                                .species
                                .get(&other.kind)
                                .map(|kind| other.trailer_size(kind))
                        })
                        .sum();
                    if occupied + record.trailer_size(admission) > capacity {
                        return Err("trailer cannot carry this animal");
                    }
                    lead = Some(false);
                    if let Some(item) = carried {
                        edits.push(ItemEdit {
                            container: main.clone(),
                            remove: Some(item.id()),
                            insert: None,
                        });
                        grip = Some(self.hands_after_edits(actor, &edits));
                    }
                } else if grab && record.health > 0.0 {
                    if species.weight >= 20.0 {
                        return Err("animal is too heavy to carry");
                    }
                    let (item_id, edit) = self.carry_animal(actor, id, &mut record, &species)?;
                    edits.push(edit);
                    grip = Some((item_id, item_id));
                } else {
                    let at = super::topology::position_square(position)
                        .ok_or("trailer square invalid")?;
                    let entry = self
                        .animal_trailer_entry(vehicle)
                        .filter(|&at| self.supports_ground_newborn(at));
                    let place = entry
                        .or_else(|| {
                            [(at.0 + 2, at.1, at.2), (at.0 - 2, at.1, at.2)]
                                .into_iter()
                                .find(|&at| self.supports_ground_newborn(at))
                        })
                        .ok_or("no valid unload square")?;
                    record.position = [place.0 as f32 + 0.5, place.1 as f32 + 0.5, place.2 as f32];
                    if record.health <= 0.0 {
                        if grab && species.weight >= 20.0 {
                            return Err("animal is too heavy to carry");
                        }
                        if !self.house_interaction_allowed(actor, place.0, place.1) {
                            return Err("unload square is protected");
                        }
                        return self.commit_animal_body(
                            id, record, actor, Some(DeathFeedback::Trailer { durable, grab }), Vec::new(),
                        );
                    }
                    record.place = Place::Ground;
                    promoted = self.stage_animal_maturity(&mut record);
                    native_trailer_landing = entry.is_some() && !promoted;
                }
            }
            Operation::Kill if matches!(record.place, Place::Ground) => {
                // ISKillAnimal.canKillAnimal validates the live positions at completion.
                if !self.positions.get(&actor).is_some_and(|&(x, y, _)| {
                    (x - record.position[0]).powi(2) + (y - record.position[1]).powi(2) <= 4.0
                }) {
                    return Err("animal moved out of reach");
                }
                let name = self.animals.full_name(&record, &species);
                // Stock credits the caretaker in chat, but the timed action
                // sets animal health directly. Packet 64 has no attacker.
                self.kill_animal(id, -1)?;
                self.announce_animal_death(actor, &name);
                return Ok(());
            }
            _ => return Err("species or current state does not support this action"),
        }
        let next_hutch = match record.place {
            Place::Hutch(at) => Some(at),
            _ => None,
        };
        let hutch_grip_observers =
            (grip.is_some() && previous_hutch.is_some() && previous_hutch != next_hutch)
                .then(|| self.known_animal_recipients(id));
        let mut writes: Vec<_> = promoted
            .then(|| self.world_age_write())
            .into_iter()
            .collect();
        let atomic_grip = grip.filter(|_| {
            previous_trailer.is_some() || trailer_arrival || lead == Some(true) || tree_update.is_some()
        });
        if let Some(hands) = atomic_grip {
            writes.push(
                self.hand_profile_write(actor, hands)
                    .map_err(|_| "animal handler hand state is unavailable")?,
            );
        }
        self.commit_animal(id, record, &edits, writes)?;
        let trailer_observers = previous_trailer.map(|durable| {
            self.publish_trailer_departure(id, durable, actor, native_trailer_landing)
        });
        if let Some(tree) = tree_update {
            self.publish_tree_lead(id, actor, tree);
        }
        if let Some(tethered) = lead {
            self.change_lead(id, tethered.then_some(actor));
        }
        self.publish_item_edits(actor, edits);
        if let Some(grip) = grip {
            self.set_hotbar_aware_hands(actor, grip);
            if atomic_grip.is_none() {
                self.save_profile(actor);
            }
            if let Some(mut observers) = hutch_grip_observers.or(trailer_observers) {
                if !observers.contains(&actor) {
                    observers.push(actor);
                }
                for observer in observers {
                    self.send_equip(actor, Target::Player(observer));
                }
            } else {
                self.send_equip(actor, Target::Near);
            }
        }
        if let Some(at) = next_hutch.filter(|at| Some(*at) != previous_hutch) {
            let _ = self.hutch_change(actor, at, "settle");
        } else if let Some(at) = previous_hutch {
            self.publish_hutch(at);
        }
        if promoted || trailer_arrival {
            self.publish_animal_baseline(id);
        } else if previous_trailer.is_none() {
            self.publish_animal(id, true);
        }
        self.animals.next_relevance = 0;
        Ok(())
    }

    fn carry_animal(
        &mut self,
        actor: i16,
        id: i16,
        record: &mut Record,
        species: &Species,
    ) -> Result<(i32, ItemEdit), &'static str> {
        let item = self.animal_inventory_item(id, record, species)?;
        let item_id = item.id();
        Ok((
            item_id,
            ItemEdit {
                container: ContainerId::PlayerInventory { player: actor },
                remove: None,
                insert: Some(item),
            },
        ))
    }

    fn animal_inventory_item(
        &mut self,
        id: i16,
        record: &mut Record,
        species: &Species,
    ) -> Result<ItemRecord, &'static str> {
        let registry = self
            .inventory
            .catalog()
            .lookup("Base.Animal")
            .ok_or("animal item registry missing")?;
        let item_id = self.inventory.allocate_container_id();
        if record.migration().is_some() && !species.wild {
            record.domesticated = true;
        }
        record.place = Place::Item(item_id);
        record.hutch_slot = None;
        let view = record.view_at(id, species, Location::Carried, self.world_age, false, self.start);
        let mut item = ItemRecord::fresh(registry, item_id).into_bytes();
        item.extend(view.save());
        let item = ItemRecord::from_bytes(item).map_err(|_| "animal item encoding failed")?;
        Ok(self.inventory.prepare_carried_animal(item))
    }

    fn animal_reward(&mut self, actor: i16, name: &str) -> Result<ItemEdit, &'static str> {
        let registry = self
            .inventory
            .catalog()
            .lookup(name)
            .ok_or("unknown animal reward")?;
        let id = self.inventory.allocate_container_id();
        let item = self
            .inventory
            .build_item(registry, id)
            .ok_or("animal reward cannot be built")?;
        Ok(ItemEdit {
            container: ContainerId::PlayerInventory { player: actor },
            remove: None,
            insert: Some(item),
        })
    }
}

impl Game {
    pub(super) fn animal_debug_sound_at(&self, actor: i16, id: i16, at: At) -> bool {
        self.has_capability(actor, "AnimalCheats")
            && !self.pending_player_deaths.contains_key(&actor)
            && self.animals.known.get(&actor).is_some_and(|known| known.contains(&id))
            && self.animals.records.get(&id).is_some_and(|r| {
                let source = r.at();
                r.health > 0. && r.place == Place::Ground
                    && source.2 == at.2 && source.0.abs_diff(at.0) <= 1 && source.1.abs_diff(at.1) <= 1
                    && self.near_site(actor, source, 24.)
                    && self.house_interaction_allowed(actor, source.0, source.1)
            })
    }

    pub(super) fn can_hit_animal(&self, actor: i16, id: i16) -> bool {
        self.animals.records.get(&id).is_some_and(|animal| {
            let at = animal.at();
            animal.health > 0.0
                && matches!(animal.place, Place::Ground)
                && self.near_site(actor, at, 3.0)
                && self.house_interaction_allowed(actor, at.0, at.1)
        })
    }

    pub(super) fn animal_impact(&self, id: i16) -> Option<([f32; 3], f32)> {
        let record = self.animals.records.get(&id)?;
        let species = self.animals.species.get(&record.kind)?;
        (record.health > 0.0 && matches!(record.place, Place::Ground))
            .then(|| (record.position, record.weight(species)))
    }

    pub(super) fn animal_combat_pose(&self, id: i16) -> Option<([f32; 3], f32)> {
        let animal = self.animals.records.get(&id)?;
        // IsoDirections starts at north and turns toward west.
        let angle = -(2.0 + f32::from(animal.direction)) * std::f32::consts::FRAC_PI_4;
        Some((animal.position, angle))
    }

    pub(super) fn animal_health(&self, id: i16) -> Option<f32> {
        self.animals.records.get(&id).map(|animal| animal.health)
    }

    pub(super) fn player_animal_hit(&mut self, id: i16, attacker: i16, hit: f32) {
        let Some(record) = self.animals.records.get(&id) else { return };
        let Some(species) = self.animals.species.get(&record.kind) else { return };
        let Ok(resistance) = self.projectile_animal_resistance(record.id) else { return };
        // Both paths go through IsoAnimal.hitConsequences and getHealthLoss(0.025).
        let loss = nec_game::thrown::animal_explosion_health_loss(
            hit,
            species.health_loss_multiplier,
            resistance,
            self.animal_speed().0,
            self.animal_speed_exemption(),
        );
        if self.damage_animal_with_feedback(id, attacker, loss, None)
            && self.animals.records.get(&id).is_some_and(|a| a.health > 0. && a.place == Place::Ground)
        {
            self.start_wild_injury(id, attacker);
        }
    }

    pub(super) fn damage_animal(&mut self, id: i16, attacker: i16, damage: f32) {
        self.damage_animal_with_feedback(id, attacker, damage, None);
    }

    fn damage_animal_with_feedback(
        &mut self,
        id: i16,
        attacker: i16,
        damage: f32,
        feedback: Option<(At, Vec<u8>)>,
    ) -> bool {
        let Some(mut animal) = self.animals.records.get(&id).cloned() else {
            return false;
        };
        if animal.invincible || !damage.is_finite() || damage <= 0.0 || !matches!(animal.place, Place::Ground) {
            return false;
        }
        animal.health = (animal.health - damage).max(0.0);
        if animal.health == 0.0 {
            self.kill_animal_with_feedback(id, attacker, feedback)
                .is_ok()
        } else {
            animal.stress = (animal.stress + 0.2).min(1.0);
            let prey = self
                .animals
                .species
                .get(&animal.kind)
                .is_some_and(|species| animal.is_wild(species));
            if prey {
                animal.origin = animal.at();
                animal.wander = 30;
            }
            // BaseAnimalBehavior.fleeFromAttacker aims twenty tiles away.
            // Stage the release with the injury so a failed save keeps the tie.
            let escape = self.positions.get(&attacker).and_then(|&(x, y, _)| {
                let species = self.animals.species.get(&animal.kind)?;
                if species.attack_back {
                    return None;
                }
                let (dx, dy) = (animal.position[0] - x, animal.position[1] - y);
                let distance = dx.hypot(dy);
                if !distance.is_finite() || distance == 0.0 {
                    return None;
                }
                let (ax, ay, _) = animal.at();
                Some(vermin::Flight::from_hit(animal.at(), (
                    ax + (20.0 * dx / distance).floor() as i32,
                    ay + (20.0 * dy / distance).floor() as i32,
                )))
            });
            if escape.is_some() {
                animal.tied = None;
                animal.story_stake = false;
            }
            if self.commit_animal(id, animal, &[], Vec::new()).is_err() {
                return false;
            }
            if let Some(flight) = escape {
                self.start_escape(id, flight);
            }
            if let Some((at, body)) = feedback {
                self.announce_m8_square(at, PacketType::AnimalHitAnimal, body);
            }
            self.emit_animal_alert(id, attacker);
            self.publish_animal(id, true);
            self.animal_defends(id, attacker);
            true
        }
    }

    fn due_animal_dung(
        &mut self,
        record: &mut Record,
        species: &Species,
        age: f64,
        edits: &mut Vec<ItemEdit>,
    ) -> Option<(At, usize, ItemRecord)> {
        // IsoAnimal.updateStatsAway calls growUp(true) at each midnight.
        // Drain a long absence one day per husbandry update so density
        // includes every committed drop and a failed save can retry it.
        let midnight = record.pen_midnight.take();
        let due = if let Some(hour) = midnight {
            if hour > age.floor() as u64 {
                // A short absence without a midnight does not run growUp.
                if record.next_dung <= age { record.next_dung = age + 24.0; }
                return None;
            }
            let next = hour.saturating_add(24);
            record.pen_midnight = (next <= age.floor() as u64).then_some(next);
            hour as f64
        } else if age >= record.next_dung {
            record.next_dung
        } else {
            return None;
        };
        let mut rng = Rng::new(self.zombie_seed ^ due.to_bits() ^ u64::from(record.id as u16));
        record.next_dung = age + 24.0;
        let rolls = [rng.below(100), rng.below(100)];
        self.prepare_animal_dung(record, species, rolls, midnight.map(|_| &mut rng), edits)
    }

    fn prepare_animal_dung(
        &mut self,
        record: &Record,
        species: &Species,
        rolls: [u32; 2],
        meta: Option<&mut Rng>,
        edits: &mut Vec<ItemEdit>,
    ) -> Option<(At, usize, ItemRecord)> {
        let at = record.at();
        // AnimalData.checkPoop uses two inclusive integer rolls.
        if species.dung.is_none() || record.is_wild(species) || !matches!(record.place, Place::Ground)
            || rolls[0] > 60 || rolls[1] as f32 > species.dung_chance
            || !self.pen_accepts_dung(at)
        {
            return None;
        }
        let at = meta.and_then(|rng| self.pen_dung_square(at, rng)).unwrap_or(at);
        let item = self.animal_dung_item(record, species)?;
        self.stage_animal_floor_item(at, item, edits)
    }

    fn animal_dung_item(&mut self, record: &Record, species: &Species) -> Option<ItemRecord> {
        let registry = self.inventory.catalog().lookup(species.dung.as_ref()?)?;
        let genes = self.animals.needs.get(&record.id).copied()
            .or_else(|| needs::Needs::read(record, false).ok()).unwrap_or_default();
        let size_ratio = species.size_bounds(genes)
            .map_or(1.0, |(_, max)| record.size(species) / max);
        let weight = self.inventory.catalog().info(registry)?.script.weight
            * (if species.juvenile { 0.3 } else { 1.0 } * size_ratio);
        let id = self.inventory.allocate_container_id();
        self.inventory.build_item(registry, id)?.with_custom_weight(weight)
    }

    fn stage_animal_floor_item(&mut self, at: At, item: ItemRecord, edits: &mut Vec<ItemEdit>)
        -> Option<(At, usize, ItemRecord)>
    {
        let floor = ContainerId::Floor {
            x: at.0,
            y: at.1,
            z: at.2 as i8,
            squares: Vec::new(),
        };
        let base = self.inventory.ground_objects(at.0, at.1, at.2)?;
        let items = self.inventory.items_in(&floor).ok()?;
        edits.push(ItemEdit {
            container: floor,
            remove: None,
            insert: Some(item.clone()),
        });
        Some((at, base + items.len(), item))
    }

    fn resolve_animal_encounter(&mut self, id: i16, proposed: At, now: u64) {
        if self
            .animals
            .last_attack
            .get(&id)
            .is_some_and(|last| *last + 3_500 > now)
        {
            return;
        }
        let Some(source) = self.animals.records.get(&id) else {
            return;
        };
        if !matches!(source.place, Place::Ground) || source.health <= 0.0 || source.tied.is_some() {
            return;
        }
        if !self.animals.species.contains_key(&source.kind) || self.check_rival(id, now) || self.check_stressed_player(id) {
            return;
        }
        let source = &self.animals.records[&id];
        let species = &self.animals.species[&source.kind];
        if !species.can_thump || (source.stress < 0.8 && source.hunger < 0.9 && source.thirst < 0.9)
        {
            return;
        }
        self.thump_animal_obstacle(id, proposed, now);
    }

    fn thump_animal_obstacle(&mut self, id: i16, proposed: At, now: u64) -> bool {
        let Some(record) = self.animals.records.get(&id) else { return false };
        let Some(species) = self.animals.species.get(&record.kind) else { return false };
        if !species.can_thump || record.health <= 0.0 || record.tied.is_some()
            || !matches!(record.place, Place::Ground)
            || self.animals.last_attack.get(&id).is_some_and(|last| *last + 3_500 > now)
        {
            return false;
        }
        let strength = self.animals.needs.get(&record.id).copied()
            .or_else(|| needs::Needs::read(record, false).ok())
            .and_then(|genes| genes.strength)
            .unwrap_or(1.0);
        // IsoThumpable.animalHit subtracts 1000 * calcDamage() before
        // truncating the remaining positive health to an integer.
        let damage = (1_000.0 * (species.attack_damage * strength)).ceil() as i32;
        if damage <= 0 || !self.animal_thump_topology(id, record.at(), proposed, damage) {
            return false;
        }
        self.animals.last_attack.insert(id, now);
        true
    }

    fn animal_defends(&mut self, id: i16, player: i16) {
        let Some(animal) = self.animals.records.get(&id) else {
            return;
        };
        if self.animals.species.get(&animal.kind).is_some_and(|s| s.attack_back) {
            self.animal_contact(id, player);
        }
    }

    pub(super) fn kill_animal(&mut self, id: i16, killer: i16) -> Result<(), &'static str> {
        self.kill_animal_with_feedback(id, killer, None)
    }

    fn kill_animal_with_feedback(
        &mut self,
        id: i16,
        killer: i16,
        feedback: Option<(At, Vec<u8>)>,
    ) -> Result<(), &'static str> {
        let feedback = feedback.map(|(at, body)| DeathFeedback::Animal(at, body));
        self.kill_animal_with_records(id, killer, feedback, Vec::new())
    }

    fn flush_vehicle_animal_deaths(&mut self, now: u64) {
        let pending = &mut self.animals.pending_vehicle_deaths;
        if pending.is_empty() {
            return;
        }
        let ready: Vec<_> = pending.extract_if(.., |(due, _, _)| *due <= now).collect();
        for (_, player, death) in ready {
            self.push(Target::Player(player), PacketType::AnimalDeath, death);
        }
    }

    pub(super) fn vehicle_animal_death(
        &mut self,
        id: i16,
        driver: i16,
        reaction: Vec<u8>,
    ) -> Result<(), &'static str> {
        self.kill_animal_with_records(id, driver, Some(DeathFeedback::Vehicle(reaction)), Vec::new())
    }

    fn editor_kill_notice(id: i16) -> Vec<u8> {
        use nec_proto::table::{Command, Value};
        Command {
            slot: 0,
            module: "animal".into(),
            verb: "kill".into(),
            args: vec![(Value::Text("id".into()), Value::Number(id.into()))],
        }.encode_server()
    }

    fn kill_animal_with_records(
        &mut self,
        id: i16,
        killer: i16,
        feedback: Option<DeathFeedback>,
        extra: Vec<StoreWrite>,
    ) -> Result<(), &'static str> {
        let record = self
            .animals
            .records
            .get(&id)
            .cloned()
            .ok_or("animal missing")?;
        if !matches!(record.place, Place::Ground) {
            return Err("animal is not alive in the world");
        }
        if record.invincible {
            return Err("animal is invincible");
        }
        // Stock DoDeath attributes a fatal hit to the attacking player.
        // Direct timed actions supply their own chat attribution and use
        // an empty attacker in the ground death packet.
        let notice = self.animals.species.get(&record.kind)
            .filter(|_| killer >= 0)
            .map(|species| self.animals.full_name(&record, species));
        self.commit_animal_body(id, record, killer, feedback, extra)?;
        if let Some(name) = notice {
            self.announce_animal_death(killer, &name);
        }
        Ok(())
    }

    fn commit_animal_body(
        &mut self,
        id: i16,
        mut record: Record,
        actor: i16,
        feedback: Option<DeathFeedback>,
        mut extra: Vec<StoreWrite>,
    ) -> Result<(), &'static str> {
        let species = self
            .animals
            .species
            .get(&record.kind)
            .ok_or("animal species missing")?;
        let at = record.at();
        let index = i16::try_from(self.inventory.corpses_on(at.0, at.1, at.2))
            .map_err(|_| "too many corpses")?;
        let square = nec_persist::CorpseSquare {
            x: at.0,
            y: at.1,
            z: at.2,
            index,
        };
        let corpse = self
            .inventory
            .next_corpse_id()
            .ok_or("corpse IDs exhausted")?;
        let container = self.inventory.allocate_container_id();
        let position = record.position;
        record.health = 0.0;
        record.place = Place::Dead;
        record.carcass = Some(butchery::Carcass::new(
            corpse,
            container,
            self.world_age,
            species,
            record.weight(species),
        ));
        let view = record.view_at(id, species, Location::Ground, self.world_age, false, self.start);
        let appearance = animal::corpse_appearance(
            &view,
            record.skin(species),
            record.corpse_textures(species),
            corpse,
            container,
            self.world_age as f32,
            0,
            &record.butchery_data(species, self.world_age),
        );
        let inventory = nec_proto::item::ItemContainerData::new("inventorymale", 8);
        let bytes = nec_proto::lifecycle::DeadBody::encode_saved(&appearance, &inventory)
            .map_err(|_| "animal corpse encoding failed")?;
        if matches!(feedback, Some(DeathFeedback::Trailer { grab: true, .. }
            | DeathFeedback::Carried(_) | DeathFeedback::Roost(_))) {
            let item = self.carcass_item(id, &mut record, &bytes, &inventory)?;
            let hands = (item.id(), item.id());
            let edit = ItemEdit {
                container: ContainerId::PlayerInventory { player: actor },
                remove: match feedback {
                    Some(DeathFeedback::Carried(old)) => Some(old),
                    _ => None,
                },
                insert: Some(item),
            };
            extra.push(record.write()?);
            extra.push(self.hand_profile_write(actor, hands)
                .map_err(|_| "carcass hand state is unavailable")?);
            self.inventory.commit_stored_corpse(corpse, &edit, extra)
                .map_err(|_| "carcass inventory commit failed")?;
            self.animals.records.insert(id, record);
            self.set_hotbar_aware_hands(actor, hands);
            if let Some(old) = edit.remove {
                // Stock sends the old ID removal and fresh item separately.
                self.publish_item_edits(actor, vec![
                    ItemEdit { container: edit.container.clone(), remove: Some(old), insert: None },
                    ItemEdit { remove: None, ..edit },
                ]);
                self.send_equip(actor, Target::Near);
                return Ok(());
            }
            let mut observers = match feedback {
                Some(DeathFeedback::Roost(host)) => {
                    let observers = self.known_animal_recipients(id);
                    self.animals.loaded_residents.remove(&id);
                    // A delete alone only clears animalInside. NetworkPlayerAI
                    // needs the departure delta to clear deadBodiesInside too.
                    for &observer in &observers {
                        let record = &self.animals.records[&id];
                        let species = &self.animals.species[&record.kind];
                        let mut view = record.view_at(id, species, Location::Carried, self.world_age, false, self.start);
                        let staff = self.has_capability(observer, "AnimalCheats");
                        let skill = self.bodies.get(&observer)
                            .map_or(0, |b| nec_proto::health::perk_level(b.condition.husbandry_xp, false));
                        self.animal_detail_flags(&mut view, staff, skill);
                        view.acceptance = self.receiver_acceptance(observer, id, record, staff);
                        view.moving = false;
                        let mut delta = vec![0; 8];
                        put_i32(&mut delta, 1);
                        put_i16(&mut delta, id);
                        view.network(false, &mut delta);
                        self.push_ordered_animal_update(observer, delta);
                    }
                    self.unlink_hutch_animal(id, observers.clone());
                    self.publish_hutch(host);
                    observers
                }
                Some(DeathFeedback::Trailer { durable, .. }) =>
                    self.publish_trailer_departure(id, durable, actor, false),
                _ => unreachable!(),
            };
            self.publish_item_edits(actor, vec![edit]);
            if !observers.contains(&actor) {
                observers.push(actor);
            }
            for observer in observers {
                self.send_equip(actor, Target::Player(observer));
            }
            return Ok(());
        }
        let butcher = record.ground_reward(corpse);
        extra.extend([record.write()?, butcher]);
        self.inventory
            .add_encoded_corpse(
                square,
                appearance,
                corpse,
                &inventory,
                extra,
            )
            .map_err(|_| "animal death commit failed")?;
        self.animals.records.insert(id, record);
        self.change_lead(id, None);
        if matches!(feedback, Some(DeathFeedback::Story)) {
            // First-time visitors receive this carcass in the chunk baseline.
            self.announce_streamed_floor_item(at, PacketType::AddCorpseToMap,
                nec_proto::lifecycle::corpse_packet((corpse, nec_proto::lifecycle::DEAD_BODY_TYPE),
                    -1, at.0, at.1, at.2 as i8, &bytes));
            return Ok(());
        }
        if let Some(DeathFeedback::Trailer { durable, grab: false }) = feedback {
            // The death was already visible in the trailer. Unlink it before
            // publishing the body, without spawning a live animal at the ramp.
            self.publish_trailer_departure(id, durable, actor, false);
            self.announce_m8_square(
                at, PacketType::AddCorpseToMap,
                nec_proto::lifecycle::corpse_packet(
                    (corpse, nec_proto::lifecycle::DEAD_BODY_TYPE),
                    -1, at.0, at.1, at.2 as i8, &bytes,
                ),
            );
            return Ok(());
        }
        let killer = actor;
        let death = animal::death(position, corpse, id, killer, index);
        let body = nec_proto::lifecycle::corpse_packet(
            (corpse, nec_proto::lifecycle::DEAD_BODY_TYPE),
            id,
            at.0,
            at.1,
            at.2 as i8,
            &bytes,
        );
        if matches!(feedback, Some(DeathFeedback::Editor)) {
            // ClientCommands.animal.kill uses the fake attacker. A known
            // live animal creates its own body through DeadAnimalPacket.
            // Don't also add the same body or delete the falling animal.
            let command = Self::editor_kill_notice(id);
            for actor in self.m8_recipients(at, 88.) {
                let target = Target::Player(actor);
                if self.animals.known.get_mut(&actor).is_some_and(|ids| ids.remove(&id)) {
                    self.push(Target::Player(actor), PacketType::ClientCommand, command.clone());
                    self.push(target, PacketType::AnimalDeath, death.clone());
                } else {
                    self.push(target, PacketType::AddCorpseToMap, body.clone());
                }
            }
        } else if let Some(DeathFeedback::Vehicle(reaction)) = feedback {
            // DeadAnimalPacket.postpone lets the client finish its fall. Neither
            // an immediate body nor a relevance deletion may replace that actor.
            // Stock sends death on entry to AnimalFalldownState. Allow half
            // a 100 ms stock simulation step for client contact impulses.
            let due = self.now_ms().saturating_add(50);
            for actor in self.m8_recipients(at, 88.0) {
                let target = Target::Player(actor);
                if self.animals.known.get_mut(&actor).is_some_and(|ids| ids.remove(&id)) {
                    if actor != killer {
                        self.push(Target::Player(actor), PacketType::VehicleHitAnimal, reaction.clone());
                    }
                    self.animals.pending_vehicle_deaths.push((due, actor, death.clone()));
                } else {
                    self.push(target, PacketType::AddCorpseToMap, body.clone());
                }
            }
        } else {
            if let Some(DeathFeedback::Animal(at, hit)) = feedback {
                self.announce_m8_square(at, PacketType::AnimalHitAnimal, hit);
            }
            self.announce_m8_square(at, PacketType::AnimalDeath, death);
            self.announce_m8_square(at, PacketType::AddCorpseToMap, body);
        }
        self.animals.next_relevance = 0;
        Ok(())
    }

    fn publish_butcher_xp(&mut self, actor: i16, body: nec_game::body_damage::BodyHealth) {
        let update = body.condition.player_xp(actor);
        self.bodies.insert(actor, body);
        self.push(Target::Player(actor), PacketType::PlayerXp, update);
    }

    fn butcher_animal(&mut self, actor: i16, identity: (i16, u8)) -> Result<(), &'static str> {
        let square = self
            .find_butchery_body(actor, identity)
            .ok_or("corpse is out of reach or protected")?;
        // The freshly rendered body can still offer Butcher. Stock checks
        // isAnimalSkeleton on the server before it handles the meat yield.
        if self.ground_carcass(identity.0).is_some_and(|(_, record)| record.editor_skeleton) {
            return self.take_animal_bones(actor, identity);
        }
        let reward_key = butchery::reward_key(identity.0);
        let bytes = self
            .inventory
            .store()
            .meta(&reward_key)
            .ok_or("corpse yields were already harvested")?;
        let name = std::str::from_utf8(&bytes).map_err(|_| "invalid butcher result")?;
        let source = self
            .ground_carcass(identity.0)
            .map(|(id, r)| (id, r.clone()));
        let mut extra = vec![StoreWrite::delete(Key::Meta(reward_key))];
        let mut body = self.bodies.get(&actor).cloned().unwrap_or_default();
        let mut dead = None;
        let mut skeleton = None;
        let mut feathers = Vec::new();
        let mut edits = Vec::new();
        if let Some((id, mut record)) = source {
            let species = self
                .animals
                .species
                .get(&record.kind)
                .ok_or("unknown carcass species")?
                .clone();
            let def = record.parts(&species);
            let carcass = record.carcass.as_ref().ok_or("missing carcass")?;
            if !carcass.meat {
                return Err("already harvested");
            }
            if !def.parts.is_empty() {
                edits = self.harvest_parts(actor, &record, &species, &mut body.condition)?;
                if let Some((name, count)) = record.feathers(&species) {
                    for _ in 0..count {
                        feathers.push(self.animal_reward(actor, name)?);
                    }
                }
                if carcass.head {
                    if let Some(head) = &def.head {
                        edits.push(self.animal_reward(actor, head)?);
                    }
                }
                if carcass.leather && def.offset.is_none() {
                    if let Some(hide) = &def.leather {
                        edits.push(self.animal_reward(actor, hide)?);
                    }
                }
                extra.push(
                    self.profile_write(actor, &body)
                        .ok_or("missing butcher profile")?,
                );
            }
            if !def.parts.is_empty() && !def.no_skeleton {
                skeleton =
                    Some(self.ground_skeleton(id, &mut record, &species, square, &mut extra)?);
            } else {
                record.carcass = None;
            }
            extra.push(record.write()?);
            dead = Some((id, record));
        }
        let awarded = !edits.is_empty();
        if !awarded {
            edits.push(self.animal_reward(actor, name)?);
        }
        let parts = edits.len();
        edits.extend(feathers);
        if skeleton.is_some() {
            self.inventory.apply_item_edits(&edits, extra)
        } else {
            self.inventory
                .retire_corpse_with_edits(square, &edits, extra)
        }
        .map_err(|_| "corpse harvest commit failed")?;
        if let Some((id, record)) = dead {
            self.animals.records.insert(id, record);
        }
        if awarded {
            self.publish_butcher_xp(actor, body);
        }
        let feathers: Vec<_> = edits.drain(parts..).filter_map(|edit| edit.insert).collect();
        self.publish_item_edits(actor, edits);
        if !feathers.is_empty() {
            let bag = ContainerId::PlayerInventory { player: actor };
            self.push(Target::Player(actor), PacketType::AddInventoryItemToContainer,
                nec_proto::inventory::encode_add_items(&bag, &feathers));
            self.sync_carry_change(actor);
        }
        let mut payload = Vec::new();
        put_i16(&mut payload, identity.0);
        payload.push(identity.1);
        put_i16(&mut payload, -1);
        payload.push(0); // corpse ID disambiguates an unassociated static body
        self.announce_m8_square(
            (square.x, square.y, square.z),
            PacketType::RemoveCorpseFromMap,
            payload,
        );
        if let Some(packet) = skeleton {
            self.announce_m8_square(
                (square.x, square.y, square.z),
                PacketType::AddCorpseToMap,
                packet,
            );
        }
        Ok(())
    }

    pub(super) fn on_animal_command(&mut self, actor: i16, command: &nec_proto::table::Command) {
        if command.verb == "rename" {
            let Some(id) = command.integer("id").and_then(|id| i16::try_from(id).ok()) else {
                return;
            };
            let Some(name) = command.text("name").filter(|name| {
                !name.trim().is_empty() && name.len() <= 48 && !name.chars().any(char::is_control)
            }) else {
                return;
            };
            let Some(mut record) = self.animals.records.get(&id).cloned() else {
                return;
            };
            if !self.near_site(actor, record.at(), 3.0) || !matches!(record.place, Place::Ground) {
                return;
            }
            record.name = name.to_owned();
            if self.commit_animal(id, record, &[], Vec::new()).is_ok() {
                self.publish_animal(id, true);
            }
            return;
        }
        if !self.has_capability(actor, "AnimalCheats")
            || self.dead.contains(&actor) || self.pending_player_deaths.contains_key(&actor)
        {
            return;
        }
        if command.verb == "killInTrailer" {
            self.kill_trailer_resident(actor, command);
            return;
        }
        if matches!(command.verb.as_str(), "removeEggFromNestBox" | "removeFromHutch" | "forceHutch")
            || (command.verb == "kill" && command.args.len() == 5)
            || (command.verb == "forceEgg" && command.integer("id")
                .and_then(|v| i16::try_from(v).ok())
                .and_then(|id| self.animals.records.get(&id))
                .is_some_and(|a| matches!(a.place, Place::Hutch(_))))
        {
            self.edit_hutch(actor, command);
            return;
        }
        if matches!(command.verb.as_str(),
            "acceptance" | "setStress" | "setHunger" | "setThirst" |
            "setAge" | "setWool" | "setMilk" | "addBaby" |
            "pregnant" | "pregnancyTime" | "fertilized" | "fertilizedTime" |
            "addBucketMilk" | "addEgg" | "forceEgg" | "dung" |
            "forceSit" | "forceWander" | "randomIdle" | "happy" | "invincible" |
            "updateStatsAway" | "attackPlayer"
        ) {
            self.edit_animal_stats(actor, command);
            return;
        }
        if matches!(command.verb.as_str(), "kill" | "remove") {
            let Some(id) = command.integer("id").and_then(|id| i16::try_from(id).ok()) else { return };
            let Some(record) = self.animals.records.get(&id) else { return };
            let at = record.at();
            if command.args.len() != 1 || !matches!(record.place, Place::Ground)
                || !self.near_site(actor, at, 24.) || !self.house_interaction_allowed(actor, at.0, at.1)
                || !self.animals.known.get(&actor).is_some_and(|ids| ids.contains(&id))
            {
                return;
            }
            if command.verb == "kill" {
                if record.invincible {
                    // The Lua notice follows setHealth even when protection
                    // blocks it. No death packet or corpse in that case.
                    let notice = Self::editor_kill_notice(id);
                    for peer in self.known_animal_recipients(id) {
                        self.push(Target::Player(peer), PacketType::ClientCommand, notice.clone());
                    }
                    return;
                }
                let _ = self.kill_animal_with_records(id, -1, Some(DeathFeedback::Editor), Vec::new());
            } else {
                self.remove_editor_animal(id);
            }
            return;
        }
        if !matches!(command.verb.as_str(), "add" | "hutch") {
            return;
        }
        let (Some(kind), Some(x), Some(y), Some(z)) = (
            command.text("type"),
            command.integer("x"),
            command.integer("y"),
            command.integer("z"),
        ) else {
            return;
        };
        let at = (x, y, z);
        let Some(species) = self.animals.species.get(kind) else {
            return;
        };
        if !self.near_site(actor, at, 12.0)
            || self.site(at).is_none()
            || self.water_tile(at)
            || command
                .text("breed")
                .is_some_and(|breed| breed != species.breed && !species.breeds.contains_key(breed))
        {
            return;
        }
        let Some(id) = self.animals.next.checked_add(1) else {
            return;
        };
        // LuaManager.addAnimal constructs an ordinary IsoAnimal. Ranch yields
        // and random starting lactation do not apply to the editor.
        let mut record = self.newborn_animal(id, kind.to_owned(), at, self.world_age);
        let days = species.min_age.max(1);
        record.born -= f64::from(days - i32::from(record.initial_age_days)) * 24.;
        record.egg_day = Some(growth_day(self.world_age, record.born));
        record.hunger = 0.;
        record.thirst = 0.;
        record.breed = command.text("breed").map(str::to_owned);
        use nec_proto::table::Value;
        record.editor_skeleton = match Value::get(&command.args, "skeleton") {
            Some(Value::Bool(true)) if command.verb == "add" && species.can_be_skeleton => true,
            None | Some(Value::Bool(false)) => false,
            _ => return,
        };
        self.stage_poultry_founder_genome(&mut record);
        // IsoAnimal.initStress uses the expressed allele and world age since
        // the apocalypse. Juveniles skip the age contribution.
        let Ok(genes) = needs::Needs::read(&record, false) else { return };
        let mut base = 0.01 + self.craft_wear_rng.below(14000) as f32 / 100000.;
        if !species.juvenile {
            let offset = f32::from(self.sandbox.time_since_apocalypse.saturating_sub(1)) * 30.;
            base += (self.world_age as f32 / 24. + offset) * 0.005;
        }
        record.stress = (base * (2. - genes.stress.unwrap_or(1.))).clamp(0., 0.7);
        record.direction = self.craft_wear_rng.below(8) as u8;
        if command.verb == "hutch" {
            self.add_editor_resident(actor, command, at, id, record);
            return;
        }
        let _ = self.commit_animal(id, record, &[], Vec::new());
    }
}

#[cfg(test)]
pub(super) fn trough_test_hen(at: At) -> (Record, Species) {
    let game = tests::with_hen();
    let mut a = game.animals.records[&1].clone();
    a.position = [at.0 as f32 + 0.5, at.1 as f32 + 0.5, at.2 as f32];
    (a, game.animals.species["hen"].clone())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn husbandry_waits_for_a_snapshot_without_skipping_elapsed_age_or_starving() {
        let mut animals = Animals::default();
        animals.last_update = 2.0;
        assert!(!animals.simulation_due(2.01, 5, || panic!("not due")));
        assert!(!animals.simulation_due(2.03, 100, || true));
        assert!(!animals.simulation_due(2.031, 300, || true));
        assert_eq!(animals.last_update, 2.0);
        assert!(animals.simulation_due(2.032, 320, || false));
        assert_eq!(animals.simulation_wait_since, None);
        animals.last_update = 2.032;
        assert!(!animals.simulation_due(2.06, 1100, || true));
        assert!(!animals.simulation_due(2.061, 1599, || true));
        assert!(animals.simulation_due(2.062, 1600, || true));
        assert_eq!(animals.last_update, 2.032);
    }

    #[test]
    fn flight_impact_snapshots_and_damages_animal_once() {
        let seed = with_hen();
        let mut record = seed.animals.records[&1].clone();
        record.position = [10755.5, 9413.5, 0.0];
        record.origin = (10755, 9413, 0);
        let media = nec_game::find_media_dir().unwrap();
        let data = nec_game::GameData::load(&media, "Muldraugh, KY").unwrap();
        let mut game = Game::new(data.inventory(Box::new(nec_persist::MemoryStore::new()), 29));
        game.set_world(data.world.clone());
        game.load_topology(Some(&media)).unwrap();
        game.animals.species = seed.animals.species;
        game.commit_animal(1, record, &[], Vec::new()).unwrap();
        let registry = game.inventory.catalog().lookup("Base.PipeBomb").unwrap();
        let flight = nec_game::thrown::FlightRecord { owner: "keeper".into(), slot: 0,
            item: game.inventory.build_item(registry, 12345).unwrap(),
            projectile: nec_game::thrown::Projectile { position: [10755.5, 9413.5, 0.001], velocity: [0.0, 0.0, -0.02] },
            ticks: 0, impact: None };
        game.inventory.store_mut().commit(&[StoreWrite::put(flight.key(), flight.encode())]).unwrap();
        game.projectile_flights = Some(nec_game::thrown::FlightLedger::load(game.inventory.store()).unwrap());
        game.tick_projectiles(100);
        assert!(game.inventory.store().get(&Key::Meta("throw:animal-victims:12345".into())).is_none());
        assert!(game.projectile_flights.as_ref().unwrap().get(12345).is_none());
        let after = game.animals.records[&1].health;
        assert!(after < 1.0);
        game.tick_projectiles(200);
        assert_eq!(game.animals.records[&1].health, after);
    }

    #[test]
    fn legacy_projectile_snapshot_migrates_and_damages_animal_once() {
        let mut game = with_hen();
        let flight = nec_game::thrown::FlightRecord { owner: "keeper".into(), slot: 0,
            item: nec_proto::item::ItemRecord::plain(0, 500),
            projectile: nec_game::thrown::Projectile { position: [10.5, 10.5, 0.0], velocity: [0.0; 3] },
            ticks: 1, impact: Some(nec_game::thrown::Collision::Ground) };
        let key = Key::Meta("throw:animal-victims:500".into());
        game.inventory.store_mut().commit(&[StoreWrite::put(key.clone(), b"[1]".to_vec())]).unwrap();
        let weapon = nec_game::scripts::ThrowableScript { explosion_power: Some(10), ..Default::default() };
        game.injure_projectile_animals(&flight, &weapon).unwrap();
        let saved: Vec<(i32, Option<f32>)> = serde_json::from_slice(&game.inventory.store().get(&key).unwrap()).unwrap();
        assert_eq!(saved, [(1, None)]);
        let health = game.animals.records[&1].health;
        assert!(health < 1.0);
        game.injure_projectile_animals(&flight, &weapon).unwrap();
        assert_eq!(game.animals.records[&1].health, health);
    }

    #[test]
    fn legacy_animal_snapshot_processes_available_victims_before_migration() {
        let mut game = with_hen();
        let flight = nec_game::thrown::FlightRecord { owner: "keeper".into(), slot: 0,
            item: nec_proto::item::ItemRecord::plain(0, 500),
            projectile: nec_game::thrown::Projectile { position: [10.5, 10.5, 0.0], velocity: [0.0; 3] },
            ticks: 1, impact: Some(nec_game::thrown::Collision::Ground) };
        let snapshot = Key::Meta("throw:animal-victims:500".into());
        game.inventory.store_mut().commit(&[StoreWrite::put(snapshot.clone(), b"[999,1]".to_vec())]).unwrap();
        let weapon = nec_game::scripts::ThrowableScript { explosion_power: Some(10), ..Default::default() };
        assert!(game.injure_projectile_animals(&flight, &weapon).is_err());
        let health = game.animals.records[&1].health;
        assert!(health < 1.0);
        assert_eq!(game.inventory.store().get(&snapshot), Some(b"[999,1]".to_vec()));
        assert!(game.injure_projectile_animals(&flight, &weapon).is_err());
        assert_eq!(game.animals.records[&1].health, health);
        // A previously committed victim no longer needs to be loaded merely
        // to finish migrating the old ID-only snapshot.
        game.inventory.store_mut().commit(&[StoreWrite::put(Key::Meta("throw:animal-injury:500:999".into()), vec![1])]).unwrap();
        game.injure_projectile_animals(&flight, &weapon).unwrap();
        let migrated: Vec<(i32, Option<f32>)> = serde_json::from_slice(&game.inventory.store().get(&snapshot).unwrap()).unwrap();
        assert_eq!(migrated, [(999, None), (1, None)]);
        assert_eq!(game.animals.records[&1].health, health);
    }

    #[test]
    fn unavailable_projectile_animal_does_not_block_other_victims() {
        let mut game = with_hen();
        let flight = nec_game::thrown::FlightRecord { owner: "keeper".into(), slot: 0,
            item: nec_proto::item::ItemRecord::plain(0, 500),
            projectile: nec_game::thrown::Projectile { position: [10.5, 10.5, 0.0], velocity: [0.0; 3] },
            ticks: 1, impact: Some(nec_game::thrown::Collision::Ground) };
        let victims = vec![(999i32, None::<f32>), (1, None)];
        game.inventory.store_mut().commit(&[StoreWrite::put(Key::Meta("throw:animal-victims:500".into()), serde_json::to_vec(&victims).unwrap())]).unwrap();
        let weapon = nec_game::scripts::ThrowableScript { explosion_power: Some(10), ..Default::default() };
        assert!(game.injure_projectile_animals(&flight, &weapon).is_err());
        let health = game.animals.records[&1].health;
        assert!(health < 1.0);
        assert!(game.inventory.store().get(&Key::Meta("throw:animal-injury:500:999".into())).is_none());
        assert!(game.inventory.store().get(&Key::Meta("throw:animal-injury:500:1".into())).is_some());
        assert!(game.injure_projectile_animals(&flight, &weapon).is_err());
        assert_eq!(game.animals.records[&1].health, health);
    }

    #[test]
    fn projectile_animal_damage_failure_and_restart_preserve_once_only_state() {
        let seed = with_hen();
        let species = seed.animals.species.clone();
        let record = seed.animals.records[&1].clone();
        let media = nec_game::find_media_dir().unwrap();
        let data = nec_game::GameData::load(&media, "Muldraugh, KY").unwrap();
        let (store, fail_next) = nec_game::fixtures::store_with_failure_injection(Box::new(nec_persist::MemoryStore::new()));
        let mut game = Game::new(data.inventory(store, 29));
        game.animals.species = species;
        game.commit_animal(1, record, &[], Vec::new()).unwrap();
        let marker = Key::Meta("throw:animal-injury:500:1".into());
        fail_next();
        assert!(game.commit_projectile_animal_damage(1, 500, -1, 0.5, None, 1.0, false).is_err());
        assert_eq!(game.animals.records[&1].health, 1.0);
        assert!(game.inventory.store().get(&marker).is_none());
        game.commit_projectile_animal_damage(1, 500, -1, 0.5, None, 1.0, false).unwrap();
        let health = game.animals.records[&1].health;
        let mut game = Game::new(game.inventory);
        game.load_animals(Some(&media), "Muldraugh, KY", AnimalRules::default()).unwrap();
        assert_eq!(game.animals.records[&1].health, health);
        game.commit_projectile_animal_damage(1, 500, -1, 0.5, None, 1.0, false).unwrap();
        assert_eq!(game.animals.records[&1].health, health);
        let lethal_marker = Key::Meta("throw:animal-injury:501:1".into());
        fail_next();
        assert!(game.commit_projectile_animal_damage(1, 501, -1, 20.0, None, 1.0, false).is_err());
        assert_eq!(game.animals.records[&1].health, health);
        assert!(game.inventory.store().get(&lethal_marker).is_none());
        assert_eq!(game.inventory.corpses_on(10, 10, 0), 0);
        game.commit_projectile_animal_damage(1, 501, -1, 20.0, None, 1.0, false).unwrap();
        assert!(game.inventory.store().get(&lethal_marker).is_some());
        assert_eq!(game.inventory.corpses_on(10, 10, 0), 1);
    }

    #[test]
    fn projectile_animal_damage_and_carcass_are_idempotent() {
        let mut game = with_hen();
        game.commit_projectile_animal_damage(1, 500, 1, 0.5, None, 1.0, false).unwrap();
        let health = game.animals.records[&1].health;
        assert!((health - 0.95).abs() < 0.00001);
        game.commit_projectile_animal_damage(1, 500, 1, 0.5, None, 1.0, false).unwrap();
        assert_eq!(game.animals.records[&1].health, health);
        game.commit_projectile_animal_damage(1, 501, 1, 20.0, None, 1.0, false).unwrap();
        assert!(matches!(game.animals.records[&1].place, Place::Dead));
        let corpses = game.inventory.corpses_on(10, 10, 0);
        game.commit_projectile_animal_damage(1, 501, 1, 20.0, None, 1.0, false).unwrap();
        assert_eq!(game.inventory.corpses_on(10, 10, 0), corpses);
    }

    #[test]
    fn projectile_victim_snapshot_uses_living_ground_animals_in_explosion_squares() {
        use nec_game::thrown::{BlastMode, BlastSquare};
        let mut game = with_hen();
        let square = BlastSquare { at: (10, 10, 0), ignite: false, burn: false };
        assert!(game.projectile_animal_victims(&[(BlastMode::Fire, square)]).unwrap().is_empty());
        assert_eq!(game.projectile_animal_victims(&[(BlastMode::Explosion, square)]).unwrap(), [(1, None)]);
        game.animals.records.get_mut(&1).unwrap().place = Place::Hutch((10, 10, 0));
        assert!(game.projectile_animal_victims(&[(BlastMode::Explosion, square)]).unwrap().is_empty());
        game.animals.records.get_mut(&1).unwrap().place = Place::Ground;
        game.animals.records.get_mut(&1).unwrap().health = 0.0;
        assert!(game.projectile_animal_victims(&[(BlastMode::Explosion, square)]).unwrap().is_empty());
    }

    #[test]
    fn vehicle_death_preserves_the_fall_only_for_clients_tracking_the_animal() {
        let mut game = with_hen();
        for actor in [1, 2, 3] {
            game.positions.insert(actor, (10.0, 10.0, 0.0));
            if actor != 3 {
                game.animals.known.entry(actor).or_default().insert(1);
            }
        }
        game.outbox.clear();
        game.vehicle_animal_death(1, 1, vec![42]).unwrap();
        assert!(game.vehicle_animal_death(1, 1, vec![42]).is_err());
        assert_eq!(game.inventory.corpses_on(10, 10, 0), 1);
        let due = game.animals.pending_vehicle_deaths[0].0;
        game.flush_vehicle_animal_deaths(due - 1);
        assert!(game.outbox.iter().all(|p| p.kind != PacketType::AnimalDeath));
        game.flush_vehicle_animal_deaths(due);
        assert!(game.animals.pending_vehicle_deaths.is_empty());
        let events = |actor| game.outbox.iter()
            .filter(|p| matches!(p.target, Target::Player(id) if id == actor))
            .map(|p| p.kind).collect::<Vec<_>>();
        assert_eq!(events(1), [PacketType::AnimalDeath]);
        assert_eq!(events(2), [PacketType::VehicleHitAnimal, PacketType::AnimalDeath]);
        assert_eq!(events(3), [PacketType::AddCorpseToMap]);
        assert!(game.animals.known.values().all(|ids| !ids.contains(&1)));
    }

    #[test]
    fn list_animals_uses_unique_synchronized_ids_and_hutch_state() {
        let mut game = with_hen();
        assert_eq!(game.console_command("list animals"), "Server animals list:\n");
        game.animals.known.entry(1).or_default().insert(1);
        game.animals.known.entry(2).or_default().insert(1);
        let breed = game.animals.species["hen"].breed.clone();
        let row = format!("Server animals list:\n* 1 hen {breed}");
        assert_eq!(game.console_command("list ANIMALS"), format!("{row} world\n"));
        game.animals.records.get_mut(&1).unwrap().place = Place::Hutch((0, 0, 0));
        assert_eq!(game.console_command("list animals"), format!("{row} hutch\n"));
    }

    #[test]
    fn animal_notice_uses_stock_names_and_only_completed_in_range_actions() {
        let mut game = with_hen();
        let media = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
        game.load_animals(Some(&media), "", AnimalRules::default()).unwrap();
        let animal = &game.animals.records[&1];
        let mut species = game.animals.species["hen"].clone();
        assert_eq!(game.animals.full_name(animal, &species), "Rhode Island Red Hen");
        let mut custom = animal.clone();
        custom.name = "Hazel".into();
        species.wild = true;
        assert_eq!(game.animals.full_name(&custom, &species), "Hazel (Wild)");
        let login = nec_proto::Login {
            username: "keeper".into(),
            password: crate::game::services::FIXTURE_VERIFIER.into(),
            client_version: "42.23.0".into(),
            auth_type: 1,
        };
        game.login_account(1, std::net::Ipv4Addr::LOCALHOST.into(), &login).unwrap();
        game.initial_chat(1);
        game.setup_m7_options("AnnounceDeath=true", None, None).unwrap();
        game.outbox.clear();
        game.announce_animal_death(1, "Hazel");
        assert!(game.outbox.is_empty());
        game.setup_m7_options("AnnounceAnimalDeath=true", None, None).unwrap();
        let job = Job {
            id: 1, target: Some(("hen".into(), Place::Ground)),
            operation: Operation::Kill, duration: 1600,
        };
        game.positions.insert(1, (12.51, 10.5, 0.0));
        assert!(game.finish_animal_action(1, job.clone()).is_err());
        assert!(game.outbox.is_empty());
        game.positions.insert(1, (12.5, 10.5, 0.0));
        game.finish_animal_action(1, job.clone()).unwrap();
        assert!(game.finish_animal_action(1, job).is_err());
        let notices: Vec<_> = game.outbox.iter()
            .filter(|m| m.kind == PacketType::ChatMessageToPlayer).collect();
        assert_eq!(notices.len(), 1);
        assert!(notices[0].payload.ends_with(b"Kill: \"keeper\" killed \"Rhode Island Red Hen\"\x00\x01"));
        let death = game.outbox.iter().find(|m| m.kind == PacketType::AnimalDeath).unwrap();
        assert_eq!(&death.payload[18..21], &[255, 255, 0]);
    }

    #[test]
    fn attributed_animal_death_notifies_once_only_for_a_committed_player_event() {
        let mut game = with_hen();
        game.animals.records.get_mut(&1).unwrap().name = "Hazel".into();
        let login = nec_proto::Login {
            username: "keeper".into(),
            password: crate::game::services::FIXTURE_VERIFIER.into(),
            client_version: "42.23.0".into(),
            auth_type: 1,
        };
        game.login_account(1, std::net::Ipv4Addr::LOCALHOST.into(), &login).unwrap();
        game.initial_chat(1);
        game.setup_m7_options("AnnounceAnimalDeath=true", None, None).unwrap();
        game.outbox.clear();
        let notices = |game: &Game| game.outbox.iter()
            .filter(|m| m.kind == PacketType::ChatMessageToPlayer).count();
        game.damage_animal(1, 1, 0.1);
        assert_eq!(notices(&game), 0);
        game.damage_animal(1, 1, 1.0);
        game.damage_animal(1, 1, 1.0);
        assert_eq!(notices(&game), 1);
        assert!(game.outbox.iter().any(|m| m.kind == PacketType::ChatMessageToPlayer
            && m.payload.ends_with(b"Kill: \"keeper\" killed \"Hazel\"\x00\x01")));
        for (id, actor) in [(2, -1), (3, 99)] {
            let mut bird = with_hen().animals.records[&1].clone();
            bird.id = i32::from(id);
            game.commit_animal(id, bird, &[], vec![]).unwrap();
            game.kill_animal(id, actor).unwrap();
            assert_eq!(notices(&game), 1);
        }
    }

    #[test]
    fn remove_animals_retires_registered_ground_and_local_carcass_only() {
        let mut game = with_hen();
        game.loaded_server_cells.insert((0, 0));
        game.kill_animal_with_records(1, 1, None, vec![]).unwrap();
        game.remove_active_animals(&[(75., 10., 0.)]).unwrap();
        assert_eq!(game.inventory.corpses_on(10, 10, 0), 1);
        game.remove_active_animals(&[(74., 10., 0.)]).unwrap();
        assert_eq!(game.inventory.corpses_on(10, 10, 0), 0);
        let mut game = with_hen();
        game.animals.known.entry(1).or_default().insert(1);
        game.remove_active_animals(&[(300., 10., 0.)]).unwrap();
        assert!(matches!(game.animals.records[&1].place, Place::Dead));
        assert!(!game.animals.known[&1].contains(&1));
        assert_eq!(game.inventory.corpses_on(10, 10, 0), 0);
    }

    #[test]
    fn animal_decay_uses_quarter_stages_and_retires_only_after_four() {
        let mut game = with_hen();
        game.kill_animal(1, 1).unwrap();
        game.loaded_server_cells.insert((0, 0));
        let start = game.world_age;
        game.sandbox.hours_for_corpse_removal = 24.;
        for (i, hours) in [5.9, 6., 12., 18., 24., 29.9, 30.].into_iter().enumerate() {
            game.world_age = start + hours;
            game.tick_corpse_expiry((i as u64 + 1) * 1001);
            let bodies = game.inventory.store().corpse_appearances_in_cell(0, 0);
            if hours == 30. {
                assert!(bodies.is_empty());
                assert!(game.animals.records[&1].carcass.is_none());
                break;
            }
            let bytes = &bodies[0].1;
            let end = 4 + u32::from_be_bytes(bytes[..4].try_into().unwrap()) as usize;
            assert_eq!(bytes[end - 6], (hours / 6.) as u8);
            assert_eq!(bytes[end + 17], 0);
            assert_eq!(game.animals.records[&1].carcass.as_ref().unwrap().meat, hours < 12.);
        }
    }

    #[test]
    fn editor_animal_death_and_removal_have_distinct_atomic_outcomes() {
        use nec_game::fixtures::store_with_failure_injection;
        use nec_persist::MemoryStore;
        for kill in [false, true] {
            let (store, fail) = store_with_failure_injection(Box::new(MemoryStore::new()));
            let mut game = hen_in_store(store);
            game.animals.known.entry(1).or_default().insert(1);
            let request = |g: &mut Game| {
                if kill {
                    let _ = g.kill_animal_with_records(1, -1, Some(DeathFeedback::Editor), Vec::new());
                } else {
                    g.remove_editor_animal(1);
                }
            };
            game.outbox.clear();
            fail();
            request(&mut game);
            assert!(game.outbox.is_empty() && game.animals.known[&1].contains(&1));
            assert!(matches!(game.animals.records[&1].place, Place::Ground));
            request(&mut game);
            assert!(!game.animals.known[&1].contains(&1));
            assert_eq!(game.inventory.corpses_on(10, 10, 0), usize::from(kill));
            assert_eq!(game.animals.records[&1].carcass.is_some(), kill);
            assert_eq!(game.outbox.iter().filter(|p| p.kind == PacketType::AnimalDeath).count(), usize::from(kill));
            assert!(!game.outbox.iter().any(|p| p.kind == PacketType::AddCorpseToMap));
        }
    }

    #[test]
    fn editor_revives_registered_animal_once_and_retires_its_butcher_reward() {
        let mut game = with_hen();
        let breed = game.animals.records[&1].breed.clone();
        let genome = game.animals.records[&1].genome.clone();
        game.kill_animal_with_records(1, 1, None, vec![]).unwrap();
        let (square, appearance) = game.inventory.store().corpse_appearances_in_cell(0, 0).remove(0);
        let body = nec_proto::lifecycle::DeadBody::saved_id(&appearance).unwrap().0;
        game.raise_ground_animal(square, body).unwrap();
        assert!(game.raise_ground_animal(square, body).is_none());
        assert_eq!(game.inventory.corpses_on(10, 10, 0), 0);
        assert!(game.inventory.store().get(&Key::Meta(butchery::reward_key(body))).is_none());
        let hen = &game.animals.records[&1];
        assert!(matches!(hen.place, Place::Ground));
        assert_eq!((hen.health, &hen.genome, &hen.breed), (1., &genome, &breed));
        assert!(hen.carcass.is_none());
    }

    #[test]
    fn remove_corpses_retires_ground_carcass_and_its_yield() {
        let mut game = with_hen();
        game.kill_animal_with_records(1, 1, None, vec![]).unwrap();
        let body = nec_proto::lifecycle::DeadBody::saved_id(&game.inventory.store().corpse_appearances_in_cell(0, 0)[0].1).unwrap().0;
        let reward = Key::Meta(butchery::reward_key(body));
        game.loaded_server_cells.insert((0, 0));
        assert_eq!(game.inventory.corpses_on(10, 10, 0), 1);
        game.remove_local_corpses(&[(10., 10., 0.)], 120.).unwrap();
        assert_eq!(game.inventory.corpses_on(10, 10, 0), 0);
        assert!(game.inventory.store().get(&reward).is_none());
        assert!(game.animals.records[&1].carcass.is_none());
        assert!(matches!(game.animals.records[&1].place, Place::Dead));
    }

    #[test]
    fn animal_death_commits_additional_effect_marker_with_corpse() {
        let mut game = with_hen();
        let marker = Key::Meta("test:animal-blast-marker".into());
        game.kill_animal_with_records(1, 1, None, vec![StoreWrite::put(marker.clone(), vec![1])]).unwrap();
        assert_eq!(game.inventory.store().get(&marker), Some(vec![1]));
        assert!(matches!(game.animals.records[&1].place, Place::Dead));
        assert!(game.animals.records[&1].carcass.is_some());
    }

    #[test]
    fn restored_resistance_uses_second_saved_allele_and_rejects_bad_genome() {
        let game = with_hen();
        let mut record = game.animals.records.get(&1).unwrap().clone();
        let allele = |value, dominant| nec_proto::animal::AnimalAllele {
            used: false,
            name: "resistance".into(), value, ratio: value, dominant, disorder: String::new(),
        };
        let gene = nec_proto::animal::AnimalGene { id: 42, name: "Resistance".into(), alleles: [allele(0.8, true), allele(1.2, false)] };
        record.genome = vec![gene.encode()];
        assert_eq!(Game::restored_animal_resistance(&record), Ok(Some(1.2)));
        record.genome.clear();
        assert_eq!(Game::restored_animal_resistance(&record), Ok(None));
        record.genome.push(vec![1]);
        assert!(Game::restored_animal_resistance(&record).is_err());
    }

    #[test]
    fn stock_animal_health_loss_multipliers_resolve_inherited_definitions() {
        let media = nec_game::find_media_dir().expect("installed animal assets");
        let species = populate_species(&media);
        for (kind, expected) in [("cow", 0.01), ("bull", 0.01), ("cowcalf", 0.05), ("hen", 0.1), ("cockerel", 0.1), ("chick", 0.2)] {
            assert_eq!(species[kind].health_loss_multiplier, expected, "{kind}");
        }
    }

    #[test]
    fn stock_husbandry_species_and_ranches_are_loaded_from_media() {
        let media = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../Client/media");
        if !media.is_dir() {
            return;
        }
        let animals = populate_species(&media);
        assert_eq!(animals["cow"].milk, 50.0);
        for (kind, breed, skin) in [
            ("cow", "angus", "Cow_Black"), ("cow", "simmental", "Cow_Brown_01"),
            ("bull", "angus", "Bull_Black"), ("ewe", "rambouillet", "Sheep_White"),
            ("hen", "leghorn", "chicken_white"), ("sow", "largeblack", "FarmPig_Black"),
        ] {
            let species = &animals[kind];
            let mut record = Record::newborn(1, kind.into(), (10, 10, 0), 0.);
            record.breed = Some(breed.into());
            let saved: Record = serde_json::from_slice(&serde_json::to_vec(&record).unwrap()).unwrap();
            assert!(species.breeds.contains_key(breed));
            assert_eq!(saved.breed(species), breed);
            assert_eq!(saved.skin(species), skin);
        }
        for kind in ["cow", "bull"] {
            assert_eq!(animals[kind].hunger_multiplier, 0.0035);
            assert_eq!(animals[kind].thirst_multiplier, 0.0065);
        }
        assert_eq!(animals["cockerel"].thirst_multiplier, 0.001);
        assert!(animals["cockerel"].sit_randomly);
        assert_eq!(animals["cockerel"].wander_mul, 500.0);
        assert_eq!(animals["ewe"].wool, 20.0);
        assert_eq!(animals["ram"].wool, 20.0);
        assert!(animals["hen"].eggs.is_some());
        assert!(animals["doe"].wild);
        assert_eq!(animals["sow"].breed, "landrace");
        let mut ranches = HashMap::new();
        let spawns = zone_spawns(&media, "Muldraugh, KY", &mut Vec::new(), &mut ranches);
        // 42.23 registers the nine polygons as well as the rectangles.
        let source = std::fs::read_to_string(media.join("maps/Muldraugh, KY/objects.lua")).unwrap();
        let authored = source.lines().filter(|l| l.contains("type = \"Ranch\"")).collect::<Vec<_>>();
        assert_eq!(authored.len(), 353);
        assert_eq!(authored.iter().filter(|l| l.contains("geometry = \"polygon\"")).count(), 9);
        assert_eq!(ranches.values().flatten().count(), 353);
        assert!(spawns.values().flatten().any(|animal| animal.kind == "hen"));
        assert!(spawns.values().flatten().any(|animal| animal.kind == "doe"));
        assert!(spawns.values().flatten().any(|animal| animal.kind == "sow"));
    }

    #[test]
    fn streamed_floor_updates_require_a_baseline_and_use_horizontal_range() {
        let mut game = with_hen();
        let at = (10, 10, 3);
        game.set_relevant_range(1, 9);
        game.positions.insert(1, (58., 58., 0.));
        game.positions.insert(2, (10., 10., 3.));
        game.outbox.clear();
        assert!(game.has_streamed_recipient(at));
        game.announce_streamed_floor_item(at, PacketType::AddItemToMap, vec![1]);
        assert_eq!(game.outbox.len(), 1);
        assert!(matches!(game.outbox[0].target, Target::Player(1)));
        game.positions.insert(1, (58.5, 58., 0.));
        assert!(!game.has_streamed_recipient(at));
        game.positions.insert(1, (10., 10., 0.));
        game.begin_chunk_baseline(1, 1, 1);
        assert!(!game.has_streamed_recipient(at));
        game.note_animal_chunk(2, 1, 1);
        assert_eq!(game.streamed_recipients(at).collect::<Vec<_>>(), [2]);
    }

    #[test]
    fn animal_sandbox_edits_only_take_effect_after_commit_and_survive_reopen() {
        let path = std::env::temp_dir().join(format!("animal-rules-{}.db", crate::server_nanos()));
        let db = || Box::new(nec_persist::SqliteStore::open(&path).unwrap());
        let (store, fail) = nec_game::fixtures::store_with_commit_failure_on(
            db(), nec_persist::Key::Meta("m7:sandbox:v1".into()),
        );
        let mut game = hen_in_store(store);
        game.setup_m7_options("", None, None).unwrap();
        game.load_services().unwrap();
        game.login_account(1, std::net::Ipv4Addr::LOCALHOST.into(), &nec_proto::Login {
            username: "keeper".into(),
            password: crate::game::services::FIXTURE_VERIFIER.into(),
            client_version: "42.23.0".into(),
            auth_type: 1,
        }).unwrap();
        game.mark_services_joined(1);
        let mut packet = vec![];
        nec_proto::connection::write_sandbox_options(&mut packet, &[
            ("AnimalAgeModifier", "3"), ("AnimalTrackChance", "1"),
            ("AnimalStatsModifier", "1"), ("AnimalMetaStatsModifier", "2"),
            ("AnimalMatingSeason", "false"), ("AnimalSoundAttractZombies", "false"),
            ("AnimalMetaPredator", "true"), ("AnimalPathChance", "6"),
        ], "Apocalypse");
        let params = |g: &Game| {
            let r = &g.animals.rules;
            (r.age_rate, r.track_chance, r.stats, r.meta_stats, r.tick_seasons, r.sound_attracts, r.meta_predator, r.path_chance)
        };
        let original = params(&game);
        assert!(game.on_sandbox_options(1, &packet).is_none());
        game.console_command("setrole keeper admin");
        fail();
        assert!(game.on_sandbox_options(1, &packet).is_none());
        assert_eq!(params(&game), original);
        game.on_sandbox_options(1, &packet).unwrap();
        let expected = (5, 1, 4.0, 2.0, false, false, true, 6);
        assert_eq!(params(&game), expected);
        drop(game);
        let mut reopened = hen_in_store(db());
        reopened.setup_m7_options("", None, None).unwrap();
        reopened.load_services().unwrap();
        assert_eq!(params(&reopened), expected);
        drop(reopened);
        std::fs::remove_file(path).unwrap();
    }

    pub(super) fn with_hen() -> Game {
        hen_in_store(Box::new(nec_persist::MemoryStore::new()))
    }

    fn hen_in_store(store: Box<dyn nec_persist::Store>) -> Game {
        use nec_game::{inventory::Inventory, loot::LootTables};
        let mut game = Game::new(Inventory::new(
            Box::new(nec_game::fixtures::FakeMap),
            store,
            nec_game::fixtures::catalog(),
            LootTables::default(),
            1,
        ));
        let at = (10, 10, 0);
        game.prepare_character(1, "keeper", 0, &[], &[], &[])
            .unwrap();
        game.positions.insert(1, (10.0, 10.0, 0.0));
        game.set_animal_view_width(1, 9);
        game.note_animal_chunk(1, 1, 1);
        game.animals.species.insert(
            "hen".into(),
            Species {
                breeds: HashMap::new(),
                kind: "hen".into(),
                breed: "rhodeisland".into(),
                texture: "chicken".into(),
                female: true,
                juvenile: false,
                fixed_juvenile_sex: None,
                stage: None,
                min_age_for_baby: None,
                min_age: 0,
                geriatric_age: 0,
                trailer_base_size: 30.0,
                size_days: None,
                pregnancy_interval: 0,
                min_enclosure: 0,
                weight_range: None,
                carried_definition: None,
                wild: false,
                can_be_milked: false,
                min_milk: 0.0,
                milk: 0.0,
                wool: 0.0,
                eggs: Some(EggLayer {
                    item: "Base.Egg".into(),
                    eggs_per_day: 1,
                    laying_month: 0,
                    hatch_hours: 21 * 24,
                    fertility_hours: 14 * 24,
                    child: Some("chick".into()),
                }),
                mate: None,
                founder_roster: None,
                pregnant_period: None,
                litter_size: LitterSize::default(),
                weight: 2.0,
                young: Some("chick".into()),
                dung: None,
                dung_chance: 0.0,
                attack_back: false,
                hutch_hours: (20, 7),
                stress_above_ground: false,
                stress_under_rain: false,
                rivalry: Default::default(),
                attack_if_stressed: false,
                can_thump: false,
                attack_dist: 0.0,
                attack_damage: 0.0,
                knockdown: false,
                laceration: false,
                sit_randomly: true,
                idle_animations: 5,
                sitting_animations: 1,
                happy_animations: 0,
                wander_mul: 500.0,
                hunger_trigger: 0.1,
                hunger_boost: 1.0,
                thirst_boost: 1.0,
                eat_distance: 1.,
                eat_grass: false,
                trough_food: vec!["Grass".into(), "Hay".into(), "AnimalFeed".into()],
                breed_milk: None,
                can_be_skeleton: false,
                eat_from_mother: false,
                can_lead: false,
                need_mom: false,
                hunger_multiplier: 0.0005,
                thirst_multiplier: 0.001,
                health_loss_multiplier: 0.1,
                wild_flee_timer: 0.,
                butchery: butchery::Definition::default(),
                blood_limits: None,
                trapping: None,
            },
        );
        let record = Record {
            invincible: false,
            forced_hutch: None,
            id: 1,
            spawn: "test-stall".into(),
            kind: "hen".into(),
            position: [10.5, 10.5, 0.0],
            origin: at,
            wander: 8,
            direction: 0,
            place: Place::Ground,
            hutch_slot: None,
            nesting: None,
            genome: Vec::new(),
            name: String::new(),
            health: 1.0,
            hunger: 0.1,
            thirst: 0.1,
            stress: 0.0,
            pet_timer: 0.0,
            born: -2400.0,
            female: None,
            initial_age_days: 0,
            domesticated: false,
            age_bonus: None,
            unloaded_hour: None,
            pen_left_hour: None,
            shelter_unloaded_at: None,
            promoted: false,
            body_size: None,
            size_day: None,
            body_weight: None,
            breed: None,
            updated: game.world_age,
            next_dung: game.world_age + 24.0,
            pen_midnight: None,
            lactation: None,
            milk: 0.0,
            wool: 0.0,
            eggs: 1,
            egg_day: None,
            fertility: None,
            inactive_fertility: None,
            inactive_pregnancy: None,
            yield_at: game.world_age + 24.0,
            pregnant_until: None,
            pregnancy: None,
            next_pregnancy: None,
            mother: None,
            tied: None,
            tether_paid: false,
            keeper_acceptance: BTreeMap::new(),
            story_stake: false,
            editor_skeleton: false,
            carcass: None,
            trapped: None,
        };
        game.commit_animal(1, record, &[], Vec::new()).unwrap();
        game
    }

    #[test]
    fn pending_herd_relays_motion_and_advances_past_a_rolled_back_animal() {
        use nec_persist::{SqliteStore, Store};
        let path = std::env::temp_dir().join(format!("necrod-herd-{}.db", std::process::id()));
        assert!(!path.exists());
        let mut game = hen_in_store(Box::new(SqliteStore::open_writer_fixture(&path).unwrap()));
        let mut second = game.animals.records[&1].clone();
        second.id = 2;
        second.spawn = "other-stall".into();
        second.position[0] += 1.0;
        game.commit_animal(2, second, &[], Vec::new()).unwrap();
        game.prepare_character(2, "neighbor", 0, &[], &[], &[]).unwrap();
        game.positions.insert(2, (12.0, 10.0, 0.0));
        game.tick_animals(1000);
        assert_eq!(game.animals.known[&1], HashSet::from([1, 2]));
        let saved = |game: &Game, id| game.animals.records[&id].write().unwrap();
        let first = saved(&game, 1);
        let other = saved(&game, 2);
        game.outbox.clear();
        let mut db = rusqlite::Connection::open(&path).unwrap();
        db.execute_batch("CREATE TRIGGER reject_hen BEFORE UPDATE ON meta
            WHEN new.name = 'm8:animal:1' BEGIN SELECT RAISE(ABORT, 'test rollback'); END;").unwrap();
        let lock = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate).unwrap();
        game.world_age += 0.03;
        game.tick_animals(1100);
        assert!(game.pending_animal.is_none());
        let sample_age = game.world_age;
        game.tick_animals(1600);
        assert!(game.write_pending());
        assert_eq!(saved(&game, 1).value, first.value);
        assert_eq!(saved(&game, 2).value, other.value);
        assert!(game.outbox.is_empty());
        let mut motion = [0; 34];
        motion[3..7].copy_from_slice(&10.1f32.to_be_bytes());
        motion[7..11].copy_from_slice(&10.0f32.to_be_bytes());
        let kind = PacketType::PlayerUpdateReliable;
        game.before_game_packet(1, kind, &motion);
        game.on_player_motion(kind, 1, &motion);
        assert!(game.outbox.iter().any(|p| p.kind == kind && p.target == Target::Player(2)));
        assert!(game.write_pending());
        lock.rollback().unwrap();
        drop(db);
        game.before_game_packet(1, PacketType::ItemStats, &[]);
        assert!(!game.write_pending());
        assert_eq!(saved(&game, 1).value, first.value);
        let after = saved(&game, 2);
        assert_ne!(after.value, other.value);
        assert_eq!(game.animals.records[&2].updated, sample_age);
        let updates: Vec<_> = game.outbox.iter().filter(|p| p.kind == PacketType::AnimalUpdateUnreliable).collect();
        assert_eq!(updates.len(), 1);
        assert_eq!(updates[0].target, Target::Player(1));
        assert_eq!(&updates[0].payload[12..14], &2_i16.to_be_bytes());
        drop(game);
        let reopened = SqliteStore::open(&path).unwrap();
        assert_eq!(reopened.get(&first.key), first.value);
        assert_eq!(reopened.get(&after.key), after.value);
        drop(reopened);
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn live_husbandry_and_motion_publish_each_interval_while_disk_is_locked() {
        use nec_persist::{SqliteStore, Store};
        let dir = std::env::temp_dir().join(format!("necrod-live-hen-{}", std::process::id()));
        std::fs::create_dir(&dir).unwrap();
        let path = dir.join("save.db");
        let mut game = hen_in_store(Box::new(SqliteStore::open_server(&path).unwrap()));
        game.prepare_character(2, "neighbor", 0, &[], &[], &[]).unwrap();
        game.positions.insert(2, (12.0, 10.0, 0.0));
        game.tick_animals(1000);
        assert!(game.animals.known[&1].contains(&1));
        game.inventory.store_mut().flush().unwrap();
        let initial = game.animals.records[&1].write().unwrap();
        let mut disk = rusqlite::Connection::open(&path).unwrap();
        let lock = disk.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate).unwrap();
        for now in [1600, 2200, 2800] {
            game.outbox.clear();
            game.world_age += 0.03;
            game.tick_animals(now);
            assert_eq!(game.animals.records[&1].updated, game.world_age);
            let current = game.animals.records[&1].write().unwrap();
            assert_ne!(current.value, initial.value);
            assert_eq!(game.inventory.store().get(&current.key), current.value);
            assert_eq!(game.outbox.iter().filter(|m| m.kind == PacketType::AnimalUpdateUnreliable
                && m.target == Target::Player(1)).count(), 1);
            let mut motion = [0; 34];
            motion[3..7].copy_from_slice(&10.1f32.to_be_bytes());
            motion[7..11].copy_from_slice(&10.0f32.to_be_bytes());
            let kind = PacketType::PlayerUpdateReliable;
            game.before_game_packet(1, kind, &motion);
            game.on_player_motion(kind, 1, &motion);
            assert!(game.outbox.iter().any(|m| m.kind == kind && m.target == Target::Player(2)));
            assert_eq!(lock.query_row("SELECT value FROM meta WHERE name='m8:animal:1'",
                [], |r| r.get::<_, Vec<u8>>(0)).unwrap(), *initial.value.as_ref().unwrap());
        }
        let last = game.animals.records[&1].write().unwrap();
        lock.rollback().unwrap();
        game.inventory.store_mut().flush().unwrap();
        drop(disk);
        drop(game);
        assert_eq!(SqliteStore::open_server(&path).unwrap().get(&last.key), last.value);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn husbandry_retries_a_busy_wal_before_committing_and_publishing_once() {
        use nec_persist::{SqliteStore, Store};
        let path = std::env::temp_dir().join(format!("necrod-hen-{}.db", std::process::id()));
        assert!(!path.exists());
        let mut game = hen_in_store(Box::new(SqliteStore::open_writer_fixture(&path).unwrap()));
        game.tick_animals(1000);
        assert!(game.animals.known[&1].contains(&1));
        let before = game.animals.records[&1].write().unwrap();
        let last = game.animals.last_update;
        game.outbox.clear();
        let mut writer = rusqlite::Connection::open(&path).unwrap();
        let lock = writer.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate).unwrap();
        assert!(!game.inventory.store().snapshots_pending());
        game.world_age += 0.03;
        game.tick_animals(1100);
        assert_eq!(game.animals.last_update, last);
        assert_eq!(game.animals.records[&1].write().unwrap().value, before.value);
        assert!(game.outbox.is_empty());
        lock.rollback().unwrap();
        drop(writer);

        // Retry with all elapsed age as soon as the writer is available.
        assert_eq!(game.animals.simulation_wait_since, Some(1100));
        game.world_age += 0.001;
        game.tick_animals(1200);
        assert!(game.pending_animal.is_some());
        game.resolve_world_writes(true);
        assert_eq!(game.animals.records[&1].updated, game.world_age);
        let after = game.animals.records[&1].write().unwrap();
        game.tick_animals(1201);
        assert_eq!(game.outbox.iter().filter(|p| p.kind == PacketType::AnimalUpdateUnreliable).count(), 1);
        drop(game);
        let reopened = SqliteStore::open(&path).unwrap();
        assert_eq!(reopened.get(&after.key), after.value);
        drop(reopened);
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn fleeing_cow_damages_only_the_fence_on_the_linked_trough_tile() {
        use super::super::topology::{Form, Object};
        let media = nec_game::find_media_dir().unwrap();
        let data = nec_game::GameData::load(&media, "Muldraugh, KY").unwrap();
        let mut game = Game::new(data.inventory(Box::new(nec_persist::MemoryStore::new()), 29));
        game.set_world(data.world.clone());
        game.load_topology(Some(&media)).unwrap();
        game.load_animal_fixtures().unwrap();
        let from = (10614, 10270, 0);
        let at = (10615, 10270, 0);
        let before = game.site(at).unwrap().sprites;
        let fence = Object {
            id: 1,
            name: "WoodFenceLvl1".into(),
            sprite: data.world.tiles().sprite_id("carpentry_02_40").unwrap(),
            health: 250,
            max_health: 250,
            form: Form::Thumpable {
                materials: Default::default(), north: false, frame: false, door: false,
                open: false, open_sprite: None, lock_key: -1, lock_code: 0,
                padlocked: false, entity_build: None, finish: None, container: false,
            },
        };
        game.commit_topology(at, vec![fence], &[], vec![]).unwrap();
        game.animals.species = populate_species(&media);
        let cow = Record::newborn(1, "cow".into(), from, -12000.);
        game.commit_animal(1, cow, &[], vec![]).unwrap();
        let mut genes = needs::Needs::default();
        genes.strength = Some(0.501);
        game.animals.needs.insert(1, genes);
        assert!(game.thump_animal_obstacle(1, at, 4000));
        assert_eq!(game.object_rows(at)[0].health, 99);
        assert!(!game.thump_animal_obstacle(1, at, 4100));
        assert!(game.thump_animal_obstacle(1, at, 8000));
        assert!(game.object_rows(at).is_empty());
        assert_eq!(game.site(at).unwrap().sprites, before);
        assert!(!game.thump_animal_obstacle(1, at, 12000));
    }

    #[test]
    fn animal_contact_roll_controls_relay_and_health_independently_of_client_damage() {
        use nec_proto::lifecycle::{PlayerHit, write_empty_hit_player};
        let media = nec_game::find_media_dir().unwrap();
        let data = nec_game::GameData::load(&media, "Muldraugh, KY").unwrap();
        let mut game = Game::new(data.inventory(Box::new(nec_persist::MemoryStore::new()), 29));
        let desc = nec_proto::default_survivor_desc("keeper", "");
        game.prepare_character(1, "keeper", 0, &[], &desc, &[]).unwrap();
        assert!(game.player_ready(1, (10631.5, 9466.5, 0.)));
        let registry = game.inventory.catalog().lookup("Base.Hammer").unwrap();
        let item = game.inventory.build_item(registry, 401).unwrap();
        game.inventory.insert_item(&ContainerId::PlayerInventory { player: 1 }, item).unwrap();
        game.hands.insert(1, (401, -1));
        game.animals.species = populate_species(&media);
        let mut cow = Record::newborn(1, "cow".into(), (10632, 9466, 0), -12000.);
        cow.health = 1.;
        game.commit_animal(1, cow, &[], vec![]).unwrap();
        game.animals.live_resistance.insert(1, Some(1.0));
        let mut packet = 1i16.to_be_bytes().to_vec();
        packet.extend(401i32.to_be_bytes());
        packet.push(1);
        packet.extend(158i32.to_be_bytes());
        write_empty_hit_player(&mut packet, 1);
        packet.extend(401i32.to_be_bytes());
        packet.push(1);
        packet.extend([0; 17]);
        packet.extend(99f32.to_be_bytes());
        packet.push(0);
        packet.extend(1i16.to_be_bytes());
        let mut entry = PlayerHit::decode(&packet).unwrap().entries.remove(0);
        let roll = |game: &mut Game, entry: &nec_proto::lifecycle::PlayerHitEntry| {
            game.melee_impact_rng = nec_game::loot::Rng::new(29);
            game.roll_character_contact(1, 1, entry, 0).unwrap().0.hits[0].damage
        };
        let damage = roll(&mut game, &entry);
        assert!(damage > 0. && damage < 2.);
        entry.hits[0].damage = 0.;
        assert_eq!(roll(&mut game, &entry), damage);
        entry.critical = true;
        assert!(roll(&mut game, &entry) >= damage * 2.);
        entry.hits[0].is_miss = true;
        assert_eq!(roll(&mut game, &entry), 0.);
        let mut empty = packet[..7].to_vec();
        let hits = std::mem::take(&mut entry.hits);
        entry.append_animal_relay(&mut empty, &packet);
        let empty = PlayerHit::decode(&empty).unwrap();
        assert!(empty.entries[0].hits.is_empty());
        assert_eq!(empty.entries[0].target, entry.target);

        entry.hits = hits;
        entry.hits[0].is_miss = false;
        entry.critical = false;
        entry.standing_shove = true;
        let shove = game.roll_character_contact(1, 1, &entry, 0).unwrap().0;
        assert!(shove.hits[0].ignore_damage);
        assert!(!shove.hits[0].is_miss);
        game.outbox.clear();
        game.melee_impact_rng = nec_game::loot::Rng::new(29);
        game.on_player_hit(1, &packet);
        let relay = game.outbox.iter().find(|msg| msg.kind == PacketType::PlayerHit).unwrap();
        let echoed = PlayerHit::decode(&relay.payload).unwrap();
        assert_eq!(echoed.entries[0].hits[0].damage, damage);
        assert!((game.animals.records[&1].health - (1. - damage * 0.2)).abs() < 0.00001);
    }

    #[test]
    fn wild_flight_uses_authored_timer_and_only_expires_after_a_surviving_hit() {
        let media = nec_game::find_media_dir().unwrap();
        let species = populate_species(&media);
        assert_eq!(species["doe"].wild_flee_timer, 700.);
        assert_eq!(species["rabkitten"].wild_flee_timer, 100.);
        assert_eq!(WildInjury::new(1, 0., 700., 0, 0.).remaining, 350.);
        assert_eq!(WildInjury::new(1, 0., 700., 10, 0.).remaining, 175.);
        let mut game = with_hen();
        game.animals.live_resistance.insert(1, Some(1.0));
        game.player_animal_hit(1, 1, 0.01);
        assert!(game.animals.wild_injuries.is_empty());
        game.animals.records.get_mut(&1).unwrap().spawn = "m8:migration:rabbit:1".into();
        game.animals.species.get_mut("hen").unwrap().wild_flee_timer = 300.;
        game.player_animal_hit(1, 1, 0.);
        assert!(game.animals.wild_injuries.is_empty());
        game.player_animal_hit(1, 1, 0.01);
        let wound = game.animals.wild_injuries[&1];
        assert!((150.0..300.0).contains(&wound.remaining));
        let duration = wound.remaining / (120. * game.sandbox.minutes_per_day());
        game.world_age += duration * 0.9;
        game.tick_wild_injuries();
        assert_eq!(game.animals.records[&1].place, Place::Ground);
        game.world_age += duration * 0.2;
        game.tick_wild_injuries();
        assert_ne!(game.animals.records[&1].place, Place::Ground);
        assert!(game.animals.wild_injuries.is_empty());
    }

    #[test]
    fn player_hit_uses_animal_resistance_and_species_loss_without_half_health_cap() {
        let mut game = with_hen();
        game.animals.live_resistance.insert(1, Some(1.0));
        game.player_animal_hit(1, 1, 0.4);
        assert!((game.animals.records[&1].health - 0.2).abs() < 0.00001);
        let mut game = with_hen();
        game.animals.species.get_mut("hen").unwrap().health_loss_multiplier = 0.01;
        game.animals.live_resistance.insert(1, Some(1.0));
        game.player_animal_hit(1, 1, 0.4);
        assert!((game.animals.records[&1].health - 0.92).abs() < 0.00001);
    }

    #[test]
    fn scene_stake_expires_on_cell_exit_but_player_tie_survives() {
        for temporary in [true, false] {
            let mut game = with_hen();
            let mut record = game.animals.records[&1].clone();
            let tie = Some((11, 10));
            record.tied = tie;
            record.story_stake = temporary;
            game.commit_animal(1, record, &[], vec![]).unwrap();
            let saved = game.inventory.store().meta(&format!("{PREFIX}1")).unwrap();
            let saved: Record = serde_json::from_slice(&saved).unwrap();
            let expected = if temporary { None } else { tie };
            assert_eq!(saved.tied, expected);
            game.positions.insert(1, (10., 10., 0.));
            game.update_loaded_server_cells();
            assert_eq!(game.animals.records[&1].tied, tie);
            game.positions.clear();
            game.update_loaded_server_cells();
            assert_eq!(game.animals.records[&1].tied, expected);
        }
    }

    #[test]
    fn animal_fire_contact_uses_live_flames_and_continues_after_leaving() {
        let mut game = with_hen();
        game.animals.known.entry(1).or_default().insert(1);
        let at = (10, 10, 0);
        let dt = 1.0 / (game.sandbox.minutes_per_day() * 2.5);
        game.test_brush_contact(at, true);
        game.tick_animal_fires(true);
        assert_eq!(game.animals.records[&1].health, 1.0);
        game.test_brush_contact(at, false);
        game.animals.records.get_mut(&1).unwrap().place = Place::Trailer(1);
        game.world_age += dt;
        game.tick_animal_fires(true);
        assert_eq!(game.animals.records[&1].health, 1.0);
        game.animals.records.get_mut(&1).unwrap().place = Place::Ground;
        game.world_age += dt;
        game.tick_animal_fires(true);
        assert!((game.animals.records[&1].health - 0.983584).abs() < 0.00001);
        assert!(game.animals.flights.contains_key(&1));
        game.animals.records.get_mut(&1).unwrap().position[0] += 2.0;
        game.world_age += dt;
        game.tick_animal_fires(false);
        assert!((game.animals.records[&1].health - 0.819424).abs() < 0.00001);
        game.world_age += 5.0 * dt;
        game.tick_animal_fires(false);
        assert!(game.animals.burning_since.is_empty());
        assert!(!game.animals.records.get(&1).is_some_and(|a| matches!(a.place, Place::Ground)));
    }

    #[test]
    fn vehicle_contact_uses_the_animal_weight_sent_to_clients() {
        let mut game = with_hen();
        assert_eq!(game.animal_impact(1), Some(([10.5, 10.5, 0.0], 2.0)));
        game.animals.records.get_mut(&1).unwrap().trapped = Some(trapping::CaughtBody {
            breed: "test".into(),
            weight: 1.25,
            size: 0.8,
        });
        assert_eq!(game.animal_impact(1), Some(([10.5, 10.5, 0.0], 1.25)));
        game.animals.records.get_mut(&1).unwrap().health = 0.0;
        assert!(game.animal_impact(1).is_none());
    }

    #[test]
    fn ongoing_watering_commits_one_dose_and_stock_stop_preserves_the_rest() {
        let mut game = with_hen();
        let container = ContainerId::PlayerInventory { player: 1 };
        let bottle = ItemRecord::fresh(3, 400_010);
        let bottle = FluidContainer::filled(1.0, "", "Water", 1.0)
            .unwrap()
            .write_item(&bottle)
            .unwrap();
        game.inventory.insert_item(&container, bottle).unwrap();
        let mut request = vec![9, 1, 0, 0];
        put_utf(&mut request, "ISGiveWaterToAnimal");
        put_utf(&mut request, "");
        put_i32(&mut request, 2);
        request.push(1);
        put_utf(&mut request, "animal");
        request.push(17);
        put_i16(&mut request, 1);
        request.push(1);
        put_utf(&mut request, "item");
        request.push(6);
        ContainerId::PlayerInventory { player: 0 }.write(&mut request);
        put_i32(&mut request, 400_010);
        let peer = "127.0.0.1:62211".parse().unwrap();
        game.on_net_timed_action(peer, 1, &request);
        assert_eq!(
            nec_proto::timed_action::NetTimedAction::decode(&game.outbox[0].payload)
                .unwrap()
                .duration,
            Some(-1)
        );
        game.skew_ms = 500;
        game.tick();
        let amount = |game: &mut Game| {
            FluidContainer::from_item(&game.own_inventory_item(1, &container, 400_010).unwrap())
                .unwrap()
                .amount()
        };
        assert!((amount(&mut game) - 0.95).abs() < 0.0001);
        game.on_general_action(1, &[9, 0, 0, 0]);
        game.skew_ms = 5_000;
        game.tick();
        assert!((amount(&mut game) - 0.95).abs() < 0.0001);
    }

    #[test]
    fn stock_hutch_floor_cleaning_consumes_owned_water_and_optional_bleach() {
        let media = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
        let data = nec_game::GameData::load(&media, "Muldraugh, KY").unwrap();
        let mut game = Game::new(data.inventory(Box::new(nec_persist::MemoryStore::new()), 81));
        game.set_world(data.world.clone());
        game.load_topology(Some(&media)).unwrap();
        game.load_animals(Some(&media), &data.game_map, AnimalRules::default())
            .unwrap();
        game.load_animal_fixtures().unwrap();
        game.prepare_character(1, "keeper", 0, &[], &[], &[])
            .unwrap();
        game.slots.insert(1, 0);

        let at = (10_760, 9_423, 0);
        game.positions.insert(1, (10_760.5, 9_423.5, 0.0));
        let sprite = data
            .world
            .tiles()
            .sprite_id("location_farm_accesories_01_50")
            .unwrap();
        game.build_animal_fixture(1, at, sprite, "ChickenHutch", 100, &[], Vec::new())
            .unwrap();
        let (index, _) = game.hutch_host(at).unwrap();
        let id = 1;
        let mut hen = with_hen().animals.records[&id].clone();
        hen.place = Place::Hutch(at);
        hen.position = [10_760.5, 9_423.5, 0.0];
        hen.hutch_slot = Some(0);
        game.commit_animal(id, hen, &[], Vec::new()).unwrap();
        game.advance_hutch_dirt(at, [4, 2]);
        assert_eq!(game.hutch_floor_dirt(at), 4.0);
        assert_eq!(game.hutch_nest_dirt(at), 2.0);
        game.world_age += 0.1;
        assert_eq!(game.hutch_floor_dirt(at), 4.0);

        let bag = ContainerId::PlayerInventory { player: 1 };
        let mut add = |kind| {
            let registry = game.inventory.catalog().lookup(kind).unwrap();
            let id = game.inventory.allocate_container_id();
            let item = game.inventory.build_item(registry, id).unwrap();
            game.inventory.insert_item(&bag, item).unwrap();
            id
        };
        let water = add("Base.WaterBottle");
        let bleach = add("Base.Bleach");
        let mop = add("Base.Mop");
        let request = |mop| {
            let mut out = vec![13, 1, 0, 0];
            put_utf(&mut out, "ISHutchCleanFloor");
            put_utf(&mut out, "");
            put_i32(&mut out, 4);
            out.push(1);
            put_utf(&mut out, "hutch");
            out.extend_from_slice(&[7, 1]);
            put_i16(&mut out, index as i16);
            put_i32(&mut out, at.0);
            put_i32(&mut out, at.1);
            out.push(at.2 as u8);
            for (key, item) in [("water", water), ("mop", mop), ("bleach", bleach)] {
                out.push(1);
                put_utf(&mut out, key);
                out.extend_from_slice(&[6, 7, 0, 0]);
                put_i32(&mut out, item);
            }
            out
        };
        let amount = |game: &mut Game, id| {
            let item = game.own_inventory_item(1, &bag, id).unwrap();
            game.inventory_fluid(&item).unwrap().amount()
        };
        let peer = "127.0.0.1:62211".parse().unwrap();
        let start_water = amount(&mut game, water);
        let start_bleach = amount(&mut game, bleach);
        game.on_net_timed_action(peer, 1, &request(mop + 1));
        game.skew_ms = 500;
        game.tick();
        assert_eq!(amount(&mut game, water), start_water);
        game.outbox.clear();
        game.on_net_timed_action(peer, 1, &request(mop));
        game.skew_ms = 1_000;
        game.tick();
        assert!((amount(&mut game, water) - (start_water - 0.01)).abs() < 0.0001);
        assert!((amount(&mut game, bleach) - (start_bleach - 0.002)).abs() < 0.0001);
        let published = game
            .outbox
            .iter()
            .find(|packet| packet.kind == PacketType::SyncIsoObject
                && packet.payload.get(15) == Some(&nec_proto::map_object::CLASS_HUTCH))
            .unwrap();
        let dirt = f32::from_be_bytes(published.payload[18..22].try_into().unwrap());
        assert!((dirt - 2.0).abs() < 0.01, "{dirt}");
        game.on_general_action(1, &[13, 0, 0, 0]);
        game.skew_ms = 4_000;
        game.tick();
        assert!((amount(&mut game, water) - (start_water - 0.01)).abs() < 0.0001);
        game.hutch_change(1, at, "nest").unwrap();
        assert_eq!(game.hutch_nest_dirt(at), 0.);
        assert_eq!(game.hutch_floor_dirt(at), 2.);
        game.advance_hutch_dirt(at, [1, 0]);
        for remaining in [2., 1., 0.] {
            assert_eq!(
                game.clean_hutch_floor(1, at, (&bag, water), (&bag, mop), None).unwrap(),
                remaining > 0.
            );
            game.world_age += 0.02;
            assert_eq!(game.hutch_floor_dirt(at), remaining);
        }
        assert!(!game.clean_hutch_floor(1, at, (&bag, water), (&bag, mop), None).unwrap());
        assert!((amount(&mut game, water) - (start_water - 0.04)).abs() < 0.0001);
        game.advance_hutch_dirt(at, [101, 99]);
        assert_eq!(game.hutch_floor_dirt(at), 100.);
        assert_eq!(game.hutch_nest_dirt(at), 99.);
    }

    #[test]
    fn carried_animal_replacement_rechecks_owner_and_commits_one_two_handed_item() {
        let media = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
        let data = nec_game::GameData::load(&media, "Muldraugh, KY").unwrap();
        let (store, fail) = nec_game::fixtures::store_with_failure_injection(
            Box::new(nec_persist::MemoryStore::new()));
        let mut game = Game::new(data.inventory(store, 39));
        game.load_animals(Some(&media), "", AnimalRules::default()).unwrap();
        for id in [1, 2] {
            let name = format!("keeper{id}");
            let desc = nec_proto::default_survivor_desc(&name, "test");
            game.prepare_character(id, &name, 0, &[], &desc, &[]).unwrap();
            game.positions.insert(id, (10.5, 10.5, 0.0));
        }
        let mut hen = with_hen().animals.records[&1].clone();
        hen.name = "Hazel".into();
        game.commit_animal(1, hen, &[], vec![]).unwrap();
        game.finish_animal_action(1, Job {
            id: 1, target: Some(("hen".into(), Place::Ground)),
            operation: Operation::Pickup, duration: 600,
        }).unwrap();
        let Place::Item(old) = game.animals.records[&1].place else { panic!("missing hen") };
        let job = Job {
            id: 1, target: Some(("hen".into(), Place::Item(old))),
            operation: Operation::KillCarried(old), duration: 1600,
        };
        let bag = ContainerId::PlayerInventory { player: 1 };
        game.outbox.clear();
        assert!(game.finish_animal_action(2, job.clone()).is_err());
        let moved = game.own_inventory_item(1, &bag, old).unwrap();
        game.inventory.apply_item_edits(&[ItemEdit {
            container: bag.clone(), remove: Some(old), insert: None,
        }], vec![]).unwrap();
        assert!(game.finish_animal_action(1, job.clone()).is_err());
        assert!(game.outbox.is_empty());
        game.inventory.insert_item(&bag, moved).unwrap();
        game.positions.insert(1, (20.5, 21.5, 0.0));
        game.finish_animal_action(1, job.clone()).unwrap();
        assert!(game.finish_animal_action(1, job).is_err());
        let Place::CarcassItem(new) = game.animals.records[&1].place else { panic!("missing carcass") };
        assert_ne!(old, new);
        assert_eq!(game.hands[&1], (new, new));
        assert_eq!(game.animals.records[&1].at(), (20, 21, 0));
        assert!(game.own_inventory_item(1, &bag, old).is_none());
        let item = game.own_inventory_item(1, &bag, new).unwrap();
        assert_eq!(Some(item.registry_id()), game.inventory.catalog().lookup("Base.CorpseAnimal"));
        assert_eq!(game.inventory.corpses_on(20, 21, 0), 0);
        assert!(!game.outbox.iter().any(|m| matches!(m.kind, PacketType::AnimalDeath | PacketType::AddCorpseToMap)));

        let source = ItemRef(bag.clone(), new);
        let next = butchery::FollowUp::Butcher;
        assert!(game.drop_carcass(1, source.clone(), next).is_err());
        let knife = game.inventory.catalog().lookup("Base.KitchenKnife").unwrap();
        let it = game.inventory.build_item(knife, 72).unwrap();
        game.inventory.insert_item(&bag, it).unwrap();
        assert!(game.drop_carcass(2, source.clone(), next).is_err());
        assert!(game.drop_carcass(1, source.clone(), butchery::FollowUp::Bones).is_err());
        game.outbox.clear();
        fail();
        assert!(game.drop_carcass(1, source.clone(), next).is_err());
        assert!(game.outbox.is_empty());
        assert_eq!(game.inventory.corpses_on(20, 21, 0), 0);
        assert!(game.own_inventory_item(1, &bag, new).is_some());
        assert_eq!(game.hands[&1], (new, new));
        game.drop_carcass(1, source.clone(), next).unwrap();
        assert!(game.drop_carcass(1, source, next).is_err());
        assert!(game.own_inventory_item(1, &bag, new).is_none());
        assert_eq!(game.hands[&1], (-1, -1));
        assert_eq!(game.inventory.corpses_on(20, 21, 0), 1);
        let mut callbacks = game.outbox.iter().filter(|m| m.kind == PacketType::ClientCommand);
        let msg = callbacks.next().unwrap();
        assert!(callbacks.next().is_none());
        assert_eq!(msg.target, Target::Player(1));
        let cmd = nec_proto::table::Command::read_body(0, &mut nec_proto::Reader::new(&msg.payload)).unwrap();
        assert_eq!(cmd.verb, "butcher");
        let Some(nec_proto::table::Value::DeadBody(id, kind)) =
            nec_proto::table::Value::get(&cmd.args, "corpse") else { panic!("no body") };
        let identity = (*id, *kind);
        assert!(game.take_animal_bones(1, identity).is_err());
        game.butcher_animal(1, identity).unwrap();
        assert!(game.butcher_animal(1, identity).is_err());
        let items = game.inventory.items_in(&bag).unwrap();
        let count = |s| items.iter().filter(|i| Some(i.registry_id()) == game.inventory.catalog().lookup(s)).count();
        assert_eq!(count("Base.ChickenFoot"), 2);
        assert_eq!(count("Base.ChickenWhole"), 1);
        assert!(count("Base.ChickenFeather") > 0);
        assert_eq!(game.inventory.corpses_on(20, 21, 0), 0);
    }

    #[test]
    fn stock_hook_actions_move_one_carcass_through_reload_and_allow_one_meat_yield() {
        stock_hook_round_trip(false, None);
    }

    #[test]
    fn stock_inventory_carcass_attaches_once_and_preserves_body_identity() {
        stock_hook_round_trip(true, None);
    }

    #[test]
    fn stock_hook_reselects_first_matching_vessel_even_when_full() {
        stock_hook_round_trip(false, Some(0));
        stock_hook_round_trip(false, Some(1));
    }

    fn stock_hook_round_trip(carried: bool, selected: Option<usize>) {
        use nec_proto::inventory::TransactionState;
        use nec_proto::timed_action::NetTimedAction;
        let media = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../Client/media");
        if !media.is_dir() {
            return;
        }
        let data = nec_game::GameData::load(&media, "Muldraugh, KY").unwrap();
        let name = format!(
            "necrod-m8-hook-{}-{}.sqlite",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        );
        let path = std::env::temp_dir().join(name);
        let open = || {
            let store = nec_persist::SqliteStore::open(&path).unwrap();
            let mut game = Game::new(data.inventory(Box::new(store), 39));
            game.set_world(data.world.clone());
            game.load_topology(Some(&media)).unwrap();
            game.load_animals(Some(&media), &data.game_map, AnimalRules::default())
                .unwrap();
            for (id, name) in [(1, "butcher"), (2, "observer")] {
                if game.resume_profile(id, name, 0).is_some() {
                    continue;
                }
                let mut desc = nec_proto::default_survivor_desc(name, "test");
                let start = desc
                    .windows(10)
                    .position(|word| word == b"unemployed")
                    .unwrap();
                let mut profession = Vec::new();
                put_utf(&mut profession, "carpenter");
                desc.splice(start - 2..start + 10, profession);
                game.prepare_character(id, name, 0, &[], &desc, &[])
                    .unwrap();
            }
            game
        };
        let mut game = open();
        let at = (10_735..10_755)
            .flat_map(|x| (9_400..9_420).map(move |y| (x, y, 0)))
            .find(|&at| {
                game.site(at).is_some_and(|square| {
                    square.room.is_none() && data.world.tiles().is_walkable_floor(&square.sprites)
                }) && !game.water_tile(at)
            })
            .unwrap();
        let position = [at.0 as f32 + 0.5, at.1 as f32 + 0.5, 0.0];
        let move_near = |game: &mut Game| {
            for id in [1, 2] {
                game.positions
                    .insert(id, (position[0], position[1], position[2]));
                let (wx, wy) = animal_chunk_at(at.0, at.1);
                game.set_animal_view_width(id, 9);
                game.note_animal_chunk(id, wx, wy);
            }
        };
        move_near(&mut game);
        let bag = ContainerId::PlayerInventory { player: 1 };
        for name in [
            "Base.Plank",
            "Base.Plank",
            "Base.Nails",
            "Base.Nails",
            "Base.LargeHook",
            "Base.Hammer",
        ] {
            let registry = game.inventory.catalog().lookup(name).unwrap();
            let id = game.inventory.allocate_container_id();
            let item = game.inventory.build_item(registry, id).unwrap();
            game.inventory.insert_item(&bag, item).unwrap();
        }
        let mut build = vec![42, 1, 0, 0];
        for coord in [at.0 as f32, at.1 as f32, 0.0] {
            build.extend(coord.to_be_bytes());
        }
        build.push(1);
        put_utf(&mut build, "crafted_04_120");
        crate::game::topology::legacy_build_table(&mut build, "ISButcheringHook");
        game.on_build_action(1, &build);
        game.skew_ms = 5_000;
        game.tick();
        let hook_index = game
            .butcher_hook_host(at)
            .expect("the stock build request installed a hook") as i16;
        assert!(game
            .inventory
            .items_in(&bag)
            .unwrap()
            .iter()
            .all(|item| game.inventory.catalog().lookup("Base.LargeHook")
                != Some(item.registry_id())));
        let mut cow = with_hen().animals.records[&1].clone();
        cow.kind = "cow".into();
        cow.body_weight = Some(478.0);
        cow.body_size = Some(1.0);
        cow.breed = Some("holstein".into());
        cow.position = position;
        cow.origin = at;
        cow.spawn.clear();
        let mut gene = Vec::new();
        put_i32(&mut gene, 1);
        put_utf(&mut gene, "strength");
        for allele in ["maternal", "paternal"] {
            put_utf(&mut gene, allele);
            gene.extend(1.0_f32.to_be_bytes());
            gene.extend(1.0_f32.to_be_bytes());
            gene.push(0);
            put_utf(&mut gene, "");
        }
        cow.genome.push(gene.clone());
        let mut ground = cow.clone();
        ground.id = 2;
        game.commit_animal(1, cow, &[], Vec::new()).unwrap();
        game.kill_animal(1, 1).unwrap();
        let square = (at.0.div_euclid(8), at.1.div_euclid(8));
        let stored_body = game
            .inventory
            .store()
            .corpses_in_chunk(square.0, square.1)
            .pop()
            .unwrap();
        let identity = nec_proto::lifecycle::DeadBody::saved_id(&stored_body.appearance).unwrap();
        assert!(stored_body
            .appearance
            .windows(gene.len())
            .any(|part| part == gene));
        let corpse_args = |payload: &mut Vec<u8>| {
            payload.push(16);
            put_i16(payload, identity.0);
            payload.push(identity.1);
        };
        let hook_animal = |payload: &mut Vec<u8>| {
            payload.push(17);
            put_i16(payload, 1);
        };
        let request = |id, kind, with_hook: bool, body: &dyn Fn(&mut Vec<u8>)| {
            let mut payload = vec![id, 1, 0, 0];
            put_utf(&mut payload, kind);
            put_utf(&mut payload, "");
            put_i32(&mut payload, if with_hook { 2 } else { 1 });
            payload.push(1);
            put_utf(&mut payload, "body");
            body(&mut payload);
            if with_hook {
                payload.push(1);
                put_utf(&mut payload, "hook");
                payload.extend([7, 1]);
                put_i16(&mut payload, hook_index);
                put_i32(&mut payload, at.0);
                put_i32(&mut payload, at.1);
                payload.push(0);
            }
            payload
        };
        let peer = "127.0.0.1:62212".parse().unwrap();
        let carcass_item = if carried {
            let mut pickup = vec![5, 1, 0, 0];
            put_utf(&mut pickup, "ISGrabCorpseAction");
            put_utf(&mut pickup, "");
            put_i32(&mut pickup, 2);
            pickup.push(1);
            put_utf(&mut pickup, "corpseBody");
            corpse_args(&mut pickup);
            pickup.push(1);
            put_utf(&mut pickup, "corpse");
            pickup.push(6);
            ContainerId::Undefined.write(&mut pickup);
            put_i32(&mut pickup, 123); // Unbound client preview item.
            game.on_net_timed_action(peer, 1, &pickup);
            pickup[0] = 6;
            game.on_net_timed_action(peer, 2, &pickup);
            game.skew_ms += 1_000;
            game.tick();
            let Place::CarcassItem(item_id) = game.animals.records[&1].place else {
                panic!("stock pickup failed to create the durable carcass item");
            };
            assert_eq!(game.inventory.corpses_on(at.0, at.1, 0), 0);
            assert_eq!(game.hands[&1], (item_id, item_id));
            assert_eq!(game.hands[&2], (-1, -1));
            let token = game.own_inventory_item(1, &bag, item_id).unwrap();
            assert_eq!(token.mod_data().unwrap().get_str("AnimalType"), Some("cow"));
            assert!((0.0..0.01).contains(&token.food().unwrap().age));
            let body_inventory =
                nec_proto::item::ItemContainerData::decode(&stored_body.inventory).unwrap();
            let saved = nec_proto::lifecycle::DeadBody::encode_saved(
                &stored_body.appearance,
                &body_inventory,
            )
            .unwrap();
            let byte_data = token.byte_data().unwrap();
            assert_eq!(&byte_data[..8], b"WVER\0\0\0\xfd");
            assert_eq!(&byte_data[8..], &saved[2..]);
            assert!(
                game.outbox
                    .iter()
                    .any(|message| message.kind == PacketType::Equip
                        && message.target == Target::Near)
            );

            drop(game);
            game = open();
            move_near(&mut game);
            assert_eq!(game.hands[&1], (item_id, item_id));
            assert_eq!(game.own_inventory_item(1, &bag, item_id), Some(token));
            assert!(
                matches!(game.animals.records[&1].place, Place::CarcassItem(id) if id == item_id)
            );
            Some(item_id)
        } else {
            None
        };
        game.outbox.clear();
        if let Some(item_id) = carcass_item {
            let item_args = |payload: &mut Vec<u8>| {
                payload.push(6);
                ContainerId::PlayerInventory { player: 0 }.write(payload);
                put_i32(payload, item_id);
            };
            game.on_net_timed_action(peer, 2, &request(7, "ISPutAnimalOnHook", true, &item_args));
            assert_eq!(
                NetTimedAction::decode(&game.outbox.last().unwrap().payload)
                    .unwrap()
                    .state,
                TransactionState::Reject
            );
            let attach = request(8, "ISPutAnimalOnHook", true, &item_args);
            game.on_net_timed_action(peer, 1, &attach);
            game.on_general_action(1, &[8, 0, 0, 0]);
            game.skew_ms += 6_000;
            game.tick();
            assert!(game.own_inventory_item(1, &bag, item_id).is_some());
            assert_eq!(game.hands[&1], (item_id, item_id));
            assert!(
                matches!(game.animals.records[&1].place, Place::CarcassItem(id) if id == item_id)
            );
            game.outbox.clear();
            game.on_net_timed_action(peer, 1, &attach);
            game.on_net_timed_action(peer, 1, &request(13, "ISPutAnimalOnHook", true, &item_args));
        } else {
            game.on_net_timed_action(
                peer,
                1,
                &request(8, "ISPutAnimalOnHook", true, &corpse_args),
            );
        }
        assert!(game
            .outbox
            .iter()
            .any(|message| message.kind == PacketType::NetTimedAction
                && NetTimedAction::decode(&message.payload).unwrap().state
                    == TransactionState::Accept));
        game.skew_ms += 6_000;
        game.tick();
        assert!(matches!(game.animals.records[&1].place, Place::Hook(host) if host == at));
        assert_eq!(game.inventory.corpses_on(at.0, at.1, 0), 0);
        if let Some(item_id) = carcass_item {
            assert!(game.own_inventory_item(1, &bag, item_id).is_none());
            assert_eq!(game.hands[&1], (-1, -1));
            assert_eq!(
                game.outbox
                    .iter()
                    .filter(
                        |message| message.kind == PacketType::RemoveInventoryItemFromContainer
                            && message.target == Target::Player(1)
                    )
                    .count(),
                1
            );
        }
        let baseline = game
            .outbox
            .iter()
            .find(|message| {
                message.kind == PacketType::AnimalUpdateReliable
                    && message.target == Target::Player(2)
                    && message.payload.get(4..8) == Some(&[0, 0, 0, 1])
            })
            .unwrap();
        let saved_end = baseline.payload.len() - 4;
        assert_eq!(baseline.payload[saved_end - 20], 1);
        assert_eq!(
            &baseline.payload[saved_end - 19..saved_end - 15],
            &at.0.to_be_bytes()
        );
        assert!(game
            .outbox
            .iter()
            .any(|message| message.kind == PacketType::SyncIsoObject
                && message.target == Target::Player(2)
                && message.payload.get(15) == Some(&nec_proto::map_object::CLASS_BUTCHER_HOOK)
                && message.payload.get(21) == Some(&1)));
        drop(game);

        let mut game = open();
        move_near(&mut game);
        assert_eq!(game.butcher_hook_host(at), Some(hook_index as usize));
        assert!(matches!(game.animals.records[&1].place, Place::Hook(host) if host == at));
        assert_eq!(game.inventory.corpses_on(at.0, at.1, 0), 0);
        // A second player cannot reuse this corpse on any hook after the first mount.
        assert!(game.find_butchery_body(2, identity).is_none());
        game.on_net_timed_action(peer, 2, &request(21, "ISPutAnimalOnHook", true, &corpse_args));
        assert_eq!(
            NetTimedAction::decode(&game.outbox.last().unwrap().payload).unwrap().state,
            TransactionState::Reject
        );
        // Installed cow values 360..950 kg and 1000..3500 cl. At 478 kg
        // the stock ratio is 118/472, so this animal starts with 16.25 L.
        let blood = |game: &Game| game.animals.records[&1].carcass.as_ref().unwrap().blood;
        // MovingObject type 4 is the animal's online ID, independent of
        // the hook's tile index. Check the observer's actual saved table.
        let check_hook_update = |game: &Game, expected: f64, parts: bool| {
            use nec_proto::table::{self, Value};
            let update = game.outbox.iter().rev().find(|msg| {
                msg.target == Target::Player(2) && msg.kind == PacketType::ObjectModData
                    && msg.payload.starts_with(&[4, 0, 1, 1])
            }).expect("nearby observer receives the hooked animal's mod data");
            let mut reader = nec_proto::Reader::new(&update.payload[4..]);
            let fields = table::read(&mut reader).unwrap();
            reader.finish().unwrap();
            assert_eq!(Value::get(&fields, "BloodQty"), Some(&Value::Number(expected)));
            assert_eq!(Value::get(&fields, "parts"), parts.then_some(&Value::Bool(true)));
        };
        assert_eq!(blood(&game), 16.25);
        if !carried {
            let registry = game.inventory.catalog().lookup("Base.Bucket").unwrap();
            let mut buckets = Vec::new();
            for level in if selected.is_some() {
                &[9., 8.][..]
            } else {
                &[0.][..]
            } {
                let id = game.inventory.allocate_container_id();
                let mut item = game.inventory.build_item(registry, id).unwrap();
                if *level > 0. {
                    let mut fluid = game.inventory_fluid(&item).unwrap();
                    fluid.add_pure("AnimalBlood", *level).unwrap();
                    item = fluid.write_item(&item).unwrap();
                }
                game.inventory.insert_item(&bag, item).unwrap();
                buckets.push(id);
            }
            let bucket = buckets[selected.unwrap_or(0)];
            let amount = |game: &mut Game| {
                let item = game.own_inventory_item(1, &bag, bucket).unwrap();
                game.inventory_fluid(&item).unwrap().amount()
            };
            let mut gather = request(12, "ISGatherBloodFromAnimal", true, &hook_animal);
            let count = 4 + 2 + "ISGatherBloodFromAnimal".len() + 2;
            assert_eq!(gather[count..count + 4], 2_i32.to_be_bytes());
            gather[count..count + 4].copy_from_slice(&3_i32.to_be_bytes());
            gather.push(1);
            put_utf(&mut gather, "bucket");
            gather.push(6);
            ContainerId::PlayerInventory { player: 0 }.write(&mut gather);
            put_i32(&mut gather, bucket);
            if selected.is_some() {
                // Only the six scripted 650 ms ticks should advance this
                // 3640 ms action, even when SQLite or the test host is busy.
                game.frozen_elapsed_ms = Some(game.started.elapsed().as_millis() as u64);
            }
            game.on_net_timed_action(peer, 1, &gather);
            let timed = game.timed.iter().find(|job| job.id == 12).unwrap();
            let super::super::Effect::Animal(job) = &timed.effect else { panic!("expected gathering") };
            assert_eq!(job.interval(), Some(600));
            if let Some(selected) = selected {
                assert_eq!(job.duration, 3640);
                // Five callbacks fit the captured 3.64 s window at 650 ms intervals.
                for _ in 0..5 {
                    game.skew_ms += 650;
                    game.tick();
                }
                let levels: Vec<_> = buckets
                    .iter()
                    .map(|id| {
                        let item = game.own_inventory_item(1, &bag, *id).unwrap();
                        game.inventory_fluid(&item).unwrap().amount()
                    })
                    .collect();
                assert_eq!(levels, if selected == 0 { [10., 8.] } else { [9.5, 10.] });
                assert_eq!(blood(&game), 13.75);
                game.skew_ms += 650;
                game.tick();
                assert!(!game.timed.iter().any(|a| a.id == 12));
                drop(game);
                std::fs::remove_file(path).unwrap();
                return;
            }
            assert_eq!(job.duration, 12040);
            assert_eq!(amount(&mut game), 0.0);
            game.skew_ms += 650;
            game.tick();
            assert_eq!(amount(&mut game), 0.5);
            assert_eq!(blood(&game), 15.75);
            game.skew_ms += 650;
            game.tick();
            assert_eq!(amount(&mut game), 1.0);
            game.cancel_timed_action(1, 12);
            assert_eq!(blood(&game), 15.25);
            game.world_age += 0.26 / game.sandbox.minutes_per_day();
            game.tick_butchery();
            assert_eq!(blood(&game), 14.75);
            check_hook_update(&game, 14.75, true);
            assert_eq!(amount(&mut game), 1.0);
            let sync = game.butchery_hook_sync(at, game.animals.records[&1].carcass.as_ref()).unwrap();
            let packet = nec_proto::inventory::SyncIsoObject::decode(&sync).unwrap();
            assert_eq!(packet.class_id, nec_proto::map_object::CLASS_BUTCHER_HOOK);
            assert_eq!(&packet.body[6..10], &14.75f32.to_be_bytes());
            assert_eq!(packet.body[10], 1);
            assert_eq!(&packet.body[11..15], &15.25f32.to_be_bytes());
        }
        game.on_net_timed_action(
            peer,
            1,
            &request(9, "ISRemoveMeatFromAnimal", true, &hook_animal),
        );
        game.on_net_timed_action(
            peer,
            2,
            &request(10, "ISRemoveMeatFromAnimal", true, &hook_animal),
        );
        assert_eq!(
            NetTimedAction::decode(&game.outbox.last().unwrap().payload).unwrap().state,
            TransactionState::Reject
        );
        game.tick();
        assert_eq!(game.animals.hook_users.get(&at), Some(&1));
        assert!(game.butchery_hook_sync(at, None).unwrap().ends_with(&[1, 0, 1]));
        game.skew_ms += 10_000;
        game.tick();
        assert!(game.animals.hook_users.is_empty());
        check_hook_update(&game, 0.0, false);
        let steaks = |game: &mut Game, actor| {
            let steak = game.inventory.catalog().lookup("Base.Steak").unwrap();
            game.inventory
                .items_in(&ContainerId::PlayerInventory { player: actor })
                .unwrap()
                .iter()
                .filter(|item| item.registry_id() == steak)
                .count()
        };
        let total = steaks(&mut game, 1) + steaks(&mut game, 2);
        assert!((16..30).contains(&total), "steaks {total}");
        assert_eq!(steaks(&mut game, 1) * steaks(&mut game, 2), 0);
        let winner = if steaks(&mut game, 1) > 0 { 1 } else { 2 };
        let inventory = ContainerId::PlayerInventory { player: winner };
        let items = game.inventory.items_in(&inventory).unwrap();
        let count = |name| {
            let code = game.inventory.catalog().lookup(name).unwrap();
            items.iter().filter(|e| e.registry_id() == code).count()
        };
        assert!((16..=33).contains(&count("Base.Beef")));
        assert!((5..=12).contains(&count("Base.AnimalSinew")));
        let steak = items
            .iter()
            .find(|e| e.saved_display_name() == Some("Steak (Poor Cut)"))
            .unwrap();
        let food = steak.food().unwrap();
        assert_eq!(food.base_hunger, food.hunger_change);
        assert!(game.bodies[&winner].condition.skill_xp("Butchering") > 0.);
        assert!(game
            .inventory
            .store()
            .meta(&butchery::reward_key(identity.0))
            .is_none());
        game.on_net_timed_action(
            peer,
            1,
            &request(11, "ISRemoveAnimalFromHook", true, &hook_animal),
        );
        game.skew_ms += 6_000;
        game.tick();
        assert!(matches!(game.animals.records[&1].place, Place::Dead));
        assert_eq!(game.inventory.corpses_on(at.0, at.1, 0), 1);
        let restored = game
            .inventory
            .store()
            .corpses_in_chunk(square.0, square.1)
            .pop()
            .unwrap();
        assert_eq!(
            nec_proto::lifecycle::DeadBody::saved_id(&restored.appearance).unwrap(),
            identity
        );
        game.on_net_timed_action(
            peer,
            1,
            &request(12, "ISButcherAnimal", false, &corpse_args),
        );
        game.skew_ms += 20_000;
        game.tick();
        assert_eq!(steaks(&mut game, 1) + steaks(&mut game, 2), total);
        assert_eq!(game.inventory.corpses_on(at.0, at.1, 0), 1);
        game.sandbox.hours_for_corpse_removal = -1.;
        game.commit_animal(2, ground, &[], Vec::new()).unwrap();
        game.kill_animal(2, 1).unwrap();
        let fresh = game
            .inventory
            .store()
            .corpses_in_chunk(square.0, square.1)
            .into_iter()
            .find(|r| r.square.index == 1)
            .unwrap();
        let ground_id = nec_proto::lifecycle::DeadBody::saved_id(&fresh.appearance).unwrap();
        let stages = |appearance: &[u8]| {
            let end = 4 + u32::from_be_bytes(appearance[..4].try_into().unwrap()) as usize;
            // Visual precedes inventory flag and container ID. Tail includes two link counts.
            (appearance[end - 6], appearance[end + 17])
        };
        assert_eq!(stages(&fresh.appearance), (0, 0));
        // Disabled ground decay must preserve the full yield even three days later.
        game.world_age += 72.;
        let before = steaks(&mut game, 1);
        game.butcher_animal(1, ground_id).unwrap();
        let skeleton = game.inventory.store().corpses_in_chunk(square.0, square.1)
            .into_iter().find(|r| r.square == fresh.square).unwrap();
        assert_eq!(stages(&skeleton.appearance), (1, 2));
        assert!((6..=11).contains(&(steaks(&mut game, 1) - before)));
        assert!(game.butcher_animal(1, ground_id).is_err());
        assert_eq!(game.inventory.corpses_on(at.0, at.1, 0), 2);
        let head = game
            .inventory
            .catalog()
            .lookup("Base.Cow_Head_Holstein")
            .unwrap();
        assert_eq!(
            game.inventory
                .items_in(&bag)
                .unwrap()
                .iter()
                .filter(|e| e.registry_id() == head)
                .count(),
            1
        );
        // Harvested head cannot yield a second skull. Test direct and
        // inventory continuations against the same saved Holstein skeleton.
        if carried {
            game.pick_up_carcass(1, ground_id).unwrap();
            let Place::CarcassItem(item) = game.animals.records[&2].place else { panic!() };
            game.drop_carcass(1, ItemRef(bag.clone(), item), butchery::FollowUp::Bones).unwrap();
        }
        game.take_animal_bones(1, ground_id).unwrap();
        assert!(game.take_animal_bones(2, ground_id).is_err());
        let haul = game.inventory.items_in(&bag).unwrap();
        let received = |name| haul.iter().any(|e| Some(e.registry_id()) == game.inventory.catalog().lookup(name));
        assert!(received("Base.AnimalBone") && received("Base.LargeAnimalBone"));
        assert!(!received("Base.Cow_Skull"));
        assert_eq!(game.inventory.corpses_on(at.0, at.1, 0), 1);
        drop(game);
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn footprint_bounds_and_calendar_follow_stock_track_direction() {
        for (direction, dx, dy) in [
            (0, 1, 5), (1, 4, 2), (2, 1, 5), (3, 4, 2),
            (4, 1, 5), (5, 2, 4), (6, 1, 5), (7, 2, 4),
        ] {
            let track = Track {
                kind: TraceKind::Footstep, item: None,
                at: (100, 200, 0), direction, animal: "deer".into(),
                age: 12.5, revealed: true, stock_direction: true,
            };
            let sites: Vec<_> = track.footprint().collect();
            assert_eq!(sites.first(), Some(&(100 - dx, 200 - dy, 0)));
            assert_eq!(sites.last(), Some(&(100 + dx, 200 + dy, 0)));
            assert_eq!(sites.len(), ((2 * dx + 1) * (2 * dy + 1)) as usize);
            let mut wire = Vec::new();
            let mut start = super::super::health::WorldStart::DEFAULT;
            start.month = 12;
            track.encode(&mut wire, start);
            assert_eq!(&wire[wire.len()-9..wire.len()-1], &Game::calendar_ms_from(12.5, start).to_be_bytes());
        }
    }

    #[test]
    fn hidden_tracks_replicate_debug_and_discovery_to_their_own_audiences() {
        let mut game = with_hen();
        let media = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
        game.set_world(std::sync::Arc::new(
            nec_game::WorldMap::open(&media, "Muldraugh, KY").unwrap(),
        ));
        game.animals.footstep = Footstep::load(&media);
        game.bodies.get_mut(&1).unwrap().condition.tracking_xp = 23_775.0;
        assert_eq!(
            game.console_command("adduser trackeradmin necrod-fixture"),
            "Account updated."
        );
        assert_eq!(
            game.console_command("setrole trackeradmin admin"),
            "Account updated."
        );
        let login = nec_proto::Login {
            username: "trackeradmin".into(),
            password: super::super::services::FIXTURE_VERIFIER.into(),
            client_version: "42.23.0".into(),
            auth_type: 1,
        };
        game.login_account(2, std::net::Ipv4Addr::LOCALHOST.into(), &login)
            .unwrap();
        game.mark_services_joined(2);
        let at = (10_745, 9_412, 0);
        for actor in [1, 2] {
            game.positions
                .insert(actor, (at.0 as f32, at.1 as f32, 0.0));
        }
        game.outbox.clear();

        let track = Track {
            kind: TraceKind::Footstep, item: None,
            at,
            direction: 6,
            animal: "deer".into(),
            age: game.world_age,
            revealed: false,
            stock_direction: true,
        };
        assert!(game.persist_animal_tracks(vec![track.clone()]));
        game.debug_animal_track(&track, true);
        assert_eq!(game.outbox.len(), 1);
        assert_eq!(game.outbox[0].target, Target::Player(2));
        assert_eq!(game.outbox[0].kind, PacketType::ManageAnimalTrackOnWorldMap);
        assert_eq!(game.outbox[0].payload[0], 1);

        game.positions.insert(3, (at.0 as f32 + 500., at.1 as f32, 0.));
        game.outbox.clear();
        game.on_animal_packet(1, PacketType::AnimalTracks, &0_i16.to_be_bytes());
        assert!(game.animals.tracks[0].revealed);
        assert_eq!(game.outbox.len(), 3);
        assert_eq!(game.outbox[2].kind, PacketType::PlayerXp);
        for id in [1, 2] {
            assert!(game.outbox[..2].iter().any(|message| {
                message.target == Target::Player(id) && message.kind == PacketType::AnimalTracks
            }));
        }
        assert_eq!(game.outbox[0].payload, game.outbox[1].payload);
        let payload = &game.outbox[1].payload;
        assert_eq!(&payload[..2], &1_i16.to_be_bytes());
        let timestamp = i64::from_be_bytes(
            payload[payload.len() - 9..payload.len() - 1]
                .try_into()
                .unwrap(),
        );
        assert_eq!(timestamp, Game::world_calendar_ms(track.age));
        assert_eq!(payload.last(), Some(&1));
        assert_eq!(
            &payload[payload.len() - 13..payload.len() - 9],
            &6_i32.to_be_bytes()
        );
        assert!(game.bodies[&1].condition.tracking_xp > 23_775.0);

        let sites: Vec<_> = track.footprint().collect();
        assert_eq!(sites.len(), 33);
        assert_eq!(sites[0], (10744, 9407, 0));
        let snapshot = |game: &Game| sites.iter().map(|&pos| game.objects_on_site(pos).len()).collect::<Vec<_>>();
        let prints = snapshot(&game);
        assert_eq!(prints[0], 1);
        game.outbox.clear();
        game.on_animal_packet(1, PacketType::AnimalTracks, &0_i16.to_be_bytes());
        assert_eq!(game.outbox.len(), 2);
        assert!(game.outbox.iter().all(|m| m.kind == PacketType::AnimalTracks));
        assert_eq!(snapshot(&game), prints);
        for (command, visible) in [("invisible -true", false), ("invisible -false", true)] {
            game.staff_mode_command(Some(2), command).unwrap();
            assert_eq!(game.can_see_player(1, 2), visible);
            game.outbox.clear();
            game.send_track_replies(2, vec![game.animals.tracks[0].clone()]);
            assert_eq!(game.outbox.len(), if visible { 2 } else { 1 });
            assert!(game.outbox.iter().any(|m| m.target == Target::Player(2)));
            assert_eq!(game.outbox.iter().any(|m| m.target == Target::Player(1)), visible);
        }
        game.outbox.clear();
        game.world_age += TRACK_LIFETIME - 0.01;
        game.expire_animal_tracks();
        assert_eq!(game.animals.tracks.len(), 1);
        game.world_age = track.age + TRACK_LIFETIME;
        game.expire_animal_tracks();
        assert!(game.animals.tracks.is_empty());
        assert_eq!(game.outbox.len(), 1);
        assert_eq!(game.outbox[0].target, Target::Player(2));
        assert_eq!(
            game.outbox[0].payload,
            [
                vec![0],
                at.0.to_be_bytes().to_vec(),
                at.1.to_be_bytes().to_vec()
            ]
            .concat()
        );
        assert!(matches!(
            game.objects_on_site(sites[0])[0].form,
            Form::Fixture { class: 39, .. }
        ));
        game.outbox.clear();
        game.on_animal_packet(1, PacketType::AnimalTracks, &0_i16.to_be_bytes());
        assert!(game.outbox.is_empty());
        assert_eq!(snapshot(&game), prints);
    }

    #[test]
    fn stress_alone_does_not_trigger_a_rivalry() {
        let mut game = with_hen();
        let species = game.animals.species.get_mut("hen").unwrap();
        species.attack_if_stressed = true;
        species.attack_damage = 1.0;
        species.attack_dist = 2.0;
        let mut source = game.animals.records[&1].clone();
        let mut target = source.clone();
        target.id = 2;
        target.position[0] += 1.0;
        game.commit_animal(2, target, &[], Vec::new()).unwrap();

        game.resolve_animal_encounter(1, (10, 10, 0), 1_000);
        assert!(game.outbox.is_empty());
        source.stress = 0.9;
        game.commit_animal(1, source, &[], Vec::new()).unwrap();
        game.resolve_animal_encounter(1, (10, 10, 0), 1_001);
        game.resolve_animal_encounter(1, (10, 10, 0), 1_002);
        assert_eq!(game.animals.records[&2].health, 1.0);
        assert!(!game.outbox.iter().any(|m| m.kind == PacketType::AnimalHitAnimal));
    }

    #[test]
    fn nine_chunk_grid_stops_baseline_replies_after_the_stock_ranch_teleport() {
        let mut game = with_hen();
        let ranch = (10_718.5, 9_393.5, 0.0);
        let road = (10_755.5, 9_425.5, 0.0);
        let mut hen = game.animals.records[&1].clone();
        hen.position = [10_718.55, 9_390.47, 0.0];
        hen.origin = hen.at();
        let ranch_chunk = animal_chunk_at(hen.origin.0, hen.origin.1);
        game.commit_animal(1, hen, &[], Vec::new()).unwrap();
        game.positions.insert(1, ranch);
        game.recenter_animal_view(1, ranch.0, ranch.1);
        let mut request = Vec::new();
        put_i32(&mut request, 0);
        put_i32(&mut request, 1);
        put_i16(&mut request, 1);

        game.on_animal_packet(1, PacketType::AnimalUpdateReliable, &request);
        assert!(
            game.outbox.is_empty(),
            "a relevant but unstreamed host cannot be constructed"
        );
        game.note_animal_chunk(1, ranch_chunk.0, ranch_chunk.1);
        game.on_animal_packet(1, PacketType::AnimalUpdateReliable, &request);
        assert_eq!(game.outbox[0].kind, PacketType::AnimalUpdateReliable);
        game.outbox.clear();

        game.teleport_service_player(1, road);
        game.tick_animals(1_000);
        assert!(game
            .outbox
            .iter()
            .any(|message| message.kind == PacketType::AnimalOwnership
                && message.payload == animal::ownership_deleted(&[1])));
        game.outbox.clear();
        for _ in 0..100 {
            game.on_animal_packet(1, PacketType::AnimalUpdateReliable, &request);
        }
        assert!(
            game.outbox.is_empty(),
            "a lost animal must not trigger another baseline"
        );

        game.teleport_service_player(1, ranch);
        game.outbox.clear();
        game.on_animal_packet(1, PacketType::AnimalUpdateReliable, &request);
        assert!(
            game.outbox.is_empty(),
            "old delivery is not a new view after re-entry"
        );
        game.note_animal_chunk(1, ranch_chunk.0, ranch_chunk.1);
        game.on_animal_packet(1, PacketType::AnimalUpdateReliable, &request);
        assert_eq!(game.outbox[0].kind, PacketType::AnimalUpdateReliable);
    }

    #[test]
    fn client_animal_requests_can_refresh_a_baseline_without_owning_the_animal() {
        let mut game = with_hen();
        let mut request = Vec::new();
        put_i32(&mut request, 1);
        put_i16(&mut request, 1); // an untrusted deletion
        put_i32(&mut request, 1);
        put_i16(&mut request, 1);
        game.on_animal_packet(1, PacketType::AnimalUpdateReliable, &request);
        let bytes = &game.outbox[0].payload;
        assert_eq!(&bytes[0..10], &[0, 0, 0, 0, 0, 0, 0, 1, 0, 1]);
        let saved_len = i32::from_be_bytes(bytes[10..14].try_into().unwrap()) as usize;
        let saved = &bytes[bytes.len() - saved_len - 4..bytes.len() - 4];
        assert_eq!(&saved[..16], &[0; 16]);
        assert_eq!(&saved[saved.len() - 2..], &[0, 1]);
        game.kill_animal(1, 1).unwrap();
        assert!(matches!(game.animals.records[&1].place, Place::Dead));
        let corpse = game.inventory.store().corpses_in_chunk(1, 1).pop().unwrap();
        assert!(nec_proto::lifecycle::DeadBody::saved_id(&corpse.appearance).is_ok());
        assert_eq!(game.animals.records[&1].spawn, "test-stall");
    }
}

fn milk_kind(species: &str) -> &'static str {
    if species == "ewe" {
        "SheepMilk"
    } else {
        "CowMilk"
    }
}
