use super::medical::consumption::fluid_item_update;
use super::topology::{At, Form, Object};
use super::{Game, Target};
use nec_game::body_damage::{BodyHealth, Part};
use nec_game::crops::{self, Crop};
use nec_game::inventory::ItemEdit;
use nec_game::loot::Rng;
use nec_persist::{Key, StoreWrite};
use nec_proto::fluid::FluidContainer;
use nec_proto::health::perk_level;
#[cfg(test)]
use nec_proto::health::SavedProfile;
use nec_proto::inventory::ContainerId;
use nec_proto::services::{put_i16, put_i32, put_utf};
use nec_proto::table::{self, Command, Table, Value};
use nec_proto::timed_action::{self, Argument, TimedRequest};
use nec_proto::{PacketType, Reader};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap};
use std::io;
use std::path::Path;

mod authored;
mod moisture;
use moisture::{moisture_tick, MoistureStep};

const FARM: &str = "farming";
const PREFIX: &str = "m8:plot:";
const FURROW: &str = "vegetation_farming_01_1";
const WATER_LITRES_PER_USE: f32 = 0.2;
const MOISTURE_PER_WATER_USE: f32 = 10.0;
const WATER_SYNC_DELAY_MS: u64 = 400;
const WATER_SYNC_WINDOW_MS: u64 = 5_000;

/// Publish only after the plot record and its square have committed together.
struct PlotUpdate {
    at: At,
    index: usize,
    replacement: Option<(Plot, Object, Table)>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct Plot {
    id: i32,
    crop: Option<String>,
    stage: i32,
    moisture: f32,
    health: f32,
    fertilizer: u8,
    #[serde(default)]
    compost: bool,
    #[serde(default)]
    cursed: bool,
    #[serde(default)]
    bonus_yield: bool,
    pests: [f32; 4],
    last_water: f64,
    next_grow: f64,
    last_update: f64,
    #[serde(default)]
    moisture_tick: Option<i64>,
    exterior: bool,
    #[serde(default)]
    weeds: bool,
    owner: i16,
    #[serde(default)]
    owner_profile: Option<String>,
    // Dedicated ISSeedActionNew stores getPlayerNum(), not the online ID.
    #[serde(default)]
    seed_slot: Option<i16>,
    #[serde(default)]
    harvest_cycle: u32,
    #[serde(default)]
    harvested: bool,
    #[serde(default)]
    destroyed: bool,
    #[serde(default)]
    bad_care: bool,
    sprite: String,
    name: String,
}

impl Plot {
    fn stress_multiplier(&self) -> f32 {
        let curse = if self.cursed { 2.0 } else { 1.0 };
        curse * if self.weeds { 2.0 } else { 1.0 }
    }

    fn water_needed(&self, crop: &Crop) -> i32 {
        if self.stage > 0 {
            crop.later_water.unwrap_or(crop.water)
        } else {
            crop.water
        }
    }

    fn refresh_sprite(&mut self, crop: &Crop) {
        let vitality = self.health.min(self.moisture);
        let disease = self.pests[0].max(self.pests[1]).max(self.pests[3]);
        let sprites = if self.health <= 0.0 {
            &crop.dead_sprites
        } else if vitality < 25.0 || disease >= 30.0 {
            &crop.dying_sprites
        } else if vitality < 50.0 || disease >= 10.0 || self.fertilizer > 1 {
            &crop.unhealthy_sprites
        } else {
            &crop.sprites
        };
        let stage = self.stage.max(0) as usize;
        if let Some(sprite) = sprites.get(stage).or_else(|| crop.sprites.get(stage)) {
            self.sprite.clone_from(sprite);
        }
    }

    fn die(&mut self, crop: &Crop) {
        self.health = 0.0;
        self.next_grow = 0.0;
        self.moisture = 0.0;
        self.pests = [0.0; 4];
        self.weeds = false;
        self.cursed = false;
        self.compost = false;
        self.bonus_yield = false;
        self.refresh_sprite(crop);
    }

    fn fertilize(&mut self, crop: &Crop, compost: bool, winter: bool, skill: u8, rng: &mut Rng) {
        if compost {
            if self.compost {
                return;
            }
            self.compost = true;
        } else {
            self.fertilizer = self.fertilizer.saturating_add(1);
            if self.fertilizer > 1 {
                self.cursed |= self.fertilizer > 2;
                self.health -= 25.0;
                if self.health <= 0.0 {
                    self.die(crop);
                }
                return;
            }
        }
        if winter {
            return;
        }
        self.next_grow = (self.next_grow - if self.weeds { 20.0 } else { 40.0 }).max(1.0);
        // Stock nbOfGrow is one-based, Plot.stage is zero-based.
        if crop
            .harvest_level
            .map_or(!self.weeds, |level| self.stage + 1 < level)
        {
            self.health = (self.health + 10.0).min(100.0);
        }
        if self.stage <= 2 && !self.cursed && !self.weeds && rng.below(20) < 9 + u32::from(skill) {
            self.bonus_yield = true;
        }
    }

    fn ready(&self, crop: &Crop) -> bool {
        self.health > 0.0 && !self.harvested && self.stage >= crop.harvest
    }

    fn state(&self, crop: Option<&Crop>, owner: i16) -> Table {
        let mature = crop.is_some_and(|crop| self.ready(crop));
        let seed = crop.is_some_and(|crop| self.ready(crop) && self.stage >= crop.full_grown);
        let number = |key, n| field(key, Value::Number(n));
        let boolean = |key, value| field(key, Value::Bool(value));
        let mut state = vec![
            field(
                "state",
                text(if self.destroyed {
                    "destroyed"
                } else if self.harvested {
                    "harvested"
                } else if self.health <= 0.0 {
                    "dead"
                } else if self.crop.is_some() {
                    "seeded"
                } else {
                    "plow"
                }),
            ),
            number("owner", f64::from(owner)),
            number(
                "nbOfGrow",
                f64::from(self.stage + i32::from(self.crop.is_some())),
            ),
            field("typeOfSeed", text(self.crop.as_deref().unwrap_or("none"))),
            number("waterLvl", f64::from(self.moisture)),
            number(
                "waterNeeded",
                f64::from(crop.map_or(0, |crop| self.water_needed(crop))),
            ),
            number("lastWaterHour", self.last_water),
            number("health", f64::from(self.health)),
            number("fertilizer", f64::from(self.fertilizer)),
            number("mildewLvl", f64::from(self.pests[0])),
            number("aphidLvl", f64::from(self.pests[1])),
            number("fliesLvl", f64::from(self.pests[2])),
            number("slugsLvl", f64::from(self.pests[3])),
            boolean("exterior", self.exterior),
            boolean("hasSeed", seed),
            boolean("hasVegetable", mature),
            boolean("badCare", self.bad_care),
            boolean("hasWeeds", self.weeds),
            boolean("cursed", self.cursed),
            boolean("compost", self.compost),
            boolean("bonusYield", self.bonus_yield),
            boolean("naturalLight", self.exterior),
            field("spriteName", text(&self.sprite)),
            field("objectName", text(&self.name)),
        ];
        // SPlantGlobalObject keeps these nil on a fresh furrow. In particular
        // the cursor itself selects 100 when no upper water bound exists.
        if let Some(crop) = crop {
            let max_water = if self.stage > 0 {
                crop.later_water_max.or(crop.water_max)
            } else {
                crop.water_max
            };
            if let Some(limit) = max_water {
                state.push(number("waterNeededMax", f64::from(limit)));
            }
            state.push(number("nextGrowing", self.next_grow));
        }
        state
    }
}

pub(super) fn text(value: &str) -> Value {
    Value::Text(value.to_owned())
}
pub(super) fn field(key: &str, value: Value) -> (Value, Value) {
    (text(key), value)
}

#[derive(Clone, Copy)]
pub struct FarmRules {
    resilience: u8,
    growing_seasons: bool,
    speed: f64,
    kill_inside: bool,
    place_aboveground: bool,
}

impl Default for FarmRules {
    fn default() -> Self {
        Self {
            resilience: 3,
            growing_seasons: true,
            speed: 1.0,
            kill_inside: true,
            place_aboveground: false,
        }
    }
}

impl FarmRules {
    pub fn overlay(self, lua: &str) -> Self {
        self.with_options(nec_game::population::sandbox_options(lua))
    }

    fn with_options<'a>(mut self, values: impl Iterator<Item = (&'a str, &'a str)>) -> Self {
        for (key, value) in values {
            match key {
                "PlantResilience" => {
                    self.resilience = value.parse().unwrap_or(self.resilience).clamp(1, 5)
                }
                "PlantGrowingSeasons" => self.growing_seasons = value == "true",
                "FarmingSpeedNew" => {
                    self.speed = value
                        .parse::<f64>()
                        .ok()
                        .filter(|v| v.is_finite())
                        .unwrap_or(self.speed)
                        .clamp(0.1, 100.0)
                }
                "KillInsideCrops" => self.kill_inside = value == "true",
                "PlaceDirtAboveground" => self.place_aboveground = value == "true",
                _ => {}
            }
        }
        self
    }
}

#[derive(Default)]
pub(super) struct Farming {
    plots: BTreeMap<At, Plot>,
    authored: HashMap<i32, authored::Template>,
    definitions: HashMap<String, Crop>,
    rules: FarmRules,
    hour: i32,
    tick: i64,
    water_elapsed: i32,
    weather_steps: Vec<MoistureStep>,
    // Only routine, in-place weather notifications may wait. No saved state,
    // recipient IDs or square indices are retained here.
    weather_notices: std::collections::BTreeSet<At>,
    water_sync: HashMap<i16, WaterSync>,
}

#[derive(Clone, Debug, PartialEq)]
struct OwnedItem(ContainerId, i32);

struct WaterSync {
    at: At,
    source: OwnedItem,
    fallback: Option<u64>,
    expires: u64,
}

#[derive(Clone, Debug, PartialEq)]
enum Action {
    Inspect,
    Plow(Option<OwnedItem>),
    Seed(String, OwnedItem),
    Water(OwnedItem, u8),
    Fertilize(OwnedItem),
    Cure(OwnedItem, u8, usize),
    Harvest(u32),
    TimedHarvest(u32),
    Destroy,
    Remove,
}

#[derive(Clone, Debug, PartialEq)]
pub(super) struct Job {
    at: At,
    expected_id: Option<i32>,
    action: Action,
    pub duration: i64,
}

impl Job {
    pub fn handles(kind: &str) -> bool {
        matches!(
            kind,
            "ISPlowAction"
                | "ISSeedActionNew"
                | "ISWaterPlantAction"
                | "ISFertilizeAction"
                | "ISCurePlantAction"
                | "ISHarvestPlantAction"
                | "ISShovelAction"
        )
    }
}

fn plot_key(at: At) -> Key {
    Key::Meta(format!("{PREFIX}{}:{}:{}", at.0, at.1, at.2))
}

fn record_key(key: &str) -> Option<At> {
    let mut values = key.strip_prefix(PREFIX)?.split(':');
    Some((
        values.next()?.parse().ok()?,
        values.next()?.parse().ok()?,
        values.next()?.parse().ok()?,
    ))
}

pub(super) fn argument_square(argument: &Argument) -> Option<At> {
    let coord = |table, key| {
        let number = Argument::named(table, key)?.number()?;
        (number.is_finite() && number.fract() == 0.0 && number.abs() < 100_000.0)
            .then_some(number as i32)
    };
    match argument {
        Argument::Square(x, y, z) => Some((*x, *y, i32::from(*z))),
        Argument::Object(object) => Some((object.x, object.y, i32::from(object.z))),
        Argument::Table(fields) => Some((
            coord(fields, "x")?,
            coord(fields, "y")?,
            coord(fields, "z")?,
        )),
        _ => None,
    }
}

pub(super) fn global_row(values: &Table, at: At) -> Value {
    let mut values = values.clone();
    values.extend([
        field("x", Value::Number(f64::from(at.0))),
        field("y", Value::Number(f64::from(at.1))),
        field("z", Value::Number(f64::from(at.2))),
    ]);
    Value::Table(values)
}

pub(super) fn object_body(name: &str, fields: &Table) -> Form {
    let mut body = vec![8];
    put_utf(&mut body, name);
    put_i16(&mut body, 4); // IsoObject secondary header, mod data.
    table::write_save(fields, &mut body);
    Form::Fixture {
        class: 0,
        special: false,
        header: 4 | 64,
        body,
    }
}

impl Game {
    fn farm_seed_slot(&self, plot: &Plot) -> Option<i16> {
        if let Some(slot) = plot.seed_slot {
            return Some(slot);
        }
        // Old saves only identify a planter by profile. Never infer a slot
        // from a recycled network ID or an unowned map crop.
        let profile = Key::Meta(plot.owner_profile.clone()?);
        self.slots.iter().find_map(|(&actor, &slot)| {
            (self.inventory.loaded_player_profile_key(actor).as_ref() == Some(&profile))
                .then_some(slot)
        })
    }

    fn farm_plot_state(&self, plot: &Plot) -> Table {
        let crop = plot
            .crop
            .as_ref()
            .and_then(|name| self.farming.definitions.get(name));
        let owner = if crop.is_none() {
            plot.owner
        } else {
            self.farm_seed_slot(plot).unwrap_or(-1)
        };
        plot.state(crop, owner)
    }

    pub(super) fn has_farm_plot(&self, at: At) -> bool {
        self.farming.plots.contains_key(&at)
    }

    pub(super) fn farming_level(&self, actor: i16) -> u8 {
        self.bodies
            .get(&actor)
            .map_or(0, |body| perk_level(body.condition.farming_xp, false))
    }

    pub(super) fn season_recipes(&self) -> impl Iterator<Item = &str> {
        self.farming.definitions.values().filter_map(|crop| crop.season_recipe.as_deref())
    }

    pub(super) fn replace_crop_definitions(&mut self, crops: std::collections::HashMap<String, Crop>) {
        self.farming.definitions = crops;
        self.index_map_crops();
    }

    pub(super) fn apply_farm_options(&mut self, options: &std::collections::BTreeMap<String, String>) {
        self.farming.rules = self.farming.rules.with_options(
            options.iter().map(|(key, value)| (key.as_str(), value.as_str())),
        );
    }

    pub fn load_farming(&mut self, media: Option<&Path>, rules: FarmRules) -> io::Result<()> {
        if let Some(media) = media {
            self.replace_crop_definitions(crops::load(media));
        }
        self.farming.rules = rules;
        self.farming.hour = self.world_age.floor() as i32;
        let current = moisture_tick(self.world_age);
        self.farming.tick = current.saturating_sub(1);
        self.farming.water_elapsed = 0;
        self.farming.weather_steps.clear();
        self.farming.weather_notices.clear();
        for (name, bytes) in self.inventory.store().meta_entries(PREFIX)? {
            let at = record_key(&name).ok_or_else(|| {
                io::Error::new(io::ErrorKind::InvalidData, "invalid farm location")
            })?;
            let mut plot: Plot = serde_json::from_slice(&bytes)?;
            if plot.moisture_tick.is_none() {
                plot.moisture_tick = Some(moisture_tick(plot.last_update).max(current));
            }
            self.farming.plots.insert(at, plot);
        }
        Ok(())
    }

    pub fn global_objects_initial(&self) -> Vec<u8> {
        let mut systems = Vec::new();
        if !self.farming.definitions.is_empty() {
            let rows: Table = self
                .farming
                .plots
                .iter()
                .enumerate()
                .map(|(index, (&at, plot))| {
                    (
                        Value::Number((index + 1) as f64),
                        if plot.owner == -1 {
                            global_row(&Vec::new(), at)
                        } else {
                            global_row(&self.farm_plot_state(plot), at)
                        },
                    )
                })
                .collect();
            systems.push((
                FARM,
                vec![
                    field("hoursElapsed", Value::Number(f64::from(self.farming.hour))),
                    field("_objects", Value::Table(rows)),
                ],
            ));
        }
        systems.push((super::fire::CAMP_SYSTEM, self.campfire_initial()));
        systems.push(("trap", self.land_traps_initial()));
        systems.push((
            super::animal_fixtures::TROUGH_SYSTEM,
            self.feeding_trough_initial(),
        ));
        let mut out = vec![systems.len() as u8];
        for (name, fields) in systems {
            put_utf(&mut out, name);
            out.push(u8::from(!fields.is_empty()));
            if !fields.is_empty() {
                table::write(&fields, &mut out);
            }
        }
        out
    }

    pub fn on_global_objects(&mut self, actor: i16, bytes: &[u8]) {
        let mut read = Reader::new(bytes);
        let (Ok(slot), Ok(2)) = (read.u8(), read.u8()) else {
            return;
        };
        let Ok(command) = Command::read_body(slot, &mut read) else {
            return;
        };
        if read.finish().is_err()
            || self.slots.get(&actor).copied() != Some(i16::from(slot))
            || self.dead.contains(&actor)
        {
            return;
        }
        if command.module == FARM {
            self.farm_command(actor, &command);
        } else if command.module == super::animal_fixtures::TROUGH_SYSTEM {
            self.on_trough_command(actor, &command);
        } else if command.module == super::fire::CAMP_SYSTEM && command.verb == "setFuel" {
            self.editor_fuel(actor, &command);
        }
    }

    fn farm_command(&mut self, actor: i16, command: &Command) {
        let (Some(x), Some(y), Some(z)) = (
            command.integer("x"),
            command.integer("y"),
            command.integer("z"),
        ) else {
            return;
        };
        let at = (x, y, z);
        if command.verb == "cheat" {
            self.edit_farm_plot(actor, at, command);
            return;
        }
        if command.verb == "water" {
            // The client reports its optimistic local dose after applying it.
            // The timed transaction owns both water and soil changes.
            let now = self.now_ms();
            if self
                .farming
                .water_sync
                .get(&actor)
                .is_some_and(|sync| sync.at == at && now < sync.expires)
            {
                let sync = self.farming.water_sync.remove(&actor).unwrap();
                self.send_farm_water(actor, &sync.source);
            }
            return;
        }
        let action = match command.verb.as_str() {
            "plow" => Action::Plow(None),
            "harvest" => Action::Harvest(
                self.farming
                    .plots
                    .get(&at)
                    .map_or(0, |plot| plot.harvest_cycle),
            ),
            "removePlant" => Action::Remove,
            "destroy" => Action::Destroy,
            "getPlantInfo" => Action::Inspect,
            // These verbs need a real inventory reference from the normal timed action.
            _ => return,
        };
        let expected_id = self.farming.plots.get(&at).map(|plot| plot.id);
        let _ = self.finish_farm_action(
            actor,
            Job {
                at,
                expected_id,
                action,
                duration: 0,
            },
        );
    }

    // ISFarmingMenu.onCheat emits a delta, including for Grow and Water
    // to Max. Limit mutations to the seven fields used by that submenu.
    fn edit_farm_plot(&mut self, actor: i16, at: At, command: &Command) {
        if !self.player_farming_cheat(actor)
            || !self.within_fixture_reach(actor, at, u32::from(self.player_relevant_range(actor)) * 8)
            || !self.house_interaction_allowed(actor, at.0, at.1)
        {
            return;
        }
        let (Some(name), Some(Value::Number(delta))) =
            (command.text("var"), Value::get(&command.args, "count"))
        else { return };
        if !delta.is_finite() { return; }
        let Some(mut plot) = self.farming.plots.get(&at).cloned() else { return };
        let adjust = |value: f64| (value + delta).clamp(0.0, 100.0);
        if name == "nextGrowing" && plot.crop.is_some() {
            // Growth is still evaluated by the regular simulation. Stock
            // applies the same cap here as for disease, water and health.
            plot.next_grow = adjust(plot.next_grow);
        } else {
            let value = match name {
                "mildewLvl" => &mut plot.pests[0],
                "aphidLvl" => &mut plot.pests[1],
                "fliesLvl" => &mut plot.pests[2],
                "slugsLvl" => &mut plot.pests[3],
                "waterLvl" => &mut plot.moisture,
                "health" => &mut plot.health,
                _ => return,
            };
            *value = adjust(f64::from(*value)) as f32;
        }
        // Publish only through the linked square and farming record commit.
        let _ = self.apply_plot(at, Some(plot), &[], Vec::new());
    }

    pub(super) fn prepare_farm_action(
        &mut self,
        actor: i16,
        request: &TimedRequest,
    ) -> Result<Job, &'static str> {
        let args =
            timed_action::arguments(&request.arguments).map_err(|_| "invalid farm arguments")?;
        let named = |name| Argument::named(&args, name);
        let at = ["gridSquare", "sq", "plant", "square", "object"]
            .into_iter()
            .filter_map(named)
            .find_map(argument_square)
            .ok_or("missing farm location")?;
        let item = |name| -> Option<OwnedItem> {
            let Argument::Item(container, id) = named(name)? else {
                return None;
            };
            let mut container = container.clone();
            self.resolve_container_player(actor, &mut container);
            Some(OwnedItem(container, *id))
        };
        let units = |fallback| {
            named("maxTimeInit")
                .and_then(Argument::number)
                .filter(|time| time.is_finite())
                .map_or(fallback, |time| (time as i64).clamp(1, 200))
        };
        let uses = named("uses")
            .and_then(Argument::number)
            .unwrap_or(1.0)
            .clamp(1.0, 20.0) as u8;
        let (action, time) = match request.kind.as_str() {
            "ISPlowAction" => {
                let item = item("item");
                let units = if item.is_some() { 110 } else { 220 };
                (Action::Plow(item), units)
            }
            "ISSeedActionNew" => {
                let Some(Argument::Text(kind)) = named("typeOfSeed") else {
                    return Err("unknown crop");
                };
                (
                    Action::Seed(kind.clone(), item("seed").ok_or("missing seed reference")?),
                    40,
                )
            }
            "ISWaterPlantAction" => (
                Action::Water(item("item").ok_or("missing water reference")?, uses),
                units(i64::from(uses) * 10),
            ),
            "ISFertilizeAction" => (
                Action::Fertilize(item("item").ok_or("missing fertilizer reference")?),
                units(25),
            ),
            "ISCurePlantAction" => {
                let Some(Argument::Text(cure)) = named("cure") else {
                    return Err("missing pesticide type");
                };
                let index = match cure.as_str() {
                    "Mildew" | "mildew" => 0,
                    "Aphids" | "aphids" => 1,
                    "Flies" | "flies" => 2,
                    "Slugs" | "slugs" => 3,
                    _ => return Err("unknown pesticide type"),
                };
                (
                    Action::Cure(
                        item("item").ok_or("missing pesticide reference")?,
                        uses,
                        index,
                    ),
                    units(35),
                )
            }
            "ISHarvestPlantAction" => (
                Action::TimedHarvest(
                    self.farming
                        .plots
                        .get(&at)
                        .map_or(0, |plot| plot.harvest_cycle),
                ),
                units(50),
            ),
            "ISShovelAction" => (Action::Remove, units(60)),
            _ => return Err("unknown farming action"),
        };
        let expected_id = self.farming.plots.get(&at).map(|plot| plot.id);
        let job = Job {
            at,
            expected_id,
            action,
            duration: time * 20,
        };
        self.check_farm(actor, &job)?;
        if let Action::Water(source, _) = &job.action {
            let (_, fluid) = self
                .farm_water_item(actor, source)
                .ok_or("watering item is no longer owned")?;
            if !fluid.water_source() || fluid.amount() + 0.0001 < WATER_LITRES_PER_USE {
                return Err("watering item lacks a usable dose");
            }
        }
        Ok(job)
    }

    fn check_farm(&self, actor: i16, job: &Job) -> Result<(), &'static str> {
        let at = job.at;
        let current = self.farming.plots.get(&at);
        // Existing plots use ISFarmingMenu.walkToPlant. New furrows use
        // farmingPlot → ISBuildingObject.tryBuild instead. Recheck both
        // permission and selection when the timed action finishes.
        let in_reach = self.near_site(actor, at, 2.75)
            || (job.duration > 0
                && match job.action {
                    Action::Plow(_) => self.player_build_cheat(actor),
                    Action::Destroy | Action::Inspect => false,
                    _ => self.player_farming_cheat(actor) || self.instant_actions_enabled(actor),
                }
                && self.within_fixture_reach(
                    actor, at, u32::from(self.player_relevant_range(actor)) * 8,
                ));
        if self.dead.contains(&actor)
            || !in_reach
            || !self.house_interaction_allowed(actor, at.0, at.1)
            || job.expected_id != current.map(|plot| plot.id)
        {
            return Err("farming location is no longer eligible");
        }
        let site = self.site(at).ok_or("farmland needs a map square")?;
        if matches!(job.action, Action::Plow(_)) {
            if current.is_some()
                || !self.plowable_ground(at, &site, self.farming.rules.place_aboveground)
            {
                return Err("square cannot be plowed");
            }
        } else {
            let plot = current.ok_or("plot is missing")?;
            if let Action::Harvest(cycle) | Action::TimedHarvest(cycle) = job.action {
                if plot.harvest_cycle != cycle
                    || !plot
                        .crop
                        .as_ref()
                        .and_then(|kind| self.farming.definitions.get(kind))
                        .is_some_and(|crop| plot.ready(crop))
                {
                    return Err("crop is not ready");
                }
            }
        }
        Ok(())
    }

    pub(super) fn finish_farm_action(&mut self, actor: i16, job: Job) -> Result<(), &'static str> {
        let at = job.at;
        let source = match &job.action {
            Action::Water(source, _) => Some(source.clone()),
            _ => None,
        };
        let result = self.commit_farm_action(actor, job);
        if let Some(source) = source {
            if result.is_err() {
                self.send_farm_water(actor, &source);
            }
            let now = self.now_ms();
            self.farming.water_sync.insert(
                actor,
                WaterSync {
                    at,
                    source,
                    fallback: Some(now + WATER_SYNC_DELAY_MS),
                    expires: now + WATER_SYNC_WINDOW_MS,
                },
            );
        }
        result
    }

    pub(super) fn cancel_farm_action(&mut self, actor: i16, job: &Job) {
        if let Action::Water(source, _) = &job.action {
            self.send_farm_water(actor, source);
        }
    }

    fn farm_water_item(
        &mut self,
        actor: i16,
        source: &OwnedItem,
    ) -> Option<(nec_proto::item::ItemRecord, FluidContainer)> {
        let record = self.own_inventory_item(actor, &source.0, source.1)?;
        let water = self.inventory_fluid(&record)?;
        Some((record, water))
    }

    fn send_farm_water(&mut self, actor: i16, source: &OwnedItem) {
        if let Some((record, fluid)) = self.farm_water_item(actor, source) {
            let Some(info) = self.inventory.catalog().info(record.registry_id()) else {
                return;
            };
            let (kind, body) = fluid_item_update(actor, &source.0, &record, &info.script, &fluid);
            self.push(Target::Player(actor), kind, body);
        }
    }

    pub(super) fn leave_farming(&mut self, actor: i16) {
        self.farming.water_sync.remove(&actor);
    }

    pub(super) fn tick_water_sync(&mut self, now: u64) {
        let mut due = Vec::new();
        self.farming.water_sync.retain(|&actor, sync| {
            if now >= sync.expires {
                return false;
            }
            if sync.fallback.is_some_and(|deadline| now >= deadline) {
                due.push((actor, sync.source.clone()));
                sync.fallback = None;
            }
            true
        });
        for (actor, source) in due {
            self.send_farm_water(actor, &source);
        }
    }

    fn commit_farm_action(&mut self, actor: i16, job: Job) -> Result<(), &'static str> {
        self.check_farm(actor, &job)?;
        self.apply_farm_action(actor, job.at, job.action, Vec::new(), Vec::new())
    }

    // ISScything also affects crops on squares without grass. The caller has
    // checked the held tool and the whole cursor area. Derive the outcome here
    // from the live plant, never from a client-supplied harvest instruction.
    pub(super) fn commit_mown_square(
        &mut self,
        actor: i16,
        at: At,
        edits: Vec<ItemEdit>,
        records: Vec<StoreWrite>,
    ) -> Result<(), &'static str> {
        let plant = self.farming.plots.get(&at)
            .filter(|p| !p.harvested && !p.destroyed && p.crop.is_some());
        let Some(plot) = plant else {
            if !edits.is_empty() || !records.is_empty() {
                self.inventory.apply_item_edits(&edits, records)
                    .map_err(|_| "could not commit cut grass")?;
            }
            return Ok(());
        };
        let def = self.farming.definitions.get(plot.crop.as_ref().unwrap())
            .ok_or("missing crop definition")?;
        let action = if def.scythe_harvest && plot.ready(def) {
            Action::Harvest(plot.harvest_cycle)
        } else {
            Action::Destroy
        };
        self.apply_farm_action(actor, at, action, edits, records)
    }

    fn apply_farm_action(
        &mut self,
        actor: i16,
        at: At,
        action: Action,
        mut edits: Vec<ItemEdit>,
        mut records: Vec<StoreWrite>,
    ) -> Result<(), &'static str> {
        let sync_water = matches!(action, Action::Water(..));
        let previous = self.farming.plots.get(&at).cloned();
        let (exterior, weeds) = self.farm_square_conditions(at).unwrap_or((true, false));
        let make_plot = || -> Result<Plot, &'static str> {
            Ok(Plot {
                id: self.next_object_id().ok_or("plot identity exhausted")?,
                crop: None,
                stage: -1,
                moisture: 0.0,
                health: (47 + Rng::new(self.zombie_seed ^ self.world_age.to_bits()).below(7))
                    as f32,
                fertilizer: 0,
                compost: false,
                cursed: false,
                bonus_yield: false,
                pests: [0.0; 4],
                last_water: 0.0,
                next_grow: 0.0,
                last_update: self.world_age,
                moisture_tick: Some(moisture_tick(self.world_age)),
                exterior,
                weeds,
                owner: actor,
                owner_profile: None,
                seed_slot: None,
                harvest_cycle: 0,
                harvested: false,
                destroyed: false,
                bad_care: false,
                sprite: FURROW.to_owned(),
                name: "Plowed Land".to_owned(),
            })
        };
        let mut plot = match &previous {
            Some(plot) => plot.clone(),
            None => make_plot()?,
        };
        // The scythe publishes its own grouped tuft and floor packets.
        let prior_edits = edits.len();
        let mut harvest_body = None;
        let mut plow_health = None;
        let mut removed = false;
        match action {
            Action::Inspect => {
                self.push(
                    Target::Player(actor),
                    PacketType::GlobalObjects,
                    table::object_message(5, FARM, at, &self.farm_plot_state(&plot)),
                );
                return Ok(());
            }
            Action::Plow(tool) => {
                let implement = if let Some(tool) = tool {
                    let item = self
                        .own_inventory_item(actor, &tool.0, tool.1)
                        .ok_or("plow tool is no longer owned")?;
                    let info = self
                        .inventory
                        .catalog()
                        .info(item.registry_id())
                        .ok_or("unrecognized plow tool")?;
                    if !info.script.tags.iter().any(|tag| tag == "base:digplow")
                        || item.condition() == Some(0)
                    {
                        return Err("item cannot plow soil");
                    }
                    if info.script.dig_type.as_deref() == Some("Trowel") {
                        DigMethod::Trowel
                    } else {
                        DigMethod::LongTool
                    }
                } else {
                    DigMethod::Hands
                };
                let gloves = self.worn_garments.get(&actor).is_some_and(|items| {
                    items.iter().any(|item| {
                        item.location
                            .rsplit(':')
                            .next()
                            .is_some_and(|slot| slot.eq_ignore_ascii_case("hands"))
                    })
                });
                let mut body = self.bodies.get(&actor).cloned().ok_or("missing farmer")?;
                let mut rng = self.bite_rng.clone();
                plow_effects(
                    &mut body,
                    implement,
                    gloves,
                    self.farming_level(actor),
                    self.sandbox.muscle_strain_factor,
                    self.sandbox.injury_severity,
                    &mut rng,
                );
                records.push(
                    self.profile_write(actor, &body)
                        .ok_or("missing farmer profile")?,
                );
                plow_health = Some((body, rng));
            }
            Action::Seed(kind, seed) => {
                if plot.crop.is_some() {
                    return Err("plot already seeded");
                }
                let item = self
                    .own_inventory_item(actor, &seed.0, seed.1)
                    .ok_or("seed is no longer owned")?;
                let def = self
                    .farming
                    .definitions
                    .get(&kind)
                    .ok_or("unknown stock crop")?;
                if !def
                    .seed_items
                    .iter()
                    .any(|name| self.inventory.catalog().lookup(name) == Some(item.registry_id()))
                {
                    return Err("seed does not match crop");
                }
                plot.crop = Some(kind.clone());
                plot.stage = 0;
                plot.owner = actor;
                plot.seed_slot = self.slots.get(&actor).copied();
                plot.owner_profile = match self.inventory.loaded_player_profile_key(actor) {
                    Some(Key::Meta(profile)) => Some(profile),
                    _ => None,
                };
                let skill = self.farming_level(actor);
                let mut rng =
                    Rng::new(self.zombie_seed ^ (plot.id as u64).rotate_left(32) ^ seed.1 as u64);
                let month = self.clock().month + 1;
                let seasons = self.farming.rules.growing_seasons;
                let best = seasons && def.best_months.contains(&month);
                plot.cursed = seasons
                    && (!def.growing_months.contains(&month)
                        || def.risk_months.contains(&month)
                            && rng.below(20) < 11 - u32::from(skill));
                plot.bonus_yield = best && !plot.cursed && rng.below(20) < 9 + u32::from(skill);
                let base = if best {
                    57
                } else if plot.cursed {
                    37
                } else {
                    47
                };
                plot.health = (base + rng.below(7) + u32::from(skill)) as f32;
                plot.last_water = self.world_age.floor();
                plot.refresh_sprite(def);
                plot.name = kind;
                plot.next_grow = self.world_age.floor()
                    + growth_delay(growth_interval(def, self.farming.rules), rng.below(25));
                plot.last_update = self.world_age;
                plot.moisture_tick = Some(moisture_tick(self.world_age));
                edits.push(ItemEdit {
                    container: seed.0,
                    remove: Some(seed.1),
                    insert: None,
                });
            }
            Action::Water(source, requested) => {
                let (item, mut water) = self
                    .farm_water_item(actor, &source)
                    .ok_or("watering item is no longer owned")?;
                if !water.water_source() {
                    return Err("item does not contain water");
                }
                let available = (water.amount() / WATER_LITRES_PER_USE + 0.0001).floor() as u8;
                let useful = ((100.0 - plot.moisture) / MOISTURE_PER_WATER_USE).ceil() as u8;
                let uses = requested.min(available).min(useful);
                if uses == 0 || plot.health <= 0.0 {
                    return Err("plot has no water demand");
                }
                water
                    .consume((f32::from(uses) * WATER_LITRES_PER_USE).min(water.amount()))
                    .ok_or("insufficient water")?;
                let item = water.write_item(&item).ok_or("cannot save watering item")?;
                plot.moisture =
                    (plot.moisture + f32::from(uses) * MOISTURE_PER_WATER_USE).min(100.0);
                plot.last_water = self.world_age.floor();
                edits.push(ItemEdit {
                    container: source.0,
                    remove: Some(source.1),
                    insert: Some(item),
                });
            }
            Action::Fertilize(source) => {
                let item = self
                    .own_inventory_item(actor, &source.0, source.1)
                    .ok_or("fertilizer is no longer owned")?;
                let info = self
                    .inventory
                    .catalog()
                    .info(item.registry_id())
                    .ok_or("unrecognized fertilizer")?;
                if !matches!(
                    info.full_type.as_str(),
                    "Base.Fertilizer" | "Base.CompostBag"
                ) || plot.crop.is_none()
                    || plot.health <= 0.0
                {
                    return Err("fertilizer cannot be applied");
                }
                let compost = info.full_type == "Base.CompostBag";
                let uses = item.base_fields().and_then(|base| base.uses).unwrap_or(1);
                let insert = if uses > 1 {
                    Some(
                        self.inventory
                            .catalog()
                            .with_item_uses(&item, uses - 1)
                            .ok_or("invalid fertilizer uses")?,
                    )
                } else if uses < 1 {
                    return Err("fertilizer is empty");
                } else if compost {
                    let registry = self
                        .inventory
                        .catalog()
                        .lookup("Base.EmptySandbag")
                        .ok_or("missing empty sandbag")?;
                    let id = self.inventory.allocate_container_id();
                    Some(
                        self.inventory
                            .build_item(registry, id)
                            .ok_or("missing compost replacement")?,
                    )
                } else {
                    None
                };
                let def = self
                    .farming
                    .definitions
                    .get(plot.crop.as_ref().ok_or("plot has no crop")?)
                    .ok_or("missing crop definition")?;
                let winter = self.farming.rules.growing_seasons && self.plant_season() == 5;
                let mut rng = Rng::new(
                    self.zombie_seed
                        ^ plot.id as u64
                        ^ source.1 as u64
                        ^ (uses as u64).rotate_left(32),
                );
                plot.fertilize(def, compost, winter, self.farming_level(actor), &mut rng);
                edits.push(ItemEdit {
                    container: source.0,
                    remove: Some(source.1),
                    insert,
                });
            }
            Action::Cure(source, requested, pest) => {
                let item = self
                    .own_inventory_item(actor, &source.0, source.1)
                    .ok_or("pesticide is no longer owned")?;
                let info = self
                    .inventory
                    .catalog()
                    .info(item.registry_id())
                    .ok_or("unrecognized pesticide")?;
                let expected = [
                    "Base.GardeningSprayMilk",
                    "Base.GardeningSprayAphids",
                    "Base.GardeningSprayCigarettes",
                    "Base.SlugRepellent",
                ][pest];
                if info.full_type != expected || plot.pests[pest] <= 0.0 {
                    return Err("treatment does not match the crop disease");
                }
                let remaining = item.base_fields().and_then(|base| base.uses).unwrap_or(1);
                let uses = i32::from(requested).min(remaining);
                if uses <= 0 {
                    return Err("no applicable treatment");
                }
                plot.pests[pest] = (plot.pests[pest]
                    - (10.0 + f32::from(self.farming_level(actor))) * uses as f32)
                    .max(0.0);
                let insert = if remaining > uses {
                    Some(
                        self.inventory
                            .catalog()
                            .with_item_uses(&item, remaining - uses)
                            .ok_or("invalid spray uses")?,
                    )
                } else if expected.starts_with("Base.GardeningSpray") {
                    let registry = self
                        .inventory
                        .catalog()
                        .lookup("Base.GardeningSprayEmpty")
                        .ok_or("missing empty garden spray")?;
                    let id = self.inventory.allocate_container_id();
                    Some(
                        self.inventory
                            .build_item(registry, id)
                            .ok_or("could not replace depleted spray")?,
                    )
                } else {
                    None
                };
                edits.push(ItemEdit {
                    container: source.0,
                    remove: Some(source.1),
                    insert,
                });
            }
            Action::Harvest(_) | Action::TimedHarvest(_) => {
                let seed = plot.crop.as_ref().ok_or("plot has no crop")?;
                let def = self
                    .farming
                    .definitions
                    .get(seed)
                    .cloned()
                    .ok_or("crop definition missing")?;
                let skill = self.farming_level(actor);
                let count = harvest_count(&plot, &def, skill);
                let mut items = vec![(def.produce.as_str(), count)];
                if let Some(extra) = &def.extra_produce {
                    items.push((extra, count));
                }
                if plot.stage >= def.full_grown {
                    let seeds = (count as f32 * def.seed_ratio).floor().max(1.0) as u32;
                    items.push((&def.seed_yield, seeds));
                }
                for (name, quantity) in items {
                    let registry = self
                        .inventory
                        .catalog()
                        .lookup(name)
                        .ok_or("crop item registry missing")?;
                    for _ in 0..quantity {
                        let id = self.inventory.allocate_container_id();
                        let item = self
                            .inventory
                            .build_item(registry, id)
                            .ok_or("cannot make crop item")?;
                        edits.push(ItemEdit {
                            container: ContainerId::PlayerInventory { player: actor },
                            remove: None,
                            insert: Some(item),
                        });
                    }
                }
                // Only ISHarvestPlantAction calls gainXp. Two separate
                // connections can have the same local player number.
                let timed = matches!(action, Action::TimedHarvest(_));
                let award = timed && self.farm_seed_slot(&plot)
                    .is_some_and(|slot| self.slots.get(&actor) == Some(&slot));
                let strain = timed && def.low_harvest && self.sandbox.muscle_strain_factor > 0.0;
                if award || def.flower || strain {
                    let mut body = self.bodies.get(&actor).ok_or("missing harvester")?.clone();
                    if award {
                        let modifier = if plot.bad_care { -15.0 } else { 25.0 };
                        let gain = (plot.health / 2.0 + modifier).clamp(1.0, 100.0);
                        self.award_xp(actor, &mut body.condition, "Farming", gain);
                    }
                    if def.flower {
                        use nec_proto::health::{BOREDOM, STRESS, UNHAPPINESS};
                        for stat in [BOREDOM, STRESS, UNHAPPINESS] {
                            let value = &mut body.condition.stats[stat];
                            *value = (*value - count as f32 / 2.0).max(0.0);
                        }
                    }
                    if strain {
                        let factor = (1.0 - f64::from(skill) * 0.05) as f32;
                        let amount = (f64::from(factor * 2.5) * self.sandbox.muscle_strain_factor) as f32;
                        for location in [Part::TorsoUpper, Part::TorsoLower] {
                            let part = body.part_mut(location);
                            part.stiffness = (part.stiffness + amount).min(100.0);
                        }
                    }
                    records.push(self.profile_write(actor, &body).ok_or("missing harvester profile")?);
                    harvest_body = Some(body);
                }
                plot.harvest_cycle = plot
                    .harvest_cycle
                    .checked_add(1)
                    .ok_or("harvest counter exhausted")?;
                if let Some(stage) = def.grow_back {
                    let seed = self.zombie_seed ^ (plot.id as u64)
                        ^ u64::from(plot.harvest_cycle).rotate_left(32);
                    GrowthStep {
                        neighbors: self.farming.neighbors(at),
                        age: self.world_age,
                        rules: self.farming.rules,
                        temperature: self.air_temperature(),
                        winter: self.plant_season() == 5 && plot.exterior,
                        seed,
                    }.regrow(&mut plot, &def, stage);
                } else {
                    let index =
                        (plot.stage as usize).min(def.trampled_sprites.len().saturating_sub(1));
                    if let Some(sprite) = def.trampled_sprites.get(index) {
                        plot.sprite = sprite.clone();
                    }
                    plot.harvested = true;
                    plot.health = 0.0;
                    plot.moisture = 0.0;
                    plot.pests = [0.0; 4];
                    plot.next_grow = 0.0;
                    plot.fertilizer = 0;
                    plot.compost = false;
                    plot.bonus_yield = false;
                    plot.cursed = false;
                }
            }
            Action::Destroy => {
                if plot.destroyed {
                    return Ok(());
                }
                if let Some(kind) = &plot.crop {
                    let crop = self
                        .farming
                        .definitions
                        .get(kind)
                        .ok_or("missing crop definition")?;
                    let sprite = crop
                        .trampled_sprites
                        .get(plot.stage as usize)
                        .ok_or("missing trampled sprite")?;
                    plot.die(crop);
                    plot.destroyed = true;
                    plot.harvested = false;
                    plot.sprite.clone_from(sprite);
                } else {
                    removed = true;
                }
            }
            Action::Remove => removed = true,
        }
        self.apply_plot(at, if removed { None } else { Some(plot) }, &edits, records)?;
        if let Some((body, rng)) = plow_health {
            self.bodies.insert(actor, body);
            self.bite_rng = rng;
            self.sync_injury(actor);
        }
        if !sync_water {
            self.publish_consumed_items(actor, edits.into_iter().skip(prior_edits));
        }
        if let Some(body) = harvest_body {
            self.bodies.insert(actor, body);
            self.sync_injury(actor);
            self.send_condition(actor);
        }
        Ok(())
    }

    fn apply_plot(
        &mut self,
        at: At,
        next: Option<Plot>,
        edits: &[ItemEdit],
        mut records: Vec<StoreWrite>,
    ) -> Result<(), &'static str> {
        let base = self.site(at).map(|site| site.sprites.len());
        let (rows, update) = self.stage_plot(at, base, next, &mut records)?;
        self.commit_topology(at, rows, edits, records)?;
        self.publish_plot(update);
        Ok(())
    }

    fn stage_plot(
        &self,
        at: At,
        base: Option<usize>,
        next: Option<Plot>,
        records: &mut Vec<StoreWrite>,
    ) -> Result<(Vec<Object>, PlotUpdate), &'static str> {
        let previous = self.farming.plots.get(&at);
        let mut rows = self.objects_on_site(at);
        let base = base.ok_or("plot square no longer exists")?;
        let list_index = previous
            .as_ref()
            .and_then(|plot| rows.iter().position(|row| row.id == plot.id))
            .unwrap_or(rows.len());
        let replacement = if let Some(plot) = next {
            let state = self.farm_plot_state(&plot);
            let sprite = self
                .map
                .as_ref()
                .and_then(|map| map.tiles().sprite_id(&plot.sprite))
                .ok_or("unknown crop sprite")?;
            let row = Object {
                id: plot.id,
                name: plot.name.clone(),
                sprite,
                health: 1,
                max_health: 1,
                form: object_body(&plot.name, &state),
            };
            if list_index == rows.len() {
                rows.push(row.clone());
            } else {
                rows[list_index] = row.clone();
            }
            let bytes = serde_json::to_vec(&plot).map_err(|_| "invalid farm record")?;
            records.push(StoreWrite::put(plot_key(at), bytes));
            Some((plot, row, state))
        } else {
            if list_index == rows.len() {
                return Err("plot object missing");
            }
            rows.remove(list_index);
            records.push(StoreWrite::delete(plot_key(at)));
            None
        };
        Ok((rows, PlotUpdate { at, index: base + list_index, replacement }))
    }

    fn publish_plot(&mut self, PlotUpdate { at, index, replacement }: PlotUpdate) {
        self.farming.weather_notices.remove(&at);
        match replacement {
            Some((plot, row, state)) => {
                let previous = self.farming.plots.get(&at);
                let new = previous.is_none();
                if new
                    || previous
                        .as_ref()
                        .is_some_and(|previous| previous.sprite != plot.sprite)
                {
                    if !new {
                        self.tell_topology_removed(at, index);
                    }
                    self.tell_topology_added(at, index, &row);
                } else {
                    self.send_plot_state(at, index, &state);
                    self.farming.plots.insert(at, plot);
                    return;
                }
                self.farming.plots.insert(at, plot);
                self.announce_m8_square(
                    at,
                    PacketType::GlobalObjects,
                    table::object_message(if new { 3 } else { 5 }, FARM, at, &state),
                );
            }
            None => {
                self.farming.plots.remove(&at);
                self.tell_topology_removed(at, index);
                self.announce_m8_square(
                    at,
                    PacketType::GlobalObjects,
                    table::object_message(4, FARM, at, &Vec::new()),
                );
            }
        }
    }

    fn send_plot_state(&mut self, at: At, index: usize, state: &Table) -> usize {
        let recipients = self.m8_recipients(at, 88.0);
        if recipients.is_empty() {
            return 0;
        }
        let mut mod_data = vec![1];
        put_i16(&mut mod_data, index as i16);
        put_i32(&mut mod_data, at.0);
        put_i32(&mut mod_data, at.1);
        mod_data.extend_from_slice(&[at.2 as i8 as u8, 1]);
        table::write_save(state, &mut mod_data);
        let global = table::object_message(5, FARM, at, state);
        for &actor in &recipients {
            self.push(Target::Player(actor), PacketType::ObjectModData, mod_data.clone());
            self.push(Target::Player(actor), PacketType::GlobalObjects, global.clone());
        }
        recipients.len()
    }

    fn drain_weather_notices(&mut self) {
        // Bound both terrain reads and reliable fan-out, finishing a whole
        // square even in a crowd. Re-resolve the index after intervening edits.
        let mut deliveries = 0;
        for _ in 0..16 {
            let Some(at) = self.farming.weather_notices.pop_first() else { break };
            let Some(plot) = self.farming.plots.get(&at) else { continue };
            let Some(slot) = self.object_rows(at).iter().position(|row| row.id == plot.id) else { continue };
            let Some(site) = self.site(at) else { continue };
            let state = self.farm_plot_state(plot);
            deliveries += self.send_plot_state(at, site.sprites.len() + slot, &state);
            if deliveries >= 100 {
                break;
            }
        }
    }

    pub(super) fn tick_farming(&mut self, now: u64) {
        if self.farming.definitions.is_empty() {
            return;
        }
        let age = self.world_age;
        let tick = moisture_tick(age);
        let hour = age.floor() as i32;
        if tick > self.farming.tick {
            self.farming.tick = tick;
            self.remember_moisture_boundary(tick, hour);
        } else if self.farming.weather_steps.is_empty() {
            self.drain_weather_notices();
            return;
        }
        if hour != self.farming.hour {
            self.farming.hour = hour;
            let mut message = vec![1];
            message.extend(
                Command {
                    slot: 0,
                    module: FARM.to_owned(),
                    verb: "hoursElapsed".to_owned(),
                    args: vec![field("hoursElapsed", Value::Number(f64::from(hour)))],
                }
                .encode_server(),
            );
            self.push(Target::Near, PacketType::GlobalObjects, message);
        }
        let temperature = self.air_temperature();
        let winter_season = self.plant_season() == 5;
        let month = self.clock().month + 1;
        let sunny = self.farm_weather().1;
        let rules = self.farming.rules;
        // One terrain snapshot per occupied farm chunk for this boundary.
        // Ground, roof, weeds and the topology index use the same snapshot.
        let mut chunks = HashMap::new();
        let mut bases = HashMap::new();
        let affected: Vec<_> = self
            .farming
            .plots
            .iter()
            .filter_map(|(&at, plot)| {
                let mut next = plot.clone();
                let crop = plot
                    .crop
                    .as_ref()
                    .and_then(|kind| self.farming.definitions.get(kind))
                    .filter(|_| plot.health > 0.0 && !plot.harvested);
                let key = (at.0.div_euclid(8), at.1.div_euclid(8));
                let chunk = chunks.entry(key).or_insert_with(|| self.map.as_ref()?.chunk(key.0, key.1));
                let site = chunk.as_ref().and_then(|chunk| self.conditions_in_chunk(at, chunk));
                if let Some((_, base, _)) = site {
                    bases.insert(at, base);
                }
                let weather_changed = self.advance_farm_moisture(
                    site.map(|(conditions, _, _)| conditions), &mut next, crop,
                );
                let Some(crop) = crop else {
                    return weather_changed.then_some((at, next));
                };
                if !weather_changed {
                    return None;
                }
                let winter = winter_season && next.exterior;
                let (water, excess) = growth_water(plot, crop);
                if (age / 2.0).floor() > (plot.last_update / 2.0).floor() {
                    let greenhouse = site.is_some_and(|(_, _, greenhouse)| greenhouse);
                    HealthStep { month, winter, sunny, greenhouse, temperature }.apply(
                        &mut next, crop, rules, water, excess,
                    );
                }
                // SFarmingSystem checks growth against the previous water level,
                // before applying this ten-minute interval's rain.
                if age.floor() >= next.next_grow && next.health > 0.0 {
                    let seed = self.zombie_seed ^ (plot.id as u64) ^ (tick as u64).rotate_left(32);
                    GrowthStep {
                        age, rules, temperature, winter, seed,
                        neighbors: self.farming.neighbors(at),
                    }.apply(
                        &mut next, crop, water, excess, plot.pests[0],
                    );
                }
                if next.health <= 0.0 || (next.stage > 0 && next.moisture <= 0.0) {
                    next.die(crop);
                } else {
                    next.refresh_sprite(crop);
                }
                next.last_update = age;
                Some((at, next))
            })
            .collect();
        drop(chunks);
        // A weather boundary updates many distinct squares. Use one durable
        // transaction instead of one disk flush per plant. Invalid squares
        // keep their old cursor and can retry without replaying good ones.
        let mut squares = Vec::with_capacity(affected.len());
        let mut records = Vec::with_capacity(affected.len());
        let mut updates = Vec::with_capacity(affected.len());
        let mut retry = false;
        for (at, plot) in affected {
            match self.stage_plot(at, bases.get(&at).copied(), Some(plot), &mut records) {
                Ok((rows, update)) => {
                    squares.push((at, rows));
                    updates.push(update);
                }
                Err(_) => retry = true,
            }
        }
        if !squares.is_empty() {
            match self.begin_plot_refresh(squares, records) {
                Ok(Some((result, staged))) => {
                    self.after_commit(result, move |game, saved| {
                        if let Err(error) = saved {
                            eprintln!("plot refresh failed: {error}");
                        } else {
                            game.publish_topology(staged);
                            game.finish_plot_refresh(updates, retry);
                        }
                        game.finish_after_farming(now);
                    });
                    return;
                }
                Ok(None) => {}
                Err(_) => return,
            }
        }
        self.finish_plot_refresh(updates, retry);
    }

    fn finish_plot_refresh(&mut self, updates: Vec<PlotUpdate>, retry: bool) {
        for update in updates {
            let at = update.at;
            if let Some((plot, _, _)) = &update.replacement {
                if self.farming.plots.get(&at).is_some_and(|old| old.id == plot.id && old.sprite == plot.sprite) {
                    self.farming.plots.insert(at, update.replacement.unwrap().0);
                    self.farming.weather_notices.insert(at);
                    continue;
                }
            }
            self.publish_plot(update);
        }
        self.drain_weather_notices();
        if !retry {
            self.farming.weather_steps.clear();
        }
    }
}

#[derive(Clone, Copy, PartialEq)]
enum DigMethod {
    Hands,
    Trowel,
    LongTool,
}

// ISPlowAction.complete applies these once, even though its Lua update
// does not run on the dedicated server.
fn plow_effects(
    body: &mut BodyHealth,
    method: DigMethod,
    gloves: bool,
    skill: u8,
    strain_factor: f64,
    severity: u8,
    rng: &mut Rng,
) {
    use super::medical::{expose_wound, generated_bleeding_time, remove_stitch};
    use nec_game::condition::{has_trait, random_unit};

    if method == DigMethod::Hands && !gloves && rng.below(10) == 0 {
        let hand = if rng.below(2) == 0 {
            Part::HandL
        } else {
            Part::HandR
        };
        let wound = body.part_mut(hand);
        if wound.stitched {
            remove_stitch(wound, rng);
        }
        expose_wound(wound);
        let mut time = 5.0 + 5.0 * random_unit(rng);
        if has_trait(&body.condition, "fasthealer") {
            time = 1.0 + 4.0 * random_unit(rng);
        } else if has_trait(&body.condition, "slowhealer") {
            time = 10.0 + 10.0 * random_unit(rng);
        }
        let scale = match severity {
            1 => 0.5,
            3 => 1.5,
            _ => 1.0,
        };
        let wound = body.part_mut(hand);
        wound.scratched = true;
        wound.scratch_time = time * scale;
        wound.bleeding_time = generated_bleeding_time(wound, hand, scale, rng);
        wound.bleeding = wound.bleeding_time > 0.0;
    }
    if strain_factor <= 0.0 {
        return;
    }
    let modifier = match method {
        DigMethod::Hands => 1.0,
        DigMethod::Trowel => 0.7,
        DigMethod::LongTool => 0.5,
    };
    let strain = ((1.0 - f64::from(skill) * 0.05) * modifier) as f32;
    let amount = (f64::from(strain * 2.5) * strain_factor) as f32;
    let arm = [Part::HandR, Part::ForeArmR, Part::UpperArmR];
    let back = [Part::TorsoUpper, Part::TorsoLower];
    for location in arm
        .into_iter()
        .chain(back.into_iter().filter(|_| method != DigMethod::LongTool))
    {
        let part = body.part_mut(location);
        part.stiffness = (part.stiffness + amount).min(100.0);
    }
}

fn harvest_count(plot: &Plot, def: &Crop, skill: u8) -> u32 {
    let mut rng = Rng::new((plot.id as u64) ^ u64::from(plot.harvest_cycle).rotate_left(32));
    let health = ((plot.health - 50.0) / 10.0).floor() as i32;
    let bonus = i32::from(plot.bonus_yield && !plot.cursed);
    let [min_limit, max_limit] = def.yield_limit.map(i32::from);
    let lower = (i32::from(def.min_yield) + health).min(min_limit + bonus);
    let upper = (i32::from(def.max_yield) + health)
        .min(max_limit + bonus)
        .max(lower);
    let mut roll = || lower + rng.below((upper - lower + 1) as u32) as i32;
    let mut produce = roll();
    if bonus > 0 {
        produce = produce.max(roll());
    }
    let pests = (plot.pests[1] / 10.0).floor() + (plot.pests[3] / 10.0).floor();
    produce -= pests as i32;
    if rng.below(10) < u32::from(skill) {
        produce += i32::from(skill);
    }
    // 42.23 farming_vegetableconf writes the scaled value to numberOfVeg
    // but returns the original nbOfVegetable after enforcing a minimum.
    produce.max(1) as u32
}

/// SFarmingSystem.changeHealth uses the current month, room and weed state
/// before applying the same boundary's light, water and temperature changes.
struct HealthStep {
    month: i32,
    winter: bool,
    sunny: bool,
    greenhouse: bool,
    temperature: f32,
}

impl HealthStep {
    fn apply(&self, plant: &mut Plot, crop: &Crop, rules: FarmRules, water: f32, excess: f32) {
        let bad_month = rules.growing_seasons && crop.bad_months.contains(&self.month);
        let vulnerable = plant.exterior && bad_month
            && crop.bad_month_hardy_level.is_none_or(|level| plant.stage + 1 < level);
        let winter = rules.growing_seasons && plant.exterior && self.winter;
        plant.cursed |= vulnerable || (winter && !crop.cold_hardy);
        let bad = plant.stress_multiplier();
        let hostile_inside = rules.kill_inside && !crop.houseplant && !self.greenhouse;
        if self.sunny {
            if plant.exterior && !bad_month {
                plant.health += 1.0 / bad;
            } else if !plant.exterior && !hostile_inside {
                plant.health += 0.25 / bad;
            }
        }
        if self.temperature <= 10.0 && !crop.cold_hardy {
            plant.health -= 0.5 * bad;
        }
        if water >= 0.0 && excess >= 0.0 {
            plant.health += 0.4 / bad;
        } else if water < 0.0 || plant.health > 20.0 {
            let penalty = if water < 0.0 { water } else { excess };
            plant.health -= if penalty == -1.0 { 0.2 } else { 0.5 } * bad;
        }
        if !plant.exterior && hostile_inside {
            plant.health -= bad;
        }
        if winter && crop.houseplant {
            plant.health -= 1.5 * bad;
        }
        if vulnerable {
            plant.health -= 3.0 * bad;
        }
        plant.health = plant.health.clamp(0.0, 100.0);
    }
}

// GlobalObjectLookup visits the same-level 3x3 in row-major order.
// Keep the pre-tick neighborhood stable across a transaction and its retries.
#[derive(Clone, Copy, Default)]
struct Neighbors {
    protection: [bool; 4],
    sources: [([bool; 4], bool); 9],
}

impl Farming {
    fn neighbors(&self, (x, y, z): At) -> Neighbors {
        let mut result = Neighbors::default();
        for (i, source) in result.sources.iter_mut().enumerate() {
            let at = (x + (i % 3) as i32 - 1, y + (i / 3) as i32 - 1, z);
            let Some(plot) = self.plots.get(&at) else { continue };
            *source = (plot.pests.map(|level| level > 0.0), plot.weeds);
            // Stock nbOfGrow is one-based. Proof protects only this crop.
            if plot.stage >= 2 {
                if let Some(def) = plot.crop.as_ref().and_then(|name| self.definitions.get(name)) {
                    for (flag, bane) in result.protection.iter_mut().zip(def.companion) {
                        *flag |= bane;
                    }
                }
            }
        }
        result
    }
}

fn infest(
    plot: &mut Plot,
    crop: &Crop,
    rules: FarmRules,
    temperature: f32,
    winter: bool,
    rng: &mut Rng,
    neighbors: Neighbors,
) {
    let offset = [-8.0, -4.0, 0.0, 4.0, 8.0][usize::from(rules.resilience - 1)];
    let chance = ((plot.water_needed(crop) as f32 - plot.moisture).max(0.0) + offset).max(0.0);
    let mut limit = if plot.bonus_yield { 400 } else { 200 };
    if plot.weeds { limit /= 2; }
    if plot.cursed { limit /= 2; }
    let protected: [bool; 4] = std::array::from_fn(|i| crop.immune[i] || neighbors.protection[i]);
    let mut attempt = |pest: usize, level: &mut f32| {
        if rng.below(limit) as f32 <= chance && (pest == 0 || (temperature > 10.0 && !winter)) {
            *level = 1.0;
        }
    };
    for (pest, level) in plot.pests.iter_mut().enumerate() {
        if *level == 0.0 && !protected[pest] {
            attempt(pest, level);
        }
    }
    // diseaseClosePlant tries aphids before mildew. Its early exit checks
    // the source, not the recipient. Weeds give a second exposure roll.
    for (infected, weeds) in neighbors.sources {
        for pest in [1, 0, 2, 3] {
            if infected[pest] && plot.pests[pest] == 0.0 && !protected[pest] {
                attempt(pest, &mut plot.pests[pest]);
                if weeds {
                    attempt(pest, &mut plot.pests[pest]);
                }
            }
        }
        if (0..4).all(|i| infected[i] || protected[i]) {
            break;
        }
    }
}

fn growth_water(plot: &Plot, crop: &Crop) -> (f32, f32) {
    let water = water_delay(plot.water_needed(crop) as f32, plot.moisture);
    let max_water = if plot.stage > 0 {
        crop.later_water_max.or(crop.water_max)
    } else {
        crop.water_max
    };
    let excess = max_water.map_or(0.0, |max| water_delay(plot.moisture, max as f32));
    (water, excess)
}

// SFarmingSystem.growPlant is also called immediately by harvest. The
// scheduled path reads water and mildew before the current weather tick.
struct GrowthStep {
    neighbors: Neighbors,
    age: f64,
    rules: FarmRules,
    temperature: f32,
    winter: bool,
    seed: u64,
}

impl GrowthStep {
    fn regrow(self, plot: &mut Plot, crop: &Crop, stage: i32) {
        let (water, excess) = growth_water(plot, crop);
        let mildew = plot.pests[0];
        // Lua resets nbOfGrow before growPlant increments it. Bad care
        // cancels that increment, leaving one stage less than normal.
        plot.stage = stage - 1;
        plot.fertilizer = 0;
        self.apply(plot, crop, water, excess, mildew);
        if plot.health <= 0.0 {
            plot.die(crop);
        } else {
            plot.refresh_sprite(crop);
        }
    }

    fn apply(self, next: &mut Plot, crop: &Crop, water: f32, excess: f32, mildew: f32) {
        let Self { age, rules, temperature, winter, seed, neighbors } = self;
        let mut schedule = Rng::new(seed ^ 0x6772_6f77);
        next.fertilizer = next.fertilizer.saturating_sub(1);
        next.compost = false;
        let disease = if mildew >= 60.0 {
            -2.0
        } else if mildew >= 30.0 {
            -1.0
        } else if mildew >= 10.0 {
            mildew
        } else {
            0.0
        };
        let delay = if next.stage >= crop.full_grown || disease == -2.0 {
            next.health = 0.0;
            0.0
        } else if water < 0.0 || excess < 0.0 || disease < 0.0 {
            next.bad_care |= water < 0.0 || excess < 0.0;
            if [water, excess, disease].contains(&-1.0) {
                30.0
            } else {
                next.health -= 4.0 * next.stress_multiplier();
                50.0
            }
        } else {
            next.stage += 1;
            if next.stage == crop.full_grown {
                crop.rot_hours.unwrap_or_else(|| (crop.grow_hours / 2.0).floor())
            } else {
                crop.grow_hours + f64::from(water + excess + disease)
            }
        };
        if next.health > 0.0 {
            next.next_grow = age.floor()
                + growth_delay(delay / rules.speed, schedule.below(25));
            infest(
                next,
                crop,
                rules,
                temperature,
                winter,
                &mut Rng::new(seed),
                neighbors,
            );
        }
    }
}

fn water_delay(min: f32, level: f32) -> f32 {
    if level >= min {
        0.0
    } else if level >= (min / 1.1).floor() {
        min - level
    } else if level >= (min / 1.3).floor() {
        -1.0
    } else {
        -2.0
    }
}

// calcNextGrowing only replaces non-positive delays. At high speed a
// positive fraction is retained in the transmitted nextGrowing field.
fn growth_delay(hours: f64, offset: u32) -> f64 {
    let delay = hours + f64::from(offset) - 12.0;
    if delay <= 0.0 { 1.0 } else { delay }
}

fn growth_interval(crop: &Crop, rules: FarmRules) -> f64 {
    crop.grow_hours / rules.speed
}

#[cfg(test)]
mod tests {
    use super::*;
    use nec_game::{inventory::Inventory, loot::LootTables};
    use nec_persist::MemoryStore;
    use nec_proto::{connection::ConnectionDetailsBody, services::RoleWire};

    #[test]
    fn queued_rain_rolls_back_both_squares_and_retries_once_before_restart() {
        let media = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
        let data = nec_game::GameData::load(&media, "Muldraugh, KY").unwrap();
        let path = std::env::temp_dir().join(format!("necrod-rain-{}.db", std::process::id()));
        assert!(!path.exists());
        let open = |age| {
            let store = nec_persist::SqliteStore::open_writer_fixture(&path).unwrap();
            let mut game = Game::new(data.inventory(Box::new(store), 4242));
            game.set_world(data.world.clone());
            game.world_age = age;
            game.load_topology(Some(&media)).unwrap();
            game.load_farming(Some(&media), FarmRules::default()).unwrap();
            game
        };
        let mut game = open(2.5);
        let sites = [(10654, 10266, 0), (10655, 10266, 0)];
        for (i, at) in sites.into_iter().enumerate() {
            let mut plot: Plot = serde_json::from_str(r#"{
                "id":2,"crop":"Carrots","stage":0,"moisture":0,"health":52,
                "fertilizer":0,"pests":[5,5,5,5],"last_water":0,"next_grow":3,
                "last_update":2.5,"moisture_tick":15,"exterior":true,"owner":0,
                "sprite":"vegetation_farming_dying_01_32","name":"Carrots"
            }"#).unwrap();
            plot.id += i as i32;
            game.apply_plot(at, Some(plot), &[], Vec::new()).unwrap();
        }
        game.positions.insert(1, (10654.0, 10266.0, 0.0));
        let water = |game: &Game| sites.map(|at| game.farming.plots[&at].moisture);
        let records = |game: &Game| sites.map(|at| game.inventory.store().get(&plot_key(at)));
        let old = records(&game);
        let mut db = rusqlite::Connection::open(&path).unwrap();
        db.execute_batch("CREATE TRIGGER reject_square AFTER UPDATE ON meta
            WHEN new.name='m8:square:10655:10266:0' BEGIN SELECT RAISE(ABORT, 'reject square'); END;").unwrap();
        game.world_age = 2.68;
        game.farm_weather_fixture(1.0, false, false);
        game.outbox.clear();
        game.tick_farming(100);
        assert!(game.pending_publication.is_some());
        assert!(!game.resolve_world_writes(true));
        assert_eq!(water(&game), [0.0; 2]);
        assert_eq!(records(&game), old);
        assert!(!game.outbox.iter().any(|out| out.kind == PacketType::GlobalObjects));
        db.execute_batch("DROP TRIGGER reject_square").unwrap();
        let lock = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate).unwrap();
        game.tick_farming(110);
        assert!(game.resolve_world_writes(false));
        assert_eq!(water(&game), [0.0; 2]);
        lock.rollback().unwrap();
        assert!(!game.resolve_world_writes(true));
        assert_eq!(water(&game), [30.0; 2]);
        assert_eq!(game.outbox.iter().filter(|out| out.kind == PacketType::GlobalObjects).count(), 2);
        drop(game);
        drop(db);
        let mut restored = open(2.68);
        restored.tick_farming(120);
        assert!(!restored.resolve_world_writes(true));
        assert_eq!(water(&restored), [30.0; 2]);
        drop(restored);
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn weather_fanout_keeps_latest_plot_and_cancels_stale_notices() {
        let media = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
        let data = nec_game::GameData::load(&media, "Muldraugh, KY").unwrap();
        let mut game = Game::new(data.inventory(Box::new(MemoryStore::new()), 4242));
        game.set_world(data.world.clone());
        game.world_age = 2.5;
        game.load_farming(Some(&media), FarmRules::default())
            .unwrap();
        let sites = [(10654, 10266, 0), (10655, 10266, 0)];
        for (i, at) in sites.into_iter().enumerate() {
            let mut plot: Plot = serde_json::from_str(r#"{
                "id":2,"crop":"Carrots","stage":0,"moisture":56,"health":52,
                "fertilizer":0,"pests":[5,5,5,5],"last_water":0,"next_grow":3,
                "last_update":2.5,"moisture_tick":15,"exterior":true,"owner":0,
                "sprite":"vegetation_farming_01_32","name":"Carrots"
            }"#).unwrap();
            plot.id += i as i32;
            game.apply_plot(at, Some(plot), &[], Vec::new()).unwrap();
        }
        for id in 0..100 {
            game.positions.insert(id, (10654.0, 10266.0, 0.0));
        }
        game.farm_weather_fixture(1.0, false, false);
        game.world_age = 2.68;
        game.outbox.clear();
        game.tick_farming(100);
        for at in sites {
            assert_eq!(game.farming.plots[&at].moisture, 86.0);
        }
        assert_eq!(game.outbox.len(), 200);
        assert!(game.farming.weather_notices.contains(&sites[1]));
        game.outbox.clear();
        game.tick_farming(110);
        assert_eq!(game.outbox.len(), 200);
        assert!(game.farming.weather_notices.is_empty());
        game.world_age = 2.84;
        game.tick_farming(120);
        assert!(game.farming.weather_notices.contains(&sites[1]));
        game.apply_plot(sites[1], None, &[], Vec::new()).unwrap();
        game.outbox.clear();
        game.tick_farming(130);
        assert!(game.farming.weather_notices.is_empty());
        assert!(game.outbox.is_empty());
    }

    #[test]
    fn rain_on_the_due_tick_waters_after_growth_and_does_not_repeat_on_reload() {
        let media = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
        let data = nec_game::GameData::load(&media, "Muldraugh, KY").unwrap();
        let mut game = Game::new(data.inventory(Box::new(MemoryStore::new()), 4242));
        game.set_world(data.world.clone());
        game.world_age = 2.5;
        game.load_farming(Some(&media), FarmRules::default())
            .unwrap();
        let at = (10654, 10266, 0);
        let plant: Plot = serde_json::from_str(
            r#"{
            "id":2,"crop":"Carrots","stage":0,"moisture":0,"health":52,
            "fertilizer":0,"pests":[5,5,5,5],"last_water":0,"next_grow":3,
            "last_update":2.5,"moisture_tick":15,"exterior":true,"owner":0,
            "sprite":"vegetation_farming_dying_01_32","name":"Carrots"
        }"#,
        )
        .unwrap();
        game.apply_plot(at, Some(plant), &[], Vec::new()).unwrap();
        game.farm_weather_fixture(1.0, false, false);
        for (age, water) in [(2.68, 30.0), (2.84, 60.0), (3.01, 90.0)] {
            game.world_age = age;
            game.tick_farming(game.now_ms());
            let plot = &game.farming.plots[&at];
            assert_eq!(plot.moisture, water);
            assert_eq!(plot.stage, 0);
        }
        let mut plot = game.farming.plots[&at].clone();
        assert!(plot.bad_care && (21.0..=45.0).contains(&plot.next_grow));
        plot.next_grow = 3.0;
        game.apply_plot(at, Some(plot), &[], Vec::new()).unwrap();
        game.world_age = 3.18;
        game.tick_farming(game.now_ms());
        let plot = &game.farming.plots[&at];
        assert_eq!((plot.stage, plot.health, plot.moisture), (1, 52.0, 100.0));
        assert_eq!(plot.sprite, "vegetation_farming_01_33");
        let due = plot.next_grow;
        assert!((423.0..=447.0).contains(&due));
        game.load_farming(Some(&media), FarmRules::default())
            .unwrap();
        game.tick_farming(game.now_ms());
        assert_eq!(game.farming.plots[&at].next_grow, due);
        assert_eq!(game.farming.plots[&at].stage, 1);
    }

    #[test]
    fn farm_options_follow_committed_admin_changes_and_restart() {
        let media = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
        let data = nec_game::GameData::load(&media, "Muldraugh, KY").unwrap();
        let (store, fail) = nec_game::fixtures::store_with_failure_injection(Box::new(MemoryStore::new()));
        let mut game = Game::new(data.inventory(store, 81));
        game.load_farming(Some(&media), FarmRules::default()).unwrap();
        game.console_command("adduser grower necrod-fixture");
        let login = nec_proto::Login {
            username: "grower".into(), password: crate::game::services::FIXTURE_VERIFIER.into(),
            client_version: "42.23.0".into(), auth_type: 1,
        };
        game.login_account(1, "127.0.0.1".parse().unwrap(), &login).unwrap();
        game.prepare_character(1, "grower", 0, &[], &[], &[]).unwrap();
        game.player_ready(1, (10653.5, 10266.5, 0.));
        game.mark_services_joined(1);
        let wire = |pairs: &[(&str, &str)]| {
            let mut buf = vec![];
            nec_proto::connection::write_sandbox_options(&mut buf, pairs, "");
            buf
        };
        let request = wire(&[
            ("KillInsideCrops", "false"), ("FarmingSpeedNew", "2.5"), ("PlantResilience", "5"),
            ("PlantGrowingSeasons", "false"), ("PlaceDirtAboveground", "true"),
            ("FarmingAmountNew", "0.25"), ("PlantAbundance", "1"), ("Farming", "5"),
        ]);
        assert!(game.on_sandbox_options(1, &request).is_none());
        game.console_command("setrole grower admin");
        fail();
        assert!(game.on_sandbox_options(1, &request).is_none());
        assert_eq!(game.farming.rules.speed, 1.);
        assert!(game.farming.rules.kill_inside);
        game.on_sandbox_options(1, &request).unwrap();
        let check = |game: &Game| {
            let rules = game.farming.rules;
            assert_eq!(growth_interval(&game.farming.definitions["Carrots"], rules), 432. / 2.5);
            assert_eq!(moisture::decay_hours(rules.resilience), 2);
            assert!(!rules.growing_seasons && !rules.kill_inside && rules.place_aboveground);
            assert_eq!(game.sandbox_setting("FarmingAmountNew"), Some("0.25"));
        };
        check(&game);
        for pair in [("FarmingSpeedNew", "100.1"), ("FarmingAmountNew", "0.09"),
                     ("PlantResilience", "0"), ("KillInsideCrops", "yes")] {
            assert!(game.on_sandbox_options(1, &wire(&[pair])).is_none());
            check(&game);
        }
        let mut restored = Game::new(game.inventory);
        restored.load_farming(Some(&media), FarmRules::default()).unwrap();
        restored.load_services().unwrap();
        check(&restored);
    }

    #[test]
    fn carrot_health_checks_indoor_policy_greenhouses_and_seasonal_hardiness() {
        let media = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
        let defs = crops::load(&media);
        let crop = &defs["Carrots"];
        assert_eq!(growth_delay(4.25, 8), 0.25);
        assert_eq!(growth_delay(4., 8), 1.);
        assert_eq!(growth_delay(4., 7), 1.);
        assert_eq!(crop.bad_months, [1, 10, 11, 12]);
        assert_eq!(crop.bad_month_hardy_level, Some(4));
        let base: Plot = serde_json::from_str(r#"{
            "id":1,"crop":"Carrots","stage":2,"moisture":80,"health":50,
            "fertilizer":0,"pests":[0,0,0,0],"last_water":0,"next_grow":436,
            "last_update":0,"exterior":false,"owner":1,"sprite":"","name":"Carrots"
        }"#).unwrap();
        let run = |plant: &Plot, rules, greenhouse, winter, expected: f32, cursed| {
            let mut next = plant.clone();
            HealthStep { month: 10, winter, sunny: true, greenhouse, temperature: 18. }
                .apply(&mut next, crop, rules, 0., 0.);
            assert!((next.health - expected).abs() < 0.001, "{}", next.health);
            assert_eq!(next.cursed, cursed);
        };
        let rules = FarmRules::default();
        run(&base, rules, false, false, 49.4, false);
        run(&base, rules, true, false, 50.65, false);
        run(&base, rules.overlay("KillInsideCrops = false,"), false, false, 50.65, false);
        let mut outside = base;
        outside.exterior = true;
        run(&outside, rules, false, false, 44.2, true);
        run(&outside, rules.overlay("PlantGrowingSeasons = false,"), false, true, 51.4, false);
        outside.stage = 3; // stock nbOfGrow = 4
        run(&outside, rules, false, false, 50.4, false);
        run(&outside, rules, false, true, 50.2, true);
    }

    #[test]
    fn farming_cheat_limits_the_global_command_and_commits_before_replication() {
        let media = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
        let data = nec_game::GameData::load(&media, "Muldraugh, KY").unwrap();
        let (store, fail) = nec_game::fixtures::store_with_failure_injection(Box::new(MemoryStore::new()));
        let mut game = Game::new(data.inventory(store, 81));
        game.set_world(data.world.clone());
        game.load_farming(Some(&media), FarmRules::default()).unwrap();
        game.console_command("adduser grower necrod-fixture");
        let login = nec_proto::Login {
            username: "grower".into(),
            password: crate::game::services::FIXTURE_VERIFIER.into(),
            client_version: "42.23.0".into(),
            auth_type: 1,
        };
        game.login_account(1, "127.0.0.1".parse().unwrap(), &login).unwrap();
        game.prepare_character(1, "grower", 0, &[], &[], &[]).unwrap();
        game.player_ready(1, (10653.5, 10266.5, 0.));
        game.mark_services_joined(1);
        let at = (10654, 10266, 0);
        let dig = Job { at, action: Action::Plow(None), expected_id: None, duration: 4400 };
        game.positions.insert(1, (10649.5, 10266.5, 0.));
        game.console_command("setrole grower admin");
        game.on_role_packet(1, PacketType::Cheats, &[0, 0, 0, 0, 0, 1, 7]);
        assert!(game.check_farm(1, &dig).is_err());
        game.on_role_packet(1, PacketType::Cheats, &[0, 0, 0, 0, 0, 1, 6]);
        assert!(game.check_farm(1, &dig).is_ok());
        game.console_command("setrole grower user");
        assert!(game.finish_farm_action(1, dig).is_err());
        game.positions.insert(1, (10653.5, 10266.5, 0.));
        game.finish_farm_action(1, Job {
            at, action: Action::Plow(None), expected_id: None, duration: 0,
        }).unwrap();
        let mut plant = game.farming.plots[&at].clone();
        assert!(Value::get(&game.farm_plot_state(&plant), "nextGrowing").is_none());
        plant.crop = Some("Carrots".into());
        plant.stage = 0;
        plant.next_grow = 500.;
        plant.refresh_sprite(&game.farming.definitions["Carrots"]);
        game.apply_plot(at, Some(plant), &[], Vec::new()).unwrap();
        let remote = Job {
            at,
            expected_id: Some(game.farming.plots[&at].id),
            action: Action::Remove,
            duration: 1200,
        };
        game.positions.insert(1, (10649.5, 10266.5, 0.));
        assert!(game.check_farm(1, &remote).is_err());
        let command = |name, delta| {
            let mut bytes = vec![0, 2];
            bytes.extend(Command {
                slot: 0, module: FARM.into(), verb: "cheat".into(),
                args: vec![field("var", text(name)), field("count", Value::Number(delta)),
                    field("x", Value::Number(10654.)), field("y", Value::Number(10266.)),
                    field("z", Value::Number(0.))],
            }.encode_server());
            bytes
        };
        let enable = |g: &mut Game| {
            g.on_role_packet(1, PacketType::Cheats, &[0, 0, 0, 0, 0, 1, 7]);
        };
        let aphids = command("aphidLvl", 5.);
        enable(&mut game);
        game.on_global_objects(1, &aphids);
        game.console_command("setrole grower admin");
        game.on_global_objects(1, &aphids);
        assert_eq!(game.farming.plots[&at].pests, [0.; 4]);
        assert!(game.check_farm(1, &remote).is_err());
        game.on_role_packet(1, PacketType::Cheats, &[0, 0, 0, 0, 0, 1, 13]);
        assert!(game.instant_actions_enabled(1));
        assert!(!game.player_farming_cheat(1));
        assert!(game.check_farm(1, &remote).is_ok());
        game.on_role_packet(1, PacketType::Cheats, &[0, 0, 0, 0, 0, 0]);
        assert!(game.finish_farm_action(1, remote.clone()).is_err());
        enable(&mut game);
        assert!(game.player_farming_cheat(1));
        assert!(game.check_farm(1, &remote).is_ok());
        assert!(game.check_farm(1, &Job { duration: 0, ..remote.clone() }).is_err());
        game.positions.insert(1, (10000.5, 10266.5, 0.));
        assert!(game.check_farm(1, &remote).is_err());
        game.outbox.clear();
        game.on_global_objects(1, &command("owner", 1.));
        game.on_global_objects(1, &command("waterLvl", f64::NAN));
        game.positions.insert(1, (10654.5, 10266.5, 1.));
        assert!(game.check_farm(1, &remote).is_err());
        game.on_global_objects(1, &aphids);
        game.positions.insert(1, (10650.5, 10266.5, 0.));
        fail();
        game.on_global_objects(1, &aphids);
        assert_eq!(game.farming.plots[&at].pests, [0.; 4]);
        assert!(game.outbox.is_empty());
        game.on_global_objects(1, &aphids);
        assert!(game.outbox.iter().any(|o| o.kind == PacketType::ObjectModData));
        for (name, count) in [("mildewLvl", 5.), ("slugsLvl", 10.), ("fliesLvl", 15.),
            ("waterLvl", -50.), ("waterLvl", 90.), ("health", 100.), ("nextGrowing", -421.)] {
            game.on_global_objects(1, &command(name, count));
        }
        game.console_command("setrole grower user");
        assert!(game.finish_farm_action(1, remote).is_err());
        game.on_global_objects(1, &aphids);
        let saved: Plot = serde_json::from_slice(&game.inventory.store().get(&plot_key(at)).unwrap()).unwrap();
        assert_eq!(saved.pests, [5., 5., 15., 10.]);
        assert_eq!((saved.health, saved.moisture, saved.next_grow, saved.stage), (100., 90., 79., 0));
    }

    #[test]
    fn stock_destroy_command_tramples_a_crop_but_removes_an_empty_furrow() {
        let media = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
        let data = nec_game::GameData::load(&media, "Muldraugh, KY").unwrap();
        let mut game = Game::new(data.inventory(Box::new(MemoryStore::new()), 81));
        game.set_world(data.world.clone());
        game.load_farming(Some(&media), FarmRules::default())
            .unwrap();
        game.prepare_character(1, "grower", 0, &[], &[], &[])
            .unwrap();
        game.slots.insert(1, 0);
        let at = (10654, 10266, 0);
        game.positions.insert(1, (10653.5, 10266.5, 0.0));
        let dig = Job {
            at,
            action: Action::Plow(None),
            expected_id: None,
            duration: 0,
        };
        game.finish_farm_action(1, dig).unwrap();
        // Stock dedicated destroy.pcapng frames 25 and 331.
        let hex = concat!(
            "000200076661726d696e67000764657374726f790100000003",
            "000001780140c4cf0000000000000001790140c40d0000000000",
            "0000017a010000000000000000"
        );
        let bytes: Vec<_> = (0..hex.len())
            .step_by(2)
            .map(|i| u8::from_str_radix(&hex[i..i + 2], 16).unwrap())
            .collect();
        let furrow = game.farming.plots[&at].clone();
        let mut plant = furrow.clone();
        plant.crop = Some("Carrots".into());
        plant.stage = 1;
        plant.moisture = 100.0;
        plant.pests = [5.0; 4];
        plant.next_grow = 429.0;
        plant.refresh_sprite(&game.farming.definitions["Carrots"]);
        game.apply_plot(at, Some(plant), &[], Vec::new()).unwrap();
        game.on_global_objects(2, &bytes);
        assert!(!game.farming.plots[&at].destroyed);
        game.on_global_objects(1, &bytes);
        let saved: Plot =
            serde_json::from_slice(&game.inventory.store().get(&plot_key(at)).unwrap()).unwrap();
        assert!(saved.destroyed && !saved.harvested);
        assert_eq!(saved.sprite, "vegetation_farming_trampled_01_33");
        assert_eq!(
            (saved.moisture, saved.health, saved.next_grow),
            (0.0, 0.0, 0.0)
        );
        assert_eq!(saved.pests, [0.0; 4]);
        game.outbox.clear();
        game.on_global_objects(1, &bytes);
        assert!(game.outbox.is_empty());
        game.apply_plot(at, Some(furrow), &[], Vec::new()).unwrap();
        game.on_global_objects(1, &bytes);
        assert!(!game.farming.plots.contains_key(&at));
        assert!(game.inventory.store().get(&plot_key(at)).is_none());
        assert!(game.objects_on_site(at).is_empty());
    }

    #[test]
    fn stock_carrot_doses_preserve_separate_compost_and_overfeeding_state() {
        let media = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
        let defs = crops::load(&media);
        let crop = &defs["Carrots"];
        let mut rng = Rng::new(44);
        // Old saves lack the three optional treatment flags.
        let mut plant: Plot = serde_json::from_str(
            r#"{
            "id":1,"crop":"Carrots","stage":0,"moisture":0,"health":53,
            "fertilizer":0,"pests":[0,0,0,0],"last_water":0,"next_grow":436,
            "last_update":0,"exterior":true,"owner":1,"sprite":"","name":"Carrots"
        }"#,
        )
        .unwrap();
        let mut winter = plant.clone();
        winter.fertilize(crop, false, true, 0, &mut rng);
        assert_eq!(
            (winter.next_grow, winter.health, winter.fertilizer),
            (436.0, 53.0, 1)
        );
        let mut weedy = plant.clone();
        weedy.weeds = true;
        weedy.fertilize(crop, true, false, 10, &mut rng);
        assert_eq!(
            (weedy.next_grow, weedy.health, weedy.bonus_yield),
            (416.0, 63.0, false)
        );
        plant.fertilize(crop, false, false, 0, &mut rng);
        assert_eq!(
            (plant.next_grow, plant.health, plant.fertilizer),
            (396.0, 63.0, 1)
        );
        plant.fertilize(crop, true, false, 0, &mut rng);
        plant = serde_json::from_slice(&serde_json::to_vec(&plant).unwrap()).unwrap();
        plant.fertilize(crop, true, false, 0, &mut rng);
        assert!(plant.compost);
        assert_eq!(
            (plant.next_grow, plant.health, plant.fertilizer),
            (356.0, 73.0, 1)
        );
        for (dose, health, cursed) in [(2, 48.0, false), (3, 23.0, true), (4, 0.0, false)] {
            plant.fertilize(crop, false, false, 0, &mut rng);
            assert_eq!(
                (plant.fertilizer, plant.health, plant.cursed),
                (dose, health, cursed)
            );
        }
        assert_eq!(plant.next_grow, 0.0);
        assert!(!plant.bonus_yield && !plant.compost);
        assert_eq!(plant.sprite, "vegetation_farming_dead_01_32");
        assert_eq!(water_delay(70.0, 60.0), -1.0);
        assert_eq!(water_delay(70.0, 65.0), 5.0);
        assert_eq!(growth_interval(crop, FarmRules::default()), 432.0);
        assert_eq!(
            growth_interval(crop, FarmRules::default().overlay("FarmingSpeedNew=0.5,")),
            864.0
        );
    }

    #[test]
    fn digging_strains_the_working_arm_and_only_bent_postures_strain_the_back() {
        for (method, skill, expected, back) in [
            (DigMethod::LongTool, 0, 0.875, false),
            (DigMethod::Trowel, 0, 1.225, true),
            (DigMethod::Hands, 0, 1.75, true),
            (DigMethod::Hands, 10, 0.875, true),
        ] {
            let mut body = BodyHealth::default();
            plow_effects(&mut body, method, true, skill, 0.7, 2, &mut Rng::new(1));
            for location in Part::ALL {
                let affected = matches!(location, Part::HandR | Part::ForeArmR | Part::UpperArmR)
                    || (back && matches!(location, Part::TorsoUpper | Part::TorsoLower));
                let amount = if affected { expected } else { 0.0 };
                assert!((body.part_mut(location).stiffness - amount).abs() < 1e-5);
            }
            body.part_mut(Part::HandR).stiffness = 99.9;
            plow_effects(&mut body, method, true, skill, 0.7, 2, &mut Rng::new(2));
            assert_eq!(body.part_mut(Part::HandR).stiffness, 100.0);
        }
    }

    #[test]
    fn only_unprotected_hand_digging_rolls_a_scratch_even_with_strain_disabled() {
        let seed = (1..).find(|&seed| Rng::new(seed).below(10) == 0).unwrap();
        for (method, gloves) in [
            (DigMethod::Hands, true),
            (DigMethod::LongTool, false),
            (DigMethod::Trowel, false),
        ] {
            let mut body = BodyHealth::default();
            let before = body.condition.body.clone();
            plow_effects(&mut body, method, gloves, 0, 0.0, 2, &mut Rng::new(seed));
            assert_eq!(body.condition.body, before);
        }
        for (healer, severity, range) in [
            ("", 2, 5.0..10.0),
            ("base:fasthealer", 1, 0.5..2.5),
            ("base:slowhealer", 3, 15.0..30.0),
        ] {
            let mut body = BodyHealth::default();
            body.condition.traits.push(healer.into());
            plow_effects(
                &mut body,
                DigMethod::Hands,
                false,
                0,
                0.0,
                severity,
                &mut Rng::new(seed),
            );
            let parts = &body.condition.body.parts;
            assert_eq!(parts.iter().filter(|part| part.scratched).count(), 1);
            let hand = parts[..2].iter().find(|part| part.scratched).unwrap();
            assert!(range.contains(&hand.scratch_time));
            assert!(hand.bleeding && hand.bleeding_time > 0.0);
            assert_eq!(hand.stiffness, 0.0);
        }
    }

    #[test]
    fn plow_strain_commits_with_the_plot_and_uses_the_installed_dig_type() {
        let media = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
        let data = nec_game::GameData::load(&media, "Muldraugh, KY").unwrap();
        let (store, fail) =
            nec_game::fixtures::store_with_failure_injection(Box::new(MemoryStore::new()));
        let mut game = Game::new(data.inventory(store, 81));
        game.set_world(data.world.clone());
        game.load_farming(Some(&media), FarmRules::default())
            .unwrap();
        game.prepare_character(1, "digger", 0, &[], &[], &[])
            .unwrap();
        game.positions.insert(1, (10653.5, 10266.5, 0.0));
        game.sandbox.muscle_strain_factor = 0.7;
        let bag = ContainerId::PlayerInventory { player: 1 };
        let registry = game.inventory.catalog().lookup("Base.HandShovel").unwrap();
        let tool = game.inventory.build_item(registry, 45).unwrap();
        game.inventory.insert_item(&bag, tool).unwrap();
        let at = (10654, 10266, 0);
        let job = || Job {
            at,
            expected_id: None,
            action: Action::Plow(Some(OwnedItem(bag.clone(), 45))),
            duration: 2200,
        };
        let key = game.inventory.loaded_player_profile_key(1).unwrap();
        let before = game.bodies[&1].condition.body.clone();
        fail();
        assert!(game.finish_farm_action(1, job()).is_err());
        assert_eq!(game.bodies[&1].condition.body, before);
        assert!(!game.farming.plots.contains_key(&at));
        game.finish_farm_action(1, job()).unwrap();
        let saved = SavedProfile::decode(&game.inventory.store().get(&key).unwrap()).unwrap();
        assert!((saved.condition.body.parts[6].stiffness - 1.225).abs() < 1e-5);
        assert!(game.finish_farm_action(1, job()).is_err());
        assert_eq!(
            saved.condition.body.parts,
            game.bodies[&1].condition.body.parts
        );
    }

    #[test]
    fn flower_harvest_combines_strain_and_mood_with_the_correct_profile() {
        let media = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
        let data = nec_game::GameData::load(&media, "Muldraugh, KY").unwrap();
        let (store, fail) =
            nec_game::fixtures::store_with_failure_injection(Box::new(MemoryStore::new()));
        let mut game = Game::new(data.inventory(store, 81));
        game.set_world(data.world.clone());
        game.load_farming(Some(&media), FarmRules::default())
            .unwrap();
        game.world_age = 8.75;
        game.farming.rules.speed = 2.5;
        let at = (10_760, 9_426, 0);
        for (actor, name) in [(1, "planter"), (2, "harvester")] {
            game.prepare_character(actor, name, 0, &[], &[], &[])
                .unwrap();
            game.positions.insert(actor, (10_760.5, 9_426.5, 0.0));
        }
        let owner = game.inventory.loaded_player_profile_key(1).unwrap();
        let Key::Meta(owner_profile) = owner.clone() else {
            unreachable!()
        };
        use nec_proto::health::{BOREDOM, STRESS, UNHAPPINESS};
        game.sandbox.muscle_strain_factor = 0.7;
        let def = game.farming.definitions["Chamomile"].clone();
        assert!(def.low_harvest && def.flower);
        assert!(!game.farming.definitions["Basil"].flower);
        assert!(game.farming.definitions.values().any(|crop| !crop.low_harvest));
        for (actor, seed_slot, expected_xp) in [(2, Some(0), 18.75), (1, None, 18.75), (2, Some(1), 18.75)] {
            let mut plot: Plot = serde_json::from_str(r#"{
                "id":2,"crop":"Chamomile","stage":3,"moisture":90,"health":100,
                "fertilizer":0,"pests":[0,0,0,0],"last_water":0,"next_grow":99,
                "last_update":8,"moisture_tick":48,"exterior":true,"owner":1,
                "sprite":"vegetation_farming_02_140","name":"Chamomile"
            }"#).unwrap();
            plot.owner_profile = Some(owner_profile.clone());
            assert_eq!(game.farm_seed_slot(&plot), Some(0)); // legacy profile
            plot.seed_slot = seed_slot;
            let stored: Plot = serde_json::from_slice(&serde_json::to_vec(&plot).unwrap()).unwrap();
            assert_eq!(stored.seed_slot, seed_slot);
            let other = 3 - actor;
            let untouched = game.bodies[&other].condition.farming_xp;
            plot.stage = def.harvest;
            let count = harvest_count(&plot, &def, game.farming_level(actor));
            game.apply_plot(at, Some(plot), &[], Vec::new()).unwrap();
            let key = game.inventory.loaded_player_profile_key(actor).unwrap();
            let body = game.bodies.get_mut(&actor).unwrap();
            for part in [Part::TorsoUpper, Part::TorsoLower] {
                body.part_mut(part).stiffness = 0.0;
            }
            body.condition.stats[BOREDOM] = 45.;
            body.condition.stats[UNHAPPINESS] = 0.25;
            body.condition.stats[STRESS] = 0.75;
            let job = || Job {
                at, expected_id: Some(2), action: Action::TimedHarvest(0), duration: 1000,
            };
            let old = game.inventory.store().get(&key);
            game.outbox.clear();
            fail();
            assert!(game.finish_farm_action(actor, job()).is_err());
            assert_eq!(game.inventory.store().get(&key), old);
            assert_eq!(game.bodies[&actor].condition.stats[STRESS], 0.75);
            assert!(!game.outbox.iter().any(|o| o.kind == PacketType::PlayerStats));
            game.finish_farm_action(actor, job()).unwrap();
            assert!(game.finish_farm_action(actor, job()).is_err());
            let saved = SavedProfile::decode(&game.inventory.store().get(&key).unwrap()).unwrap();
            assert_eq!(saved.condition.stats[BOREDOM], 45. - count as f32 / 2.);
            assert_eq!(saved.condition.stats[UNHAPPINESS], 0.);
            assert_eq!(saved.condition.stats[STRESS], 0.);
            assert_eq!(saved.condition.farming_xp, expected_xp);
            assert_eq!(game.bodies[&other].condition.farming_xp, untouched);
            assert_eq!(saved.condition.stats, game.bodies[&actor].condition.stats);
            assert!(game.outbox.iter().any(|o| o.kind == PacketType::PlayerStats));
            for part in [Part::TorsoUpper, Part::TorsoLower] {
                assert!((game.bodies.get_mut(&actor).unwrap().part_mut(part).stiffness - 1.75).abs() < 0.001);
            }
            game.apply_plot(at, None, &[], Vec::new()).unwrap();
        }
    }

    #[test]
    fn direct_harvest_and_scything_preserve_plot_outcomes_without_timed_xp() {
        let media = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
        let data = nec_game::GameData::load(&media, "Muldraugh, KY").unwrap();
        let (store, fail) =
            nec_game::fixtures::store_with_failure_injection(Box::new(MemoryStore::new()));
        let mut game = Game::new(data.inventory(store, 81));
        game.set_world(data.world.clone());
        game.load_farming(Some(&media), FarmRules::default())
            .unwrap();
        game.world_age = 8.75;
        game.farming.rules.speed = 2.5;
        let at = (10_760, 9_426, 0);
        for (actor, name) in [(1, "planter"), (2, "harvester")] {
            game.prepare_character(actor, name, 0, &[], &[], &[])
                .unwrap();
            game.positions.insert(actor, (10_760.5, 9_426.5, 0.0));
        }
        let owner = game.inventory.loaded_player_profile_key(1).unwrap();
        let Key::Meta(owner_profile) = owner.clone() else {
            unreachable!()
        };
        let before_owner = game.inventory.store().get(&owner);
        let harvest = |id| Job {
            at,
            expected_id: Some(id),
            action: Action::Harvest(0),
            duration: 1_000,
        };
        let bag = ContainerId::PlayerInventory { player: 2 };
        for (id, crop, with_seed, remaining) in
            [(1, "Cabbages", false, None), (2, "Basil", true, Some(2)),
             (3, "Barley", true, None)]
        {
            let def = game.farming.definitions[crop].clone();
            let stage = if with_seed {
                def.full_grown
            } else {
                def.harvest
            };
            let planted = Plot {
                id,
                crop: Some(crop.into()),
                stage,
                moisture: 90.0,
                health: 100.0,
                fertilizer: 0,
                compost: false,
                cursed: false,
                bonus_yield: false,
                pests: [0.0; 4],
                last_water: 0.0,
                next_grow: 99.0,
                last_update: 0.0,
                moisture_tick: None,
                exterior: true,
                weeds: false,
                owner: 1,
                owner_profile: Some(owner_profile.clone()),
                seed_slot: None,
                harvest_cycle: 0,
                harvested: false,
                destroyed: false,
                bad_care: false,
                sprite: def.sprites[stage as usize].clone(),
                name: crop.into(),
            };
            game.apply_plot(at, Some(planted), &[], Vec::new()).unwrap();
            assert!(game.check_farm(1, &harvest(id)).is_ok());
            assert!(game.check_farm(2, &harvest(id)).is_ok());
            if def.scythe_harvest {
                assert_eq!(crop, "Barley");
                game.commit_mown_square(2, at, Vec::new(), Vec::new()).unwrap();
                let n = game.inventory.items_in(&bag).unwrap().len();
                assert!(n > 0);
                game.commit_mown_square(2, at, Vec::new(), Vec::new()).unwrap();
                assert_eq!(game.inventory.items_in(&bag).unwrap().len(), n);
            } else {
                assert_ne!(crop, "Barley");
                if def.grow_back.is_some() {
                    let before = game.inventory.items_in(&bag).unwrap();
                    let xp = game.bodies[&1].condition.farming_xp;
                    let old_plot = game.inventory.store().get(&plot_key(at));
                    let old_owner = game.inventory.store().get(&owner);
                    fail();
                    assert!(game.finish_farm_action(2, harvest(id)).is_err());
                    assert_eq!(game.inventory.items_in(&bag).unwrap(), before);
                    assert_eq!(game.bodies[&1].condition.farming_xp, xp);
                    assert_eq!(game.inventory.store().get(&plot_key(at)), old_plot);
                    assert_eq!(game.inventory.store().get(&owner), old_owner);
                    assert_eq!(game.farming.plots[&at].harvest_cycle, 0);
                    assert_eq!(game.farming.plots[&at].next_grow, 99.0);
                }
                game.finish_farm_action(2, harvest(id)).unwrap();
            }
            assert!(game.finish_farm_action(1, harvest(id)).is_err());
            let settled = &game.farming.plots[&at];
            assert_eq!(settled.id, id);
            assert_eq!(settled.harvest_cycle, 1);
            assert!(!settled.ready(&def));
            assert_eq!(settled.harvested, remaining.is_none());
            if let Some(stage) = remaining {
                assert_eq!(settled.stage, stage);
                assert_eq!(settled.sprite, def.sprites[stage as usize]);
                assert!((settled.next_grow - 8.0 - 484.0 / 2.5).abs() <= 12.0);
                let mut regrown = settled.clone();
                let step = || GrowthStep {
                    neighbors: Neighbors::default(),
                    age: 8.75, rules: game.farming.rules, temperature: 20.0,
                    winter: false, seed: 94,
                };
                regrown.moisture = 65.0;
                regrown.fertilizer = 1;
                regrown.compost = true;
                step().regrow(&mut regrown, &def, stage);
                assert_eq!(regrown.stage, stage - 1);
                assert!(regrown.bad_care && !regrown.compost);
                assert_eq!(regrown.fertilizer, 0);
                assert!((regrown.next_grow - 8.0 - 30.0 / 2.5).abs() <= 12.0);
                regrown.moisture = 20.0;
                step().regrow(&mut regrown, &def, stage);
                assert_eq!(regrown.health, 96.0);
                assert_eq!(regrown.sprite, def.dying_sprites[(stage - 1) as usize]);
                regrown.pests[0] = 60.0;
                step().regrow(&mut regrown, &def, stage);
                assert_eq!((regrown.health, regrown.next_grow), (0.0, 0.0));
            } else {
                assert!(def.trampled_sprites.contains(&settled.sprite));
            }
            let items = game.inventory.items_in(&bag).unwrap();
            let index = game.inventory.catalog().lookup(&def.seed_yield).unwrap();
            assert_eq!(
                items.iter().any(|item| item.registry_id() == index),
                with_seed
            );
            assert_eq!(game.inventory.store().get(&owner), before_owner);
            assert_eq!(game.bodies[&1].condition.farming_xp, 0.0);
            assert_eq!(game.bodies[&2].condition.farming_xp, 0.0);
            let reload: Plot =
                serde_json::from_slice(&game.inventory.store().get(&plot_key(at)).unwrap())
                    .unwrap();
            assert_eq!(reload.sprite, settled.sprite);
            assert_eq!(reload.harvest_cycle, 1);
            assert_eq!(reload.next_grow, settled.next_grow);
            game.apply_plot(at, None, &[], Vec::new()).unwrap();

            // A mature non-grain or immature grain is trampled, never harvested.
            let mut next = reload;
            next.stage = if def.scythe_harvest { def.harvest - 1 } else { def.harvest };
            next.health = 100.0;
            next.harvested = false;
            next.sprite = def.sprites[next.stage as usize].clone();
            game.apply_plot(at, Some(next), &[], Vec::new()).unwrap();
            let n = game.inventory.items_in(&bag).unwrap().len();
            game.commit_mown_square(2, at, Vec::new(), Vec::new()).unwrap();
            assert!(game.farming.plots[&at].destroyed);
            assert_eq!(game.farming.plots[&at].harvest_cycle, 1);
            assert_eq!(game.inventory.items_in(&bag).unwrap().len(), n);
            game.apply_plot(at, None, &[], Vec::new()).unwrap();
        }
    }

    #[test]
    fn scheduled_growth_can_generate_mildew_and_stock_spray_cures_it() {
        let media = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
        let data = nec_game::GameData::load(&media, "Muldraugh, KY").unwrap();
        let mut game = Game::new(data.inventory(Box::new(MemoryStore::new()), 81));
        game.set_world(data.world.clone());
        game.load_farming(
            Some(&media),
            FarmRules {
                growing_seasons: false,
                ..FarmRules::default()
            },
        )
        .unwrap();
        game.prepare_character(1, "planter", 0, &[], &[], &[])
            .unwrap();
        let at = (10_760, 9_426, 0);
        game.positions.insert(1, (10_760.5, 9_426.5, 0.0));
        let crop = "Cabbages";
        let due = game.world_age.floor() + 1.0;
        let plot = Plot {
            id: 1,
            crop: Some(crop.into()),
            stage: 0,
            moisture: 35.0,
            health: 100.0,
            fertilizer: 0,
            compost: false,
            cursed: false,
            bonus_yield: false,
            pests: [0.0; 4],
            last_water: 0.0,
            next_grow: due,
            last_update: game.world_age,
            moisture_tick: None,
            exterior: true,
            weeds: false,
            owner: 1,
            owner_profile: None,
            seed_slot: None,
            harvest_cycle: 0,
            harvested: false,
            destroyed: false,
            bad_care: false,
            sprite: game.farming.definitions[crop].sprites[0].clone(),
            name: crop.into(),
        };
        let mut source = plot.clone();
        source.crop = Some("Garlic".into());
        source.stage = 1;
        source.pests[0] = 1.0;
        source.weeds = true;
        let neighbor = (at.0 - 1, at.1 - 1, at.2);
        game.farming.plots.insert(neighbor, source);
        assert_eq!(game.farming.neighbors(at).protection, [false; 4]);
        game.farming.plots.get_mut(&neighbor).unwrap().stage = 2;
        let nearby = game.farming.neighbors(at);
        assert_eq!(nearby.protection, [false, true, false, false]);
        assert_eq!(game.farming.neighbors((at.0, at.1, 1)).protection, [false; 4]);
        assert_eq!(game.farming.neighbors((at.0 + 1, at.1, 0)).sources[0].0, [false; 4]);
        let mut clear = nearby;
        clear.sources[0].1 = false;
        let expose = |neighbors, seed| {
            let mut target = plot.clone();
            infest(&mut target, &game.farming.definitions[crop], game.farming.rules,
                20.0, false, &mut Rng::new(seed), neighbors);
            target.pests
        };
        assert!((0..1000).any(|s| expose(clear, s)[0] == 0.0 && expose(nearby, s)[0] == 1.0));
        assert!((0..1000).any(|s| expose(Neighbors::default(), s)[1] > 0.0));
        assert!((0..1000).all(|s| expose(nearby, s)[1] == 0.0));
        game.farming.plots.remove(&neighbor);
        game.apply_plot(at, Some(plot), &[], Vec::new()).unwrap();
        game.world_age = due;
        game.tick_farming(game.now_ms());
        let delayed = &game.farming.plots[&at];
        assert_eq!(delayed.stage, 0);
        assert!(delayed.bad_care);
        assert!((38.0..=62.0).contains(&(delayed.next_grow - due)));
        let due = delayed.next_grow;
        game.farming.plots.get_mut(&at).unwrap().moisture = 80.0;
        game.world_age = due;
        let tick = (due * 6.0).floor() as u64;
        game.zombie_seed = (0_u64..10_000)
            .find(|&seed| Rng::new(seed ^ 1 ^ tick.rotate_left(32)).below(200) == 0)
            .unwrap();
        game.tick_farming(game.now_ms());
        assert_eq!(game.farming.plots[&at].stage, 1);
        assert_eq!(game.farming.plots[&at].pests[0], 1.0);
        let inventory = ContainerId::PlayerInventory { player: 1 };
        let registry = game
            .inventory
            .catalog()
            .lookup("Base.GardeningSprayMilk")
            .unwrap();
        let item = game
            .inventory
            .build_item(registry, 200_001)
            .unwrap()
            .with_uses(2)
            .unwrap();
        game.inventory
            .insert_item(&inventory, item.clone())
            .unwrap();
        game.finish_farm_action(
            1,
            Job {
                at,
                expected_id: Some(1),
                duration: 0,
                action: Action::Cure(OwnedItem(inventory.clone(), item.id()), 1, 0),
            },
        )
        .unwrap();
        assert_eq!(game.farming.plots[&at].pests[0], 0.0);
        let remaining = game.inventory.items_in(&inventory).unwrap();
        assert_eq!(remaining[0].id(), item.id());
        assert_eq!(remaining[0].base_fields().unwrap().uses.unwrap_or(1), 1);
        assert!(game.outbox.iter().any(|e| e.kind == PacketType::ItemStats));
        assert!(!game.outbox.iter().any(|e| e.kind == PacketType::ReplaceInventoryItemInContainer));
    }

    #[test]
    fn captured_stock_sow_and_water_requests_commit_owned_items_and_resync_the_vessel() {
        // A native 42.22.2 ISSeedActionNew packet. Its plant is a saved Lua table
        // with a nested luaSystem table and x/y/z fields after that nested table.
        let hex = concat!(
            "01010000000f495353656564416374696f6e4e6577000000000004010009636861726163746572080000000100047365",
            "656406070000713fb30201000a747970654f66536565640100084361626261676573010005706c616e74030000001e00",
            "00057374617465000004706c6f770000056f776e65720100000000000000000000086e624f6647726f7701bff0000000",
            "00000000000a747970654f66536565640000046e6f6e6500000877617465724c766c01000000000000000000000b7761",
            "7465724e656564656401000000000000000000000e77617465724e65656465644d617801405900000000000000000d6c",
            "6173745761746572486f757201000000000000000000000b6e65787447726f77696e6701000000000000000000000668",
            "65616c746801405900000000000000000a66657274696c697a65720100000000000000000000096d696c6465774c766c",
            "01000000000000000000000861706869644c766c010000000000000000000008666c6965734c766c0100000000000000",
            "00000008736c7567734c766c0100000000000000000000086578746572696f7203010000076861735365656403000000",
            "0c686173566567657461626c650300000007626164436172650300000008686173576565647303000000066375727365",
            "640300000007636f6d706f7374030000000a626f6e75735969656c64030000000c6e61747572616c4c69676874030100",
            "000a7370726974654e616d6500001776656765746174696f6e5f6661726d696e675f30315f3100000a6f626a6563744e",
            "616d6500000b506c6f776564204c616e640000096c756153797374656d020000000300000c686f757273456c61707365",
            "6401401000000000000000000a73797374656d4e616d650000076661726d696e6700000977616e744e6f697365030000",
            "0001780140c5040000000000000001790140c26780000000000000017a010000000000000000",
        );
        let bytes: Vec<_> = (0..hex.len())
            .step_by(2)
            .map(|index| u8::from_str_radix(&hex[index..index + 2], 16).unwrap())
            .collect();
        use nec_proto::{inventory::TransactionState, timed_action::NetTimedAction};

        let at = (10_760, 9_423, 0);
        let request = NetTimedAction::decode(&bytes).unwrap().request.unwrap();
        let fields = timed_action::arguments(&request.arguments).unwrap();
        assert_eq!(
            argument_square(Argument::named(&fields, "plant").unwrap()),
            Some(at),
        );

        let media = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
        let data = nec_game::GameData::load(&media, "Muldraugh, KY").unwrap();
        let mut game = Game::new(data.inventory(Box::new(MemoryStore::new()), 31));
        game.set_world(data.world.clone());
        game.load_farming(Some(&media), FarmRules::default())
            .unwrap();
        game.prepare_character(1, "farmer", 0, &[], &[], &[])
            .unwrap();
        game.slots.insert(1, 0);
        game.positions
            .insert(1, (at.0 as f32 + 0.5, at.1 as f32 + 0.5, 0.0));
        game.finish_farm_action(
            1,
            Job {
                at,
                expected_id: None,
                action: Action::Plow(None),
                duration: 0,
            },
        )
        .unwrap();
        let bag = ContainerId::PlayerInventory { player: 1 };
        let seed = game.inventory.catalog().lookup("Base.CabbageSeed").unwrap();
        let seed = game.inventory.build_item(seed, 1_900_000_002).unwrap();
        game.inventory.insert_item(&bag, seed).unwrap();

        let peer = "127.0.0.1:16261".parse().unwrap();
        game.outbox.clear();
        game.on_net_timed_action(peer, 1, &bytes);
        assert!(game
            .outbox
            .iter()
            .any(|message| message.kind == PacketType::NetTimedAction
                && NetTimedAction::decode(&message.payload).unwrap().state
                    == TransactionState::Accept));
        game.skew_ms = 2_000;
        game.tick();
        let plot = &game.farming.plots[&at];
        assert_eq!(plot.crop.as_deref(), Some("Cabbages"));
        assert_eq!(plot.stage, 0);
        assert!(!game
            .inventory
            .items_in(&bag)
            .unwrap()
            .iter()
            .any(|item| item.id() == 1_900_000_002));

        let bottle_id = 1_900_000_111;
        let bottle = game.inventory.catalog().lookup("Base.WaterBottle").unwrap();
        let bottle = game.inventory.build_item(bottle, bottle_id).unwrap();
        // The captured watering action used still water. Fresh stock bottles can
        // also roll carbonated water, so seed the captured contents explicitly.
        let bottle = FluidContainer::filled(1.0, "BottlePlastic", "Water", 1.0)
            .unwrap()
            .write_item(&bottle)
            .unwrap();
        game.inventory.insert_item(&bag, bottle).unwrap();
        let hex = concat!(
            "02010000001249535761746572506c616e74416374696f6e000000000005010009636861726163746572",
            "080000000100046974656d06070000713fb36f0100047573657302400000000000000001000273710d00",
            "002a08000024cf0001000b6d617854696d65496e6974024040000000000000"
        );
        let water: Vec<_> = (0..hex.len())
            .step_by(2)
            .map(|index| u8::from_str_radix(&hex[index..index + 2], 16).unwrap())
            .collect();
        let vessel = OwnedItem(bag, bottle_id);
        game.on_net_timed_action(peer, 1, &water);
        game.outbox.clear();
        game.on_general_action(1, &[2, 0, 0, 0]);
        assert_eq!(game.outbox[0].kind, PacketType::SyncItemFields);
        assert_eq!(game.farm_water_item(1, &vessel).unwrap().1.amount(), 1.0);

        game.on_net_timed_action(peer, 1, &water);
        game.skew_ms = 3_000;
        game.tick();
        assert_eq!(game.farming.plots[&at].moisture, 20.0);
        let (bottle, fluid) = game.farm_water_item(1, &vessel).unwrap();
        assert!((fluid.amount() - 0.6).abs() < 0.00001);
        assert!(FluidContainer::from_item(&bottle).is_some());
        game.outbox.clear();
        let mut final_dose = vec![0, 2];
        final_dose.extend(
            Command {
                slot: 0,
                module: FARM.into(),
                verb: "water".into(),
                args: vec![
                    field("x", Value::Number(f64::from(at.0))),
                    field("y", Value::Number(f64::from(at.1))),
                    field("z", Value::Number(f64::from(at.2))),
                    field("uses", Value::Number(1.0)),
                ],
            }
            .encode_server(),
        );
        game.on_global_objects(1, &final_dose);
        game.on_global_objects(1, &final_dose);
        assert_eq!(game.outbox.len(), 1);
        assert_eq!(game.outbox[0].kind, PacketType::SyncItemFields);
        assert_eq!(game.farming.plots[&at].moisture, 20.0);
        assert!((game.farm_water_item(1, &vessel).unwrap().1.amount() - 0.6).abs() < 0.00001);

        game.on_net_timed_action(peer, 1, &water);
        let mut rain = game.farming.plots[&at].clone();
        rain.moisture = 100.0;
        game.apply_plot(at, Some(rain), &[], Vec::new()).unwrap();
        game.outbox.clear();
        game.skew_ms = 4_000;
        game.tick();
        let sync = game
            .outbox
            .iter()
            .find(|packet| packet.kind == PacketType::SyncItemFields)
            .unwrap();
        let liquid = fluid.encode();
        assert_eq!(liquid[..2], [0, 0xc6]);
        let mut reader = Reader::new(&sync.payload);
        assert_eq!(reader.i16().unwrap(), 1);
        assert_eq!(reader.take(3).unwrap(), [7, 0, 1]);
        assert_eq!(reader.i32().unwrap(), bottle_id);
        reader.take(68).unwrap(); // fixed ItemFields and empty optional names/pages
        assert!(reader.bool().unwrap());
        assert_eq!(reader.take(liquid.len()).unwrap(), liquid);
        assert!(!reader.bool().unwrap()); // mod data
        assert!(!reader.bool().unwrap()); // favourite
        assert!(!reader.bool().unwrap()); // visual
        assert_eq!(reader.u8().unwrap(), 0); // clothing patches
        assert!(!reader.bool().unwrap()); // map
        reader.finish().unwrap();
        assert!(game.outbox.iter().any(|message| {
            message.kind == PacketType::NetTimedAction
                && NetTimedAction::decode(&message.payload).unwrap().state
                    == TransactionState::Reject
        }));
        assert!((game.farm_water_item(1, &vessel).unwrap().1.amount() - 0.6).abs() < 0.00001);
    }

    #[test]
    fn connection_details_global_objects_match_the_stock_reader_before_reset_and_dictionary() {
        let mut game = Game::new(Inventory::new(
            Box::new(nec_game::fixtures::FakeMap),
            Box::new(MemoryStore::new()),
            nec_game::fixtures::catalog(),
            LootTables::default(),
            1,
        ));
        let media = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
        game.load_farming(Some(&media), FarmRules::default())
            .unwrap();
        let details = ConnectionDetailsBody {
            reset_id: 0,
            max_players: 2,
            role_name: "player".into(),
            role_description: String::new(),
            game_map: "Muldraugh, KY".into(),
            start: (10_700, 9_400, 0),
            poisonous_berry: String::new(),
            poisonous_mushroom: String::new(),
            world_dictionary: vec![0xaa, 0xbb, 0xcc],
        };
        let without_m8 = details.encode();
        let global_objects_at = without_m8.len() - details.world_dictionary.len() - 8 - 1;
        let payload = details.encode_with_global_objects(
            &[],
            &[],
            RoleWire {
                name: &details.role_name,
                description: &details.role_description,
                colour: [1.0; 4],
                position: 0,
                capabilities: &[],
                read_only: false,
            },
            &game.global_objects_initial(),
        );
        assert_eq!(
            payload[..global_objects_at],
            without_m8[..global_objects_at]
        );

        let mut stock = Reader::new(&payload[global_objects_at..]);
        let mut expected = vec!["campfire", "trap", "feedingTrough"];
        if !game.farming.definitions.is_empty() {
            expected.insert(0, "farming");
        }
        assert_eq!(stock.u8().unwrap() as usize, expected.len());
        for name in expected {
            assert_eq!(stock.utf().unwrap(), name);
            assert!(stock.bool().unwrap(), "{name} includes a stock table");
            let fields = table::read(&mut stock).unwrap();
            assert_eq!(
                Value::get(&fields, "_objects"),
                Some(&Value::Table(Vec::new()))
            );
            if name == "farming" {
                assert_eq!(
                    Value::get(&fields, "hoursElapsed"),
                    Some(&Value::Number(f64::from(game.farming.hour))),
                );
            }
        }
        assert_eq!(stock.i32().unwrap(), 0); // resetId
        assert_eq!(stock.utf().unwrap(), ""); // poisonousBerry
        assert_eq!(stock.utf().unwrap(), ""); // poisonousMushroom
        assert_eq!(stock.rest(), details.world_dictionary);
    }
}
