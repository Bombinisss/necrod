mod catch;
mod school;

use super::farming::{argument_square, field, object_body};
use super::topology::{position_square, At, Object};
use super::{Game, Outgoing, Target};
use nec_game::body_damage::BodyHealth;
use nec_game::inventory::{ItemEdit, Reject};
use nec_game::loot::Rng;
use nec_persist::{Key, StoreWrite};
use nec_proto::classes::{LuaTable, LuaValue};
use nec_proto::inventory::ContainerId;
use nec_proto::item::ItemRecord;
use nec_proto::services::{put_f32, put_i16, put_i32, put_i64};
use nec_proto::table::{self, Command, Table, Value};
use nec_proto::timed_action::{self, Argument, ObjectRef, TimedRequest};
use nec_proto::{PacketType, Reader};
use school::{School, Schools};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::io;
use std::path::Path;

const STATE: &str = "m8:fishing";
const NET: &str = "m8:net:";
const CAST: u8 = 1;
const STOP: u8 = 2;
const FISH: u8 = 4;
const PARAMS: u8 = 8;
const CAST_PARAMS: u8 = CAST | PARAMS;
const CAST_DURATION: i64 = 100_000;

#[derive(Clone, Serialize, Deserialize)]
struct State {
    fish_seed: i32,
    trash_seed: i32,
    chum: BTreeMap<i64, i32>,
    #[serde(default)]
    chum_full_at: BTreeMap<i64, i32>,
    #[serde(default)]
    schools: Vec<School>,
    #[serde(default)]
    stock_coordinate_keys: bool,
    #[serde(default)]
    stock_calendar: bool,
}

impl Default for State {
    fn default() -> Self {
        Self {
            fish_seed: 0x8f89,
            trash_seed: 0x9f85,
            chum: BTreeMap::new(),
            chum_full_at: BTreeMap::new(),
            schools: Vec::new(),
            stock_coordinate_keys: true,
            stock_calendar: true,
        }
    }
}

#[derive(Clone, Serialize, Deserialize)]
struct Net {
    id: i32,
    sprite: i32,
    updated: f64,
    bait: f32,
}

#[derive(Clone)]
struct Cast {
    id: u8,
    rod: i32,
    at: At,
    reach: f32,
    catch_at: f64,
    accelerated_at: Option<f64>,
    lure: Option<String>,
    expires: f64,
    offer: Option<ItemRecord>,
    trash: bool,
    bite_at: Option<f64>,
    engaged_at: Option<f64>,
}

struct Lure {
    group: String,
    modifier: f64,
    hunger: i32,
    artificial: bool,
}

#[derive(Default)]
struct FishSizeRange {
    kg: f64,
    factor: f64,
    trophy_len: f64,
    trophy_kg: f64,
    predator: bool,
    baits: HashMap<String, f64>,
    min: f64,
    max: f64,
}

impl FishSizeRange {
    fn hand_suffix(&self, length: f64) -> &'static str {
        let span = self.max - self.min;
        if length <= (self.min + span * 0.3333).floor() {
            "Little"
        } else if length <= (self.min + span * 0.6666).floor() {
            "Medium"
        } else {
            "Big"
        }
    }
}

#[derive(Default)]
pub(super) struct Fishing {
    state: State,
    schools: Schools,
    active: HashMap<i16, Cast>,
    nets: BTreeMap<At, Net>,
    species: Vec<String>,
    tiers: [String; 4],
    size_ranges: HashMap<String, FishSizeRange>,
    models: HashSet<String>,
    lures: HashMap<String, Lure>,
    trash_items: Vec<String>,
    net_rewards: Vec<String>,
    baited_net_rewards: Vec<String>,
    splash: HashMap<i16, u64>,
}

impl Fishing {
    /// RecipeCodeOnCreate.cutFish uses the same translated tiers as the catch name.
    pub(super) fn roe_multiplier(&self, name: &str) -> f32 {
        let tier = |index: usize, fallback| {
            let label = &self.tiers[index];
            name.contains(if label.is_empty() { fallback } else { label.as_str() })
        };
        if tier(3, "Legendary") {
            0.15
        } else if tier(2, "Big") {
            0.10
        } else {
            0.05
        }
    }

    fn properties(data: &str) -> Self {
        let mut next = Self::default();
        let mut config = None;
        for line in data.lines() {
            if let Some((symbol, tail)) = line
                .trim()
                .strip_prefix("local ")
                .and_then(|line| line.split_once(" = Fishing.FishConfig:new(\""))
            {
                if let Some((name, _)) = tail.split_once('"') {
                    next.species.push(name.to_owned());
                    config = Some((symbol, name));
                    next.size_ranges.insert(
                        name.to_owned(),
                        FishSizeRange {
                            min: 10.0,
                            max: 10.0,
                            ..Default::default()
                        },
                    );
                }
            }
            if let Some((symbol, name)) = config {
                if let Some(setting) = line.trim().strip_prefix(symbol) {
                    let size = next.size_ranges.get_mut(name).unwrap();
                    size.setting(setting, &next.lures);
                    if let Some(max) = setting
                        .strip_prefix(":setMaxLength(")
                        .and_then(|value| value.split_once(')'))
                        .and_then(|(value, _)| value.trim().parse::<f64>().ok())
                    {
                        size.max = max.floor();
                    }
                    if let Some(min) = setting
                        .strip_prefix(".minLength =")
                        .and_then(|value| value.split_whitespace().next())
                        .and_then(|value| value.parse().ok())
                    {
                        size.min = min;
                    }
                }
            }
            if let Some((kind, rest)) = line
                .strip_prefix("Fishing.lure.")
                .and_then(|line| line.split_once("[\""))
            {
                let lure = rest.split_once('"').and_then(|(name, data)| {
                    let hunger = data
                        .split_once("amountOfFoodHunger = ")?
                        .1
                        .split_whitespace()
                        .next()?
                        .parse()
                        .ok()?;
                    Some((
                        name.to_owned(),
                        Lure {
                            group: kind.into(),
                            modifier: data.split_once("chanceModifier = ")?.1.split(',').next()?.trim().parse().ok()?,
                            hunger,
                            artificial: kind == "ArtificalLure",
                        },
                    ))
                });
                if let Some((name, lure)) = lure {
                    next.lures.insert(name, lure);
                }
            }
            if let Some((list, item)) = line
                .strip_prefix("table.insert(Fishing.")
                .and_then(|line| line.split_once(','))
            {
                let reward = item
                    .trim()
                    .strip_prefix('"')
                    .and_then(|item| item.split_once('"'))
                    .map(|(name, _)| name.to_owned());
                if let Some(reward) = reward {
                    match list {
                        "trashItems" => next.trash_items.push(reward),
                        "fishNet" => next.net_rewards.push(reward),
                        "fishNetWithBait" => next.baited_net_rewards.push(reward),
                        _ => {}
                    }
                }
            }
        }
        next
    }

    fn replace_properties(&mut self, next: Self) {
        self.species = next.species;
        self.trash_items = next.trash_items;
        self.size_ranges = next.size_ranges;
        self.net_rewards = next.net_rewards;
        self.baited_net_rewards = next.baited_net_rewards;
        self.lures = next.lures;
    }

    pub(super) fn stage_lua(media: &Path, properties: bool, zones: bool) -> io::Result<Self> {
        let mut next = if properties {
            let text = std::fs::read_to_string(media.join("lua/shared/Fishing/fishing_properties.lua"))?;
            let parsed = Self::properties(&text);
            if parsed.species.is_empty() || parsed.lures.is_empty() || parsed.net_rewards.is_empty()
                || parsed.trash_items.is_empty()
                || parsed.baited_net_rewards.is_empty() || parsed.size_ranges.values().any(|r|
                    !(r.max > r.min && r.max <= 10000. && r.min >= 0. && r.factor > 0. && r.kg > 0.)) {
                return Err(io::Error::other("invalid fishing properties"));
            }
            parsed
        } else {
            Self::default()
        };
        if zones {
            next.schools.load(media);
            if !next.schools.has_zones() {
                return Err(io::Error::other("no fishing zone definitions"));
            }
        }
        Ok(next)
    }

    pub(super) fn publish_lua(&mut self, next: Self) {
        if next.schools.has_zones() {
            self.schools.replace_zones(&next.schools);
        }
        if !next.species.is_empty() {
            self.replace_properties(next);
        }
    }

    fn hand_model(&self, name: &str, length: f64) -> Option<String> {
        let species = name.rsplit('.').next()?;
        if let Some(size) = self.size_ranges.get(name) {
            let suffix = size.hand_suffix(length);
            let model = format!("{species}_Hand_{suffix}");
            if self.models.contains(&model) {
                return Some(model);
            }
        }
        let unsuffixed = format!("{species}_Hand");
        if self.models.contains(&unsuffixed) {
            return Some(unsuffixed);
        }
        // The bait fish's installed StaticModel has the hand attachment itself.
        (name == "Base.BaitFish" && self.models.contains("LittleBaitFish"))
            .then(|| "LittleBaitFish".to_owned())
    }
}

#[derive(Clone, Debug, PartialEq)]
struct ItemRef(ContainerId, i32);

#[derive(Clone, Copy, Debug, PartialEq)]
struct NetRef {
    at: At,
    id: i32,
}

#[derive(Clone, Debug, PartialEq)]
enum Operation {
    Equip(ItemRef, ItemRef),
    AttachLure(ItemRef, ItemRef),
    RemoveLure(ItemRef),
    Pickup { rod: i32, fish: i32, deadline: Option<u64> },
    Place(At, String, ItemRef),
    Bait(NetRef, ItemRef),
    Check(NetRef),
    Remove(NetRef),
    Chum(At, ItemRef),
}

#[derive(Clone, Debug, PartialEq)]
pub(super) struct Job {
    operation: Operation,
    pub duration: i64,
}

impl Job {
    pub(super) fn start(&mut self, now: u64, adjusted: i64) -> u64 {
        let duration = adjusted.max(0) as u64;
        if let Operation::Pickup { deadline, .. } = &mut self.operation {
            *deadline = Some(now.saturating_add(duration));
            // PickupFishUpdate runs every 100 ms. Inventory changes at
            // 80% for a fish or 70% for trash, before the final Done.
            // Stock can lose the catch when the 20 ms override beats the
            // first event. Finish no later than Done to keep the item.
            let tenths = if self.duration == 267 * 20 { 8 } else { 7 };
            duration.saturating_mul(tenths).div_ceil(1000).saturating_mul(100).min(duration)
        } else {
            duration
        }
    }

    pub fn handles(kind: &str) -> bool {
        matches!(
            kind,
            "ISChangeFishingRodEquip"
                | "AIAttachLureAction"
                | "AIRemoveLureAction"
                | "ISPickupFishAction"
                | "ISPlaceFishingNetAction"
                | "ISAddBaitToFishNetAction"
                | "ISCheckFishingNetAction"
                | "ISRemoveFishingNetAction"
                | "AddChumToWaterAction"
        )
    }
}

fn net_key(at: At) -> Key {
    Key::Meta(format!("{NET}{}:{}:{}", at.0, at.1, at.2))
}

fn state_write(state: &State) -> Result<StoreWrite, &'static str> {
    Ok(StoreWrite::put(
        Key::Meta(STATE.to_owned()),
        serde_json::to_vec(&state).map_err(|_| "invalid fishing record")?,
    ))
}

fn spot(at: At) -> i64 {
    // FishSchoolManager.coordsToHash uses a signed Szudzik pairing.
    let fold = |axis: i32| {
        let number = i64::from(axis);
        if number < 0 {
            (-2 * number) - 1
        } else {
            2 * number
        }
    };
    let (x, y) = (fold(at.0), fold(at.1));
    let paired = if x >= y {
        x.wrapping_mul(x).wrapping_add(x).wrapping_add(y)
    } else {
        y.wrapping_mul(y).wrapping_add(x)
    } / 2;
    if (at.0 < 0) == (at.1 < 0) {
        paired
    } else {
        !paired
    }
}

fn packet(id: u8, state: u8, actor: i16, duration: i64, flags: u8) -> Vec<u8> {
    let mut body = vec![id, state];
    put_i16(&mut body, actor);
    if state == 2 {
        put_i64(&mut body, duration);
    }
    body.push(flags);
    body
}

fn put_pos(out: &mut Vec<u8>, at: At) {
    for position in [at.0, at.1, at.2] {
        put_f32(out, position as f32);
    }
}

fn lua_number(table: &LuaTable, key: &str) -> Option<f64> {
    table
        .0
        .iter()
        .find_map(|(name, value)| match (name, value) {
            (LuaValue::Str(name), LuaValue::Num(value)) if name == key => Some(*value),
            _ => None,
        })
}

fn set_lua_number(table: &mut LuaTable, key: &str, value: f64) {
    table
        .0
        .retain(|(name, _)| !matches!(name, LuaValue::Str(name) if name == key));
    table
        .0
        .push((LuaValue::Str(key.to_owned()), LuaValue::Num(value)));
}

impl Game {
    // Month-only worlds used July for fishing. Rebase absolute minutes once,
    // in the same transaction that installs the full world calendar.
    pub(super) fn rebase_fishing_clock(&self, start: super::health::WorldStart) -> io::Result<Option<StoreWrite>> {
        let Some(bytes) = self.inventory.store().try_meta(STATE)? else { return Ok(None) };
        let mut state: State = serde_json::from_slice(&bytes)?;
        let origin = if state.stock_calendar {
            Self::world_calendar_ms(self.world_age) / 60_000
        } else {
            12_370_020 + (self.world_age * 60.).floor() as i64
        };
        let shift = (Self::calendar_ms_from(self.world_age, start) / 60_000 - origin) as i32;
        for stamp in state.chum.values_mut().chain(state.chum_full_at.values_mut())
            .chain(state.schools.iter_mut().map(|school| &mut school.last_catch))
        {
            *stamp = stamp.saturating_add(shift);
        }
        state.stock_calendar = true;
        state_write(&state).map(Some).map_err(io::Error::other)
    }

    pub fn load_fishing(&mut self, media: Option<&Path>, seed: u64) -> io::Result<()> {
        let mut next: State = if let Some(bytes) = self.inventory.store().meta(STATE) {
            serde_json::from_slice(&bytes)?
        } else {
            State {
                fish_seed: (seed & 0xffff) as i32,
                trash_seed: ((seed >> 32) & 0xffff) as i32,
                ..State::default()
            }
        };
        if !next.stock_coordinate_keys {
            let convert = |key: i64| spot(((key >> 32) as i32, key as i32, 0));
            next.chum = next
                .chum
                .into_iter()
                .map(|(key, end)| (convert(key), end))
                .collect();
            next.stock_coordinate_keys = true;
        }
        if !next.stock_calendar {
            // Earlier saves stored chum expiry against 9 July 1993 07:00 UTC.
            const OLD_START_MINUTE: i32 = 12_370_020;
            let shift = (Self::world_calendar_ms(0.0) / 60_000) as i32 - OLD_START_MINUTE;
            for expiry in next.chum.values_mut() {
                *expiry = expiry.saturating_add(shift);
            }
            next.stock_calendar = true;
        }
        self.fishing.state = next;
        self.fishing.schools = Schools::default();
        for (key, bytes) in self.inventory.store().meta_entries(NET)? {
            let mut values = key
                .trim_start_matches(NET)
                .split(':')
                .filter_map(|coord| coord.parse().ok());
            if let (Some(x), Some(y), Some(z)) = (values.next(), values.next(), values.next()) {
                self.fishing
                    .nets
                    .insert((x, y, z), serde_json::from_slice(&bytes)?);
            }
        }
        if let Some(media) = media {
            self.fishing.schools.load(media);
            let labels = nec_game::language::read(media, "IG_UI.json").unwrap_or_default();
            self.fishing.tiers = ["Small","Medium","Big","Legendary"].map(|tier|
                labels.get(&format!("IGUI_Fish_{tier}")).cloned().unwrap_or_else(|| tier.to_owned()));
            for file in ["models_fish.txt", "models_food.txt"] {
                if let Ok(data) =
                    std::fs::read_to_string(media.join("scripts/generated").join(file))
                {
                    self.fishing.models.extend(data.lines().filter_map(|line| {
                        let model = line.trim_start().strip_prefix("model ")?;
                        Some(model.split_whitespace().next()?.to_owned())
                    }));
                }
            }
        }
        if let Some(data) = media.and_then(|media| {
            std::fs::read_to_string(media.join("lua/shared/Fishing/fishing_properties.lua")).ok()
        }) {
            self.fishing.replace_properties(Fishing::properties(&data));
        }
        Ok(())
    }

    pub(super) fn water_tile(&self, at: At) -> bool {
        at.2 == 0
            && self.site(at).is_some_and(|square| {
                self.map.as_ref().is_some_and(|map| {
                    square.sprites.iter().any(|&sprite| {
                        map.tiles()
                            .water_source(sprite)
                            .is_some_and(|source| source.infinite && !source.piped)
                    })
                })
            })
    }

    // FishingAction.isSquareValid checks the water flag at ground level,
    // including the corners of the search area. Keep the original bobber aim.
    fn fishing_water_near(&self, (x, y, _): At) -> bool {
        let Some(map) = self.map.as_ref() else { return false };
        for cx in (x - 2).div_euclid(8)..=(x + 2).div_euclid(8) {
            for cy in (y - 2).div_euclid(8)..=(y + 2).div_euclid(8) {
                let Some(chunk) = map.chunk(cx, cy) else { continue };
                if chunk.squares.iter().any(|sq| {
                    let sx = cx * 8 + i32::from(sq.x);
                    let sy = cy * 8 + i32::from(sq.y);
                    sq.z == 0 && sx.abs_diff(x) <= 2 && sy.abs_diff(y) <= 2
                        && self.fishing.schools.allowed(sx, sy)
                        && sq.sprites.iter().any(|&id| map.tiles().is_water_tile(id))
                }) {
                    return true;
                }
            }
        }
        false
    }

    fn within_cast_reach(&self, actor: i16, at: At, reach: f32) -> bool {
        self.positions.get(&actor).is_some_and(|&(x, y, _)| {
            (x - (at.0 as f32 + 0.5)).hypot(y - (at.1 as f32 + 0.5)) <= reach
        })
    }

    pub fn on_fishing_packet(&mut self, actor: i16, kind: PacketType, bytes: &[u8], ping: Option<i32>) {
        if !self.positions.contains_key(&actor) || self.dead.contains(&actor) {
            return;
        }
        match kind {
            PacketType::FishingAction => self.fishing_action(actor, bytes, ping),
            PacketType::StartFishSplash => {
                let mut r = Reader::new(bytes);
                let (Ok(x), Ok(y), Ok(vx), Ok(vy), Ok(())) =
                    (r.i32(), r.i32(), r.f32(), r.f32(), r.finish())
                else {
                    return;
                };
                let at = (x, y, 0);
                let now = self.now_ms();
                if ![-0.4..=0.4, -0.4..=0.4]
                    .into_iter()
                    .zip([vx, vy])
                    .all(|(bound, value)| bound.contains(&value))
                    || self
                        .fishing
                        .splash
                        .get(&actor)
                        .is_some_and(|last| now < *last + 300)
                    || !self
                        .fishing
                        .active
                        .get(&actor)
                        .is_some_and(|cast| cast.at.0.abs_diff(x) < 7 && cast.at.1.abs_diff(y) < 7)
                    || !self.water_tile(at)
                {
                    return;
                }
                self.fishing.splash.insert(actor, now);
                for player in self.m8_recipients(at, 48.0) {
                    if player != actor {
                        self.push(Target::Player(player), kind, bytes.to_vec());
                    }
                }
            }
            PacketType::ReceiveModData => {
                let mut r = Reader::new(bytes);
                let (Ok(x), Ok(y), Ok(z)) = (r.i32(), r.i32(), r.u8()) else {
                    return;
                };
                let at = (x, y, i32::from(z as i8));
                if self.near_site(actor, at, 16.0) {
                    if let Some(net) = self.fishing.nets.get(&at) {
                        self.push(Target::Player(actor), kind, net_mod_data(at, net, self.start));
                    }
                }
            }
            _ => {}
        }
    }

    pub(crate) fn send_fishing_data(&mut self, target: Target) {
        let state = &self.fishing.state;
        let time = self.fishing_minutes();
        let disabled: Vec<_> = self
            .fishing
            .schools
            .disabled
            .iter()
            .filter(|(_, expiry)| **expiry >= time)
            .collect();
        let mut out = Vec::new();
        put_i32(&mut out, state.fish_seed);
        put_i32(&mut out, state.trash_seed);
        put_i32(&mut out, disabled.len() as i32);
        for (key, _) in disabled {
            put_i64(&mut out, *key);
        }
        let chum: Vec<_> = state
            .chum
            .iter()
            .filter(|(_, expires)| **expires >= time)
            .collect();
        put_i32(&mut out, chum.len() as i32);
        for (key, expires) in chum {
            put_i64(&mut out, *key);
            put_i32(
                &mut out,
                state
                    .chum_full_at
                    .get(key)
                    .copied()
                    .unwrap_or((*expires).min(time)),
            );
        }
        self.push(target, PacketType::FishingData, out);
    }

    pub(crate) fn fishing_net_square_data(
        &self,
        wx: i32,
        wy: i32,
    ) -> Vec<nec_proto::chunk::SquareModData> {
        let min_x = wx * 8;
        let min_y = wy * 8;
        self.fishing
            .nets
            .range((min_x, i32::MIN, i32::MIN)..(min_x + 8, i32::MIN, i32::MIN))
            .filter(|((_, y, _), _)| (min_y..min_y + 8).contains(y))
            .map(|(&(x, y, z), net)| {
                let mut body = Vec::new();
                table::write_save(&net_fields(net, self.start), &mut body);
                (((x - min_x) as u8, (y - min_y) as u8, z), body)
            })
            .collect()
    }

    fn fishing_minutes(&self) -> i32 {
        (self.calendar_ms(self.world_age) / 60_000) as i32
    }

    fn fishing_action(&mut self, actor: i16, bytes: &[u8], ping: Option<i32>) {
        let mut r = Reader::new(bytes);
        let (Ok(id), Ok(state), Ok(slot)) = (r.u8(), r.u8(), r.i16()) else {
            return;
        };
        if self.slots.get(&actor).copied() != Some(slot) {
            return;
        }
        // Stock repeats its accepted action header when updating the bobber.
        if state == 2 && r.i64().is_err() {
            return;
        }
        let Ok(flags) = r.u8() else { return };
        if state == 1 && flags == CAST {
            let position = (|| {
                let rod = r.i32().ok()?;
                let at = position_square([r.f32().ok()?, r.f32().ok()?, r.f32().ok()?])?;
                r.finish().ok()?;
                Some((rod, at))
            })();
            let accepted = position.is_some_and(|(rod, at)| {
                let reach = 19.0 + (ping.unwrap_or_default().max(0) as f32 * 0.006).min(3.0);
                if !self.within_cast_reach(actor, at, reach)
                    || !self.fishing_water_near(at)
                    || !self.house_interaction_allowed(actor, at.0, at.1)
                    || self.fishing.active.contains_key(&actor)
                    || self.fishing.species.is_empty()
                    || self.fishing.trash_items.is_empty()
                {
                    return false;
                }
                let Some(item) = self.held_fishing_rod(actor, rod) else { return false };
                // Bobber caches its lure for the lifetime of this cast.
                let lure = item.mod_data().and_then(|d| d.get_str("fishing_Lure").map(str::to_owned));
                let age = self.world_age;
                // FishingRod.cast waits 85 multiplier units, Bobber.new another 100.
                let accelerated_at = self.player_fishing_cheat(actor)
                    .then(|| age + self.fishing_hours(85.0 + 100.0));
                let weather = if self.precipitation() > 0.05 {
                    0.8
                } else {
                    1.0
                };
                let chum = if self
                    .fishing
                    .state
                    .chum
                    .get(&spot(at))
                    .is_some_and(|end| *end > self.fishing_minutes())
                {
                    0.6
                } else {
                    1.0
                };
                self.fishing.active.insert(
                    actor,
                    Cast {
                        id,
                        rod,
                        at,
                        reach,
                        catch_at: age + 0.05 * weather * chum,
                        accelerated_at,
                        lure,
                        expires: age + 0.8,
                        offer: None,
                        trash: false,
                        bite_at: None,
                        engaged_at: None,
                    },
                );
                true
            });
            if !accepted {
                self.push(
                    Target::Player(actor),
                    PacketType::FishingAction,
                    packet(id, 0, actor, 0, STOP),
                );
                return;
            }
            let (rod, at) = position.unwrap();
            // 42.23 replies to the angler only. Other players see FishingState.
            let mut body = packet(id, 2, actor, CAST_DURATION, CAST);
            put_i32(&mut body, rod);
            put_pos(&mut body, at);
            self.push(Target::Player(actor), PacketType::FishingAction, body);
        } else if state == 0 && matches!(flags, 0 | STOP) && r.finish().is_ok() {
            self.cancel_fishing_cast(actor, id);
        } else if matches!(state, 0..=2) && matches!(flags, PARAMS | CAST_PARAMS) {
            let cast_ref = if flags & CAST != 0 {
                let (Ok(rod), Ok(x), Ok(y), Ok(z)) = (r.i32(), r.f32(), r.f32(), r.f32()) else {
                    return;
                };
                let Some(at) = position_square([x, y, z]) else {
                    return;
                };
                Some((rod, at))
            } else {
                None
            };
            let (Ok(value @ 0..=1), Ok(())) = (r.i32(), r.finish()) else {
                return;
            };
            let nibble_window = self.fishing_hours(360.0);
            if let Some(cast) = self.fishing.active.get_mut(&actor).filter(|cast| {
                cast.id == id
                    && cast.offer.is_some()
                    && (cast.engaged_at.is_some()
                        || cast.bite_at.is_some_and(|t| self.world_age < t + nibble_window))
                    && cast_ref.is_none_or(|(rod, at)| (rod, at) == (cast.rod, cast.at))
            }) {
                if value == 1 {
                    cast.engaged_at.get_or_insert(self.world_age);
                } else {
                    cast.engaged_at = None;
                }
            }
        }
    }

    fn held_fishing_rod(&mut self, actor: i16, rod: i32) -> Option<ItemRecord> {
        let hands = self.hands.get(&actor)?;
        if hands.0 != rod && hands.1 != rod {
            return None;
        }
        let item =
            self.own_inventory_item(actor, &ContainerId::PlayerInventory { player: actor }, rod)?;
        let info = self.inventory.catalog().info(item.registry_id())?;
        let data = item.mod_data()?;
        if !matches!(
            info.full_type.as_str(),
            "Base.FishingRod" | "Base.CraftedFishingRod"
        ) || item.condition() == Some(0)
            || data.get_str("fishing_LineType").is_none()
            || data.get_str("fishing_HookType").is_none()
            || lua_number(&data, "fishing_LineCondition").unwrap_or(1.0) <= 0.0
        {
            return None;
        }
        Some(item)
    }

    pub(super) fn stop_fishing(&mut self, actor: i16) {
        let Some(cast) = self.fishing.active.remove(&actor) else {
            return;
        };
        let body = packet(cast.id, 0, actor, 0, STOP);
        self.push(Target::Player(actor), PacketType::FishingAction, body);
    }

    pub(super) fn cancel_fishing_cast(&mut self, actor: i16, id: u8) {
        if self
            .fishing
            .active
            .get(&actor)
            .is_some_and(|cast| cast.id == id)
        {
            // The client has already removed this action via packet 121.
            self.fishing.active.remove(&actor);
        }
    }

    fn publish_lure_consumed(&mut self, actor: i16, rod: i32) {
        let command = Command {
            slot: 0,
            module: "fishing".into(),
            verb: "consumeLure".into(),
            args: vec![
                field("playerOnlineId", Value::Number(f64::from(actor))),
                field("rodId", Value::Number(f64::from(rod))),
            ],
        };
        self.push(Target::Player(actor), PacketType::ClientCommand, command.encode_server());
    }

    pub(super) fn on_rod_command(&mut self, actor: i16, command: &Command) {
        let bag = ContainerId::PlayerInventory { player: actor };
        if command.verb == "brokeRodLine" {
            // The client may have cancelled the cast before reporting the broken line.
            let Some(id) = command.integer("itemID") else { return };
            if self.hands.get(&actor).is_none_or(|hands| hands.0 != id)
                || self.fishing.active.get(&actor).is_some_and(|cast| cast.rod != id) {
                return;
            }
            let Some(rod) = self.own_inventory_item(actor, &bag, id) else { return };
            let Some(info) = self.inventory.catalog().info(rod.registry_id()) else { return };
            let replacement = match info.full_type.as_str() {
                "Base.FishingRod" => "Base.FishingRodBreak",
                "Base.CraftedFishingRod" => "Base.WoodenStick",
                _ => return,
            };
            let Ok(add) = self.fishing_reward(actor, replacement) else { return };
            let next = add.insert.as_ref().unwrap().id();
            let hands = (next, next);
            let Some(write) = self.bodies.get(&actor)
                .and_then(|body| self.profile_write_with_hands(actor, body, hands)) else { return };
            let edits = vec![add, ItemEdit { container: bag, remove: Some(id), insert: None }];
            if self.inventory.apply_item_edits(&edits, vec![write]).is_ok() {
                self.stop_fishing(actor);
                self.publish_item_edits(actor, edits);
                self.publish_edited_hands(actor, hands);
            }
        } else if command.verb == "missFish" {
            let Some(cast) = self.fishing.active.get(&actor).filter(|c| c.offer.is_some()) else { return };
            let id = cast.rod;
            let Some(rod) = self.held_fishing_rod(actor, id) else { return };
            let mut data = rod.mod_data().unwrap_or_default();
            data.0.retain(|(key, _)| !matches!(key, LuaValue::Str(s) if s == "fishing_Lure"));
            let Some(item) = rod.with_mod_data(&data) else { return };
            let edits = vec![ItemEdit { container: bag, remove: Some(id), insert: Some(item) }];
            if self.inventory.apply_item_edits(&edits, vec![]).is_ok() {
                self.stop_fishing(actor);
                self.publish_lure_consumed(actor, id);
            }
        }
    }

    fn fishing_level(&self, actor: i16) -> usize {
        self.bodies.get(&actor).map_or(0, |body|
            nec_proto::health::perk_level(body.condition.fishing_xp, false) as usize)
    }

    // GameTime.Update advances world hours by multiplier / (120 * minutes per day).
    fn fishing_hours(&self, units: f64) -> f64 {
        units / (120.0 * self.sandbox.minutes_per_day())
    }

    fn near_fishing_shore(&self, at: At) -> bool {
        (-7..=7).any(|x| (-7..=7).any(|y| !self.water_tile((at.0 + x, at.1 + y, 0))))
    }

    fn expire_nibble(&mut self, actor: i16, cast: &Cast, rod: ItemRecord) {
        if !cast.trash {
            let mut data = rod.mod_data().unwrap_or_default();
            if data.get_str("fishing_Lure").is_some() {
                data.0.retain(|(key, _)| !matches!(key, LuaValue::Str(s) if s == "fishing_Lure"));
                let Some(item) = rod.with_mod_data(&data) else { return };
                let edit = ItemEdit {
                    container: ContainerId::PlayerInventory { player: actor },
                    remove: Some(cast.rod),
                    insert: Some(item),
                };
                // Failed edits retry next tick. Never grant a pickup after the deadline.
                if self.inventory.apply_item_edits(&[edit], vec![]).is_err() {
                    return;
                }
                self.publish_lure_consumed(actor, cast.rod);
            }
        }
        let accelerated_at = self.player_fishing_cheat(actor).then(|| {
            let shore = if self.near_fishing_shore(cast.at) { 2.0 } else { 1.0 };
            let close = self.positions.get(&actor).is_some_and(|&(x, y, _)| {
                (x - cast.at.0 as f32).hypot(y - cast.at.1 as f32) < 3.0
            });
            self.world_age + self.fishing_hours(60.0 * shore * if close { 3.0 } else { 1.0 })
        });
        let active = self.fishing.active.get_mut(&actor).expect("active cast");
        active.offer = None;
        active.catch_at = self.world_age + 0.05;
        active.accelerated_at = accelerated_at;
        let mut body = packet(cast.id, 2, actor, CAST_DURATION, FISH);
        body.push(0);
        self.push(Target::Player(actor), PacketType::FishingAction, body);
    }

    pub(super) fn tick_fishing(&mut self) {
        self.tick_fishing_schools();
        let age = self.world_age;
        let minute = self.fishing_minutes();
        let actors: Vec<_> = self.fishing.active.keys().copied().collect();
        for actor in actors {
            let rod_id = self.fishing.active[&actor].rod;
            let Some(rod) = self.held_fishing_rod(actor, rod_id) else {
                self.stop_fishing(actor);
                continue;
            };
            let cast = &self.fishing.active[&actor];
            if self.dead.contains(&actor)
                || !self.within_cast_reach(actor, cast.at, cast.reach)
                || age > cast.expires
            {
                self.stop_fishing(actor);
                continue;
            }
            if cast.offer.is_some() {
                if cast.engaged_at.is_none()
                    && cast.bite_at.is_some_and(|t| age >= t + self.fishing_hours(360.0))
                {
                    self.expire_nibble(actor, &cast.clone(), rod);
                }
                continue;
            }
            // A revoked power cannot advance an outstanding ordinary deadline.
            let due = cast.accelerated_at.filter(|_| self.player_fishing_cheat(actor))
                .unwrap_or(cast.catch_at);
            if age < due {
                continue;
            }
            let cast = cast.clone();
            let hash = (self.fishing.state.fish_seed as u64 ^ spot(cast.at) as u64 ^ age.to_bits())
                .rotate_left(19);
            let level = self.fishing_level(actor);
            let mut rng = Rng::new(hash);
            let available = self.fishing.schools.fish_at(&self.fishing.state, cast.at, minute);
            let species = if available == 0 || hash % 11 == 0 {
                None
            } else {
                let lure = cast.lure.as_deref().unwrap_or("");
                self.fishing.select_species(lure, level, cast.engaged_at.is_some(), &mut rng)
            };
            let trash = species.is_none();
            // The installed 42.23 pool still lists WaterBottleEmpty, a model
            // without an item script. Roll uniformly among resolvable items.
            let catalog = self.inventory.catalog();
            let name = species.or_else(|| {
                let mut pool = self.fishing.trash_items.iter()
                    .filter(|item| catalog.lookup(item).is_some());
                let count = pool.clone().count();
                if count == 0 { return None }
                pool.nth(rng.below(count as u32) as usize).map(String::as_str)
            });
            let Some((name, registry)) = name.and_then(|n| catalog.lookup(n).map(|id| (n, id))) else {
                if let Some(cast) = self.fishing.active.get_mut(&actor) {
                    cast.catch_at = age + 0.01;
                    cast.accelerated_at = None;
                }
                continue;
            };
            let id = self.inventory.allocate_container_id();
            let Some(mut fish) = self.inventory.build_item(registry, id) else {
                continue;
            };
            let mut length = 1.0;
            if !trash {
                let near_shore = self.near_fishing_shore(cast.at);
                let Some(sized) = self.fishing.size_item(self.inventory.catalog(), name, &fish,
                    Some((level, near_shore)), &mut rng) else { continue };
                (fish, length) = sized;
                let mut info = fish.mod_data().unwrap_or_default();
                set_lua_number(&mut info, "fishing_FishSize", length);
                if let Some(model) = self.fishing.hand_model(name, length) {
                    info.insert_str("fishing_FishHandItem", &model);
                }
                if let Some(new) = fish.with_mod_data(&info) {
                    fish = new;
                }
            }
            let current = self
                .fishing
                .active
                .get_mut(&actor)
                .expect("active fishing cast");
            current.offer = Some(fish.clone());
            current.trash = trash;
            current.bite_at = Some(age);
            let fields = vec![
                field("timer", Value::Number(0.0)),
                field("splashTimer", Value::Number(0.0)),
                field("isTrash", Value::Bool(trash)),
                field("fishSize", Value::Number(length / 20.0)),
                field("fishSizeLen", Value::Number(length)),
                field("dx", Value::Number(0.0)),
                field("dy", Value::Number(0.0)),
            ];
            let first = cast.bite_at.is_none();
            let mut body = packet(cast.id, 2, actor, CAST_DURATION, if first { CAST | FISH } else { FISH });
            if first {
                put_i32(&mut body, cast.rod);
                put_pos(&mut body, cast.at);
            }
            body.push(1);
            table::write_save(&fields, &mut body);
            put_i32(&mut body, fish.as_bytes().len() as i32);
            body.extend_from_slice(fish.as_bytes());
            self.push(Target::Player(actor), PacketType::FishingAction, body);
        }
    }

    pub(super) fn prepare_fishing_action(
        &mut self,
        actor: i16,
        request: &TimedRequest,
    ) -> Result<Job, &'static str> {
        let args =
            timed_action::arguments(&request.arguments).map_err(|_| "invalid fishing arguments")?;
        let named = |name| Argument::named(&args, name);
        let item = |key| -> Option<ItemRef> {
            let Argument::Item(container, id) = named(key)? else {
                return None;
            };
            let mut container = container.clone();
            self.resolve_container_player(actor, &mut container);
            Some(ItemRef(container, *id))
        };
        let fishing_site = || {
            named("square")
                .and_then(argument_square)
                .ok_or("water square missing")
        };
        let net = |key| {
            let Some(Argument::Object(object)) = named(key) else {
                return Err("net object missing");
            };
            self.fishing_net_ref(*object)
                .ok_or("net reference is stale")
        };
        let (operation, units) = match request.kind.as_str() {
            "ISChangeFishingRodEquip" => (
                Operation::Equip(
                    item("rod").ok_or("fishing rod missing")?,
                    item("item").ok_or("rod gear missing")?,
                ),
                160,
            ),
            "AIAttachLureAction" => (
                Operation::AttachLure(
                    item("rod").ok_or("fishing rod missing")?,
                    item("lure").ok_or("lure missing")?,
                ),
                160,
            ),
            "AIRemoveLureAction" => (
                Operation::RemoveLure(item("rod").ok_or("fishing rod missing")?),
                160,
            ),
            "ISPickupFishAction" => {
                let cast = self.fishing.active.get(&actor).ok_or("no active cast")?;
                let fish = cast.offer.as_ref().ok_or("no fish on line")?;
                // The native constructor passes null; the server resolves the reserved catch.
                let catch = match (named("fish"), named("item")) {
                    (Some(Argument::Null), None) => true,
                    (Some(Argument::Item(_, id)), None) | (None, Some(Argument::Item(_, id))) => {
                        *id == fish.id()
                    }
                    _ => false,
                };
                if item("rod").is_none_or(|rod| {
                    rod.1 != cast.rod || rod.0 != ContainerId::PlayerInventory { player: actor }
                }) || !catch
                    || cast.engaged_at.is_none()
                {
                    return Err("no eligible fish pickup");
                }
                (
                    Operation::Pickup {
                        rod: cast.rod,
                        fish: fish.id(),
                        deadline: None,
                    },
                    if fish.mod_data().is_some_and(|data| data.get_str("fishing_FishHandItem").is_some())
                    {
                        267
                    } else {
                        187
                    },
                )
            }
            "ISPlaceFishingNetAction" => {
                let Some(Argument::Text(sprite)) = named("sprite") else {
                    return Err("net sprite missing");
                };
                (
                    Operation::Place(
                        fishing_site()?,
                        sprite.clone(),
                        item("item").ok_or("net item missing")?,
                    ),
                    150,
                )
            }
            "ISAddBaitToFishNetAction" => (
                Operation::Bait(net("fishNet")?, item("bait").ok_or("net bait missing")?),
                200,
            ),
            "ISCheckFishingNetAction" => {
                let reference = net("trap")?;
                let hours =
                    (self.world_age - self.fishing.nets[&reference.at].updated).floor() as i64;
                (
                    Operation::Check(reference),
                    if hours > 11 {
                        150
                    } else {
                        (hours * 13).clamp(1, 143)
                    },
                )
            }
            "ISRemoveFishingNetAction" => (Operation::Remove(net("trap")?), 150),
            "AddChumToWaterAction" => (
                Operation::Chum(fishing_site()?, item("chum").ok_or("chum item missing")?),
                200,
            ),
            _ => return Err("unknown fishing action"),
        };
        Ok(Job {
            operation,
            duration: units * 20,
        })
    }

    pub(super) fn finish_fishing_action(
        &mut self,
        actor: i16,
        job: Job,
    ) -> Result<(), &'static str> {
        let mut edits = Vec::new();
        if self.dead.contains(&actor) {
            return Err("actor is dead");
        }
        match job.operation {
            Operation::Equip(rod, gear) => {
                if self.fishing.active.contains_key(&actor) {
                    return Err("fishing gear is in use");
                }
                let record = self
                    .own_inventory_item(actor, &rod.0, rod.1)
                    .ok_or("rod is no longer owned")?;
                let item = self
                    .own_inventory_item(actor, &gear.0, gear.1)
                    .ok_or("gear is no longer owned")?;
                let info = self
                    .inventory
                    .catalog()
                    .info(record.registry_id())
                    .ok_or("unknown rod")?;
                if !matches!(
                    info.full_type.as_str(),
                    "Base.FishingRod" | "Base.CraftedFishingRod"
                ) {
                    return Err("item is not a fishing rod");
                }
                let gear_type = self
                    .inventory
                    .catalog()
                    .info(item.registry_id())
                    .ok_or("unknown gear")?
                    .full_type
                    .clone();
                let mut table = record.mod_data().unwrap_or_default();
                let mut remainder = None;
                if matches!(
                    gear_type.as_str(),
                    "Base.FishingLine" | "Base.Twine" | "Base.PremiumFishingLine"
                ) {
                    table.insert_str("fishing_LineType", &gear_type);
                    set_lua_number(&mut table, "fishing_LineCondition", 1.0);
                    let uses = item.base_fields().and_then(|base| base.uses).unwrap_or(1);
                    if uses > 1 {
                        remainder = self.inventory.catalog().with_item_uses(&item, uses - 1);
                    }
                } else if matches!(
                    gear_type.as_str(),
                    "Base.Paperclip"
                        | "Base.Nails"
                        | "Base.FishingHook"
                        | "Base.FishingHook_Forged"
                        | "Base.FishingHook_Bone"
                ) {
                    table.insert_str("fishing_HookType", &gear_type);
                } else {
                    return Err("item is not compatible fishing gear");
                }
                let next = record
                    .with_mod_data(&table)
                    .ok_or("invalid fishing equipment mod data")?;
                edits.push(ItemEdit {
                    container: rod.0,
                    remove: Some(rod.1),
                    insert: Some(next),
                });
                edits.push(ItemEdit {
                    container: gear.0,
                    remove: Some(gear.1),
                    insert: remainder,
                });
                self.inventory
                    .apply_item_edits(&edits, Vec::new())
                    .map_err(|_| "fishing gear commit failed")?;
                // Replacing an equipped inventory item clears the client's hands.
                // Stock updates the same rod object's fields after fitting gear.
                let mut packet = edits.remove(0).container.encode();
                put_i32(&mut packet, rod.1);
                table.write(&mut packet);
                self.push(Target::Player(actor), PacketType::SyncItemModData, packet);
            }
            Operation::AttachLure(rod, lure) => {
                return self.change_rod_lure(actor, rod, Some(lure))
            }
            Operation::RemoveLure(rod) => return self.change_rod_lure(actor, rod, None),
            Operation::Pickup { .. } => return Err("pickup uses its own animation event"),
            Operation::Place(at, sprite, item) => {
                self.check_net_site(actor, at)?;
                if self.fishing.nets.contains_key(&at)
                    || !matches!(
                        sprite.as_str(),
                        "constructedobjects_01_14" | "constructedobjects_01_15"
                    )
                {
                    return Err("fishing net cannot be placed here");
                }
                let record = self
                    .own_inventory_item(actor, &item.0, item.1)
                    .ok_or("fishing net item is missing")?;
                if self.inventory.catalog().lookup("Base.FishingNet") != Some(record.registry_id())
                {
                    return Err("item is not a fishing net");
                }
                let sprite = self
                    .map
                    .as_ref()
                    .and_then(|map| map.tiles().sprite_id(&sprite))
                    .ok_or("net sprite missing")?;
                let net = Net {
                    id: self.next_object_id().ok_or("net identity exhausted")?,
                    sprite,
                    updated: self.world_age,
                    bait: 0.0,
                };
                edits.push(ItemEdit {
                    container: item.0,
                    remove: Some(item.1),
                    insert: None,
                });
                self.apply_net(at, Some(net), &edits, Vec::new())?;
            }
            Operation::Bait(reference, item) => {
                let mut net = self.current_fishing_net(actor, reference)?;
                let record = self
                    .own_inventory_item(actor, &item.0, item.1)
                    .ok_or("fishing bait is missing")?;
                let food = record.food().ok_or("bait is not stock food")?;
                let value = (-food.hunger_change.unwrap_or(0.0) * 100.0).clamp(0.0, 200.0);
                if value <= 0.0 {
                    return Err("item provides no bait");
                }
                net.bait = value;
                edits.push(ItemEdit {
                    container: item.0,
                    remove: Some(item.1),
                    insert: None,
                });
                self.apply_net(reference.at, Some(net), &edits, Vec::new())?;
            }
            Operation::Check(reference) => {
                let at = reference.at;
                let mut net = self.current_fishing_net(actor, reference)?;
                let hours = self.world_age - net.updated;
                if hours < 1.0 {
                    return Err("net was just checked");
                }
                let mut rng = Rng::new(
                    spot(at) as u64
                        ^ net.updated.to_bits()
                        ^ u64::from(self.fishing.state.fish_seed as u32),
                );
                if hours.floor() > 15.0 && rng.below(5) == 0 {
                    edits.push(self.fishing_reward(actor, "Base.BrokenFishingNet")?);
                    let (body, write) = self.fishing_xp(actor, 1.0)?;
                    self.apply_net(at, None, &edits, vec![write])?;
                    self.publish_fishing_xp(actor, body);
                } else {
                    let bait = net.bait;
                    let bait_chance = (4.0 + (200.0 - bait) / 25.0).max(1.0) as u32;
                    let mut rewards = Vec::new();
                    for _ in 0..hours.min(20.0) as usize {
                        if rng.below(8) == 0 {
                            let options = &self.fishing.net_rewards;
                            if let Some(reward) =
                                options.get(rng.below(options.len() as u32) as usize)
                            {
                                rewards.push((reward.clone(), false));
                            }
                        }
                        if bait > 0.0 && rng.below(bait_chance) == 0 {
                            let options = &self.fishing.baited_net_rewards;
                            if let Some(reward) =
                                options.get(rng.below(options.len() as u32) as usize)
                            {
                                rewards.push((reward.clone(), true));
                            }
                        }
                    }
                    let xp = if rewards.is_empty() { 1.0 } else { 2.0 };
                    for (reward, baited) in rewards {
                        let mut edit = self.fishing_reward(actor, &reward)?;
                        if baited && self.fishing.size_ranges.contains_key(&reward) {
                            let item = edit.insert.as_ref().unwrap();
                            let (sized, _) = self.fishing.size_item(self.inventory.catalog(), &reward,
                                item, None, &mut rng).ok_or("invalid net fish")?;
                            edit.insert = Some(sized);
                        }
                        edits.push(edit);
                    }
                    net.bait = (bait - hours as f32 * 10.0).max(0.0);
                    net.updated = self.world_age;
                    let (body, write) = self.fishing_xp(actor, xp)?;
                    self.apply_net(at, Some(net), &edits, vec![write])?;
                    self.publish_fishing_xp(actor, body);
                }
            }
            Operation::Remove(reference) => {
                self.current_fishing_net(actor, reference)?;
                edits.push(self.fishing_reward(actor, "Base.FishingNet")?);
                self.apply_net(reference.at, None, &edits, Vec::new())?;
            }
            Operation::Chum(at, item) => return self.add_fishing_chum(actor, at, item),
        }
        self.publish_item_edits(actor, edits);
        Ok(())
    }

    pub(super) fn advance_fishing_pickup(
        &mut self, actor: i16, job: &mut Job, now: u64,
    ) -> Option<Result<Option<u64>, Reject>> {
        let Operation::Pickup { rod, fish, deadline } = &mut job.operation else { return None };
        let Some(end) = *deadline else { return Some(Ok(None)) };
        Some(self.commit_catch(actor, *rod, *fish, false).map(|()| {
            // The remaining animation is presentation only. Cancellation
            // or a newer cast must never create a second ground copy.
            *deadline = None;
            end.checked_sub(now).filter(|&remaining| remaining > 0)
        }))
    }

    pub(super) fn cancel_fishing_pickup(&mut self, actor: i16, job: Job) {
        if let Operation::Pickup { rod, fish, deadline: Some(_) } = job.operation {
            let _ = self.commit_catch(actor, rod, fish, true);
        }
    }

    fn commit_catch(&mut self, actor: i16, rod: i32, fish: i32, drop: bool) -> Result<(), Reject> {
        if self.dead.contains(&actor) {
            return Err(Reject::Unsupported("actor is dead"));
        }
        let mut edits = Vec::new();
        let cast = self
            .fishing
            .active
            .get(&actor)
            .cloned()
            .ok_or(Reject::Unsupported("cast is gone"))?;
        let record = cast.offer.ok_or(Reject::Unsupported("catch is gone"))?;
        let xp = record
            .mod_data()
            .and_then(|data| lua_number(&data, "fishing_FishSize"))
            .map_or(1.0, |size| (2.0 * size) as f32);
        let minute = self.fishing_minutes();
        let real_fish = !cast.trash;
        if real_fish
            && self
                .fishing
                .schools
                .fish_at(&self.fishing.state, cast.at, minute)
                <= 0
        {
            return Err(Reject::Unsupported("school was depleted before the catch finished"));
        }
        if cast.rod != rod
            || record.id() != fish
            || cast.engaged_at.is_none()
            || !self.within_cast_reach(actor, cast.at, cast.reach)
        {
            return Err(Reject::Unsupported("catch no longer valid"));
        }
        let item = self
            .held_fishing_rod(actor, rod)
            .ok_or(Reject::Unsupported("the fishing rod is unavailable"))?;
        let mut data = item.mod_data().ok_or(Reject::Unsupported("missing rod gear"))?;
        // FishingRod.damageLine handles wear under tension. Trash never consumes bait.
        let level = self.fishing_level(actor) as u32;
        let mut rng = Rng::new(fish as u64 ^ cast.catch_at.to_bits());
        let consumed = real_fish && data.get_str("fishing_Lure").is_some_and(|lure| {
            if self.fishing.lures.get(lure).is_some_and(|lure| lure.artificial) {
                rng.below(30 * (level + 1)) == 0
            } else {
                rng.below(20) > level
            }
        });
        if consumed {
            data.0.retain(
                |(key, _)| !matches!(key, LuaValue::Str(text) if text == "fishing_Lure"),
            );
        }
        let updated = item.with_mod_data(&data).ok_or(Reject::Unsupported("invalid rod mod data"))?;
        let container = ContainerId::PlayerInventory { player: actor };
        edits.push(ItemEdit {
            container: container.clone(),
            remove: Some(rod),
            insert: Some(updated),
        });
        let ground = if drop {
            let at = self
                .positions
                .get(&actor)
                .and_then(|&(x, y, z)| position_square([x, y, z]))
                .filter(|&at| self.house_interaction_allowed(actor, at.0, at.1))
                .ok_or(Reject::Unsupported("catch cannot be dropped here"))?;
            let floor = ContainerId::Floor {
                x: at.0,
                y: at.1,
                z: at.2 as i8,
                squares: Vec::new(),
            };
            let base = self
                .inventory
                .ground_objects(at.0, at.1, at.2)
                .ok_or(Reject::Unsupported("no floor for catch"))?;
            let count = self
                .inventory
                .items_in(&floor)?
                .len();
            let payload = super::ground_add_packet(
                self.inventory.world_hours(),
                at.0,
                at.1,
                at.2,
                (base + count) as i32,
                (0.5, 0.5, 0.0),
                record.clone(),
            );
            edits.push(ItemEdit {
                container: floor,
                remove: None,
                insert: Some(record),
            });
            Some((at, payload))
        } else {
            edits.push(ItemEdit {
                container,
                remove: None,
                insert: Some(record),
            });
            None
        };
        let mut state = self.fishing.state.clone();
        let school = real_fish.then(|| Schools::catch(&mut state, cast.at, minute));
        let (body, write) = self.fishing_xp(actor, xp).map_err(Reject::Unsupported)?;
        self.inventory
            .apply_item_edits(&edits, vec![state_write(&state).map_err(Reject::Unsupported)?, write])?;
        // Keep the live rod instance. Only the server inventory needs
        // the saved item replacement. The stock command clears its bait.
        edits.remove(0);
        if consumed {
            self.publish_lure_consumed(actor, rod);
        }
        self.fishing.state = state;
        if let Some(index) = school {
            self.fishing
                .schools
                .cache_catch(self.fishing.state.fish_seed, index, cast.at);
            self.publish_fishing_school(index);
        }
        self.publish_fishing_xp(actor, body);
        self.fishing.active.remove(&actor);
        if let Some((at, body)) = ground {
            // Floor changes use the live world-object stream, not an inventory add.
            edits.pop();
            self.announce_m8_square(at, PacketType::AddItemToMap, body);
        }
        self.publish_item_edits(actor, edits);
        Ok(())
    }

    fn add_fishing_chum(&mut self, actor: i16, at: At, item: ItemRef) -> Result<(), &'static str> {
        self.check_net_site(actor, at)?;
        let record = self
            .own_inventory_item(actor, &item.0, item.1)
            .ok_or("chum item no longer owned")?;
        if self.inventory.catalog().lookup("Base.Chum") != Some(record.registry_id()) {
            return Err("item is not stock fishing chum");
        }
        let food = record.food().ok_or("chum is not stock food")?;
        let force = (-400.0 * food.hunger_change.unwrap_or(0.0)).clamp(0.0, 400.0) as i32;
        let edits = vec![ItemEdit {
            container: item.0,
            remove: Some(item.1),
            insert: None,
        }];
        let mut state = self.fishing.state.clone();
        let time = self.fishing_minutes();
        state.chum.retain(|_, expire| *expire > time);
        state
            .chum_full_at
            .retain(|key, _| state.chum.contains_key(key));
        if force > 0 {
            state
                .chum
                .insert(spot(at), time.saturating_add(100 + force));
            state
                .chum_full_at
                .insert(spot(at), time.saturating_add(100));
        }
        self.inventory
            .apply_item_edits(&edits, vec![state_write(&state)?])
            .map_err(|_| "chum transaction failed")?;
        self.fishing.state = state;
        self.publish_item_edits(actor, edits);
        if force > 0 {
            let args = vec![
                field("x", Value::Number(f64::from(at.0))),
                field("y", Value::Number(f64::from(at.1))),
                field("force", Value::Number(f64::from(force))),
            ];
            self.push(
                Target::Player(actor),
                PacketType::ClientCommand,
                Command {
                    slot: 0,
                    module: "fishing".into(),
                    verb: "addChumToWater".into(),
                    args,
                }
                .encode_server(),
            );
            self.send_fishing_data(Target::Near);
        }
        Ok(())
    }

    fn change_rod_lure(
        &mut self,
        actor: i16,
        rod: ItemRef,
        lure: Option<ItemRef>,
    ) -> Result<(), &'static str> {
        if self.fishing.active.contains_key(&actor) {
            return Err("fishing gear is in use");
        }
        let record = self
            .own_inventory_item(actor, &rod.0, rod.1)
            .ok_or("rod is no longer owned")?;
        if self
            .inventory
            .catalog()
            .info(record.registry_id())
            .is_none_or(|info| {
                !matches!(
                    info.full_type.as_str(),
                    "Base.FishingRod" | "Base.CraftedFishingRod"
                )
            })
        {
            return Err("item is not a fishing rod");
        }
        let mut data = record.mod_data().unwrap_or_default();
        let mut args = vec![
            field("playerOnlineId", Value::Number(f64::from(actor))),
            field("rodId", Value::Number(f64::from(rod.1))),
        ];
        let mut edits = Vec::new();
        let mut publish_before = Vec::new();
        let mut publish_after = Vec::new();
        let (verb, lure_id, hands) = if let Some(lure) = lure {
            if data.get_str("fishing_Lure").is_some() {
                return Err("remove the fitted lure before attaching another");
            }
            let item = self
                .own_inventory_item(actor, &lure.0, lure.1)
                .ok_or("lure is no longer owned")?;
            let full_type = &self
                .inventory
                .catalog()
                .info(item.registry_id())
                .ok_or("unknown lure")?
                .full_type;
            let spec = self
                .fishing
                .lures
                .get(full_type)
                .ok_or("item is not an installed stock lure")?;
            let remainder = if spec.hunger < 0 {
                None
            } else {
                let mut food = item.food().ok_or("bait is not stock food")?;
                let hunger =
                    food.hunger_change.ok_or("bait is depleted")? + spec.hunger as f32 / 100.0;
                if hunger < 0.0 {
                    food.hunger_change = Some(hunger);
                    Some(item.with_food(&food).ok_or("invalid bait state")?)
                } else {
                    None
                }
            };
            let edit = ItemEdit {
                container: lure.0,
                remove: Some(lure.1),
                insert: remainder,
            };
            if edit.insert.is_none() {
                // The stock food callback reads and adjusts the old bait item first.
                publish_after.push(edit.clone());
            }
            edits.push(edit);
            data.insert_str("fishing_Lure", full_type);
            args.push(field("lureFullType", Value::Text(full_type.clone())));
            ("attachLure", lure.1, Some((rod.1, -1)))
        } else {
            let previous = data
                .get_str("fishing_Lure")
                .ok_or("rod has no fitted lure")?;
            let mut lure_id = -1;
            if self
                .fishing
                .lures
                .get(previous)
                .is_some_and(|lure| lure.artificial)
            {
                let edit = self.fishing_reward(actor, previous)?;
                lure_id = edit
                    .insert
                    .as_ref()
                    .expect("a lure reward inserts an item")
                    .id();
                publish_before.push(edit.clone());
                edits.push(edit);
            }
            data.0
                .retain(|(key, _)| !matches!(key, LuaValue::Str(text) if text == "fishing_Lure"));
            let hands = (lure_id != -1).then_some((rod.1, lure_id));
            ("removeLure", lure_id, hands)
        };
        args.push(field("lureId", Value::Number(f64::from(lure_id))));
        edits.push(ItemEdit {
            container: rod.0,
            remove: Some(rod.1),
            insert: Some(record.with_mod_data(&data).ok_or("invalid rod mod data")?),
        });
        self.inventory
            .apply_item_edits(&edits, Vec::new())
            .map_err(|_| "lure transaction failed")?;
        self.publish_item_edits(actor, publish_before);
        self.outbox.push(Outgoing {
            target: Target::Player(actor),
            kind: PacketType::ClientCommand,
            payload: Command {
                slot: 0,
                module: "fishing".into(),
                verb: verb.into(),
                args,
            }
            .encode_server(),
            ordered_with_profile: true,
        });
        self.publish_item_edits(actor, publish_after);
        if let Some(hands) = hands {
            self.hands.insert(actor, hands);
            self.save_profile(actor);
            self.send_equip(actor, Target::OthersOfPlayer(actor));
        }
        Ok(())
    }

    fn check_net_site(&self, actor: i16, at: At) -> Result<(), &'static str> {
        if !self.water_tile(at)
            || !self.near_site(actor, at, 5.0)
            || !self.house_interaction_allowed(actor, at.0, at.1)
        {
            return Err("net site is invalid or out of reach");
        }
        Ok(())
    }

    fn fishing_net_ref(&self, object: ObjectRef) -> Option<NetRef> {
        let at = (object.x, object.y, i32::from(object.z));
        let net = self.fishing.nets.get(&at)?;
        let (_, row) = self.dynamic_object(at, i32::from(object.index))?;
        (row.id == net.id).then_some(NetRef { at, id: net.id })
    }

    fn current_fishing_net(&self, actor: i16, reference: NetRef) -> Result<Net, &'static str> {
        self.check_net_site(actor, reference.at)?;
        self.fishing
            .nets
            .get(&reference.at)
            .filter(|net| net.id == reference.id)
            .cloned()
            .ok_or("net moved")
    }

    fn fishing_reward(&mut self, actor: i16, name: &str) -> Result<ItemEdit, &'static str> {
        let registry = self
            .inventory
            .catalog()
            .lookup(name)
            .ok_or("unknown fishing reward")?;
        let id = self.inventory.allocate_container_id();
        let record = self
            .inventory
            .build_item(registry, id)
            .ok_or("fishing reward cannot be constructed")?;
        Ok(ItemEdit {
            container: ContainerId::PlayerInventory { player: actor },
            remove: None,
            insert: Some(record),
        })
    }

    fn apply_net(
        &mut self,
        at: At,
        next: Option<Net>,
        edits: &[ItemEdit],
        mut writes: Vec<StoreWrite>,
    ) -> Result<(), &'static str> {
        let previous = self.fishing.nets.get(&at).cloned();
        let mut rows = self.objects_on_site(at);
        let offset = previous
            .as_ref()
            .and_then(|previous| rows.iter().position(|row| row.id == previous.id));
        if previous.is_some() && offset.is_none() {
            return Err("net object is missing");
        }
        let base = self.site(at).ok_or("site is missing")?.sprites.len();
        if let Some(net) = next {
            let row = Object {
                id: net.id,
                name: "FishingNet".to_owned(),
                sprite: net.sprite,
                health: 1,
                max_health: 1,
                form: object_body("FishingNet", &net_fields(&net, self.start)),
            };
            let offset = offset.unwrap_or(rows.len());
            if previous.is_none() {
                rows.push(row.clone());
            } else {
                rows[offset] = row.clone();
            }
            let bytes = serde_json::to_vec(&net).map_err(|_| "invalid fishing net record")?;
            writes.push(StoreWrite::put(net_key(at), bytes));
            self.commit_topology(at, rows, edits, writes)?;
            if previous.is_none() {
                self.tell_topology_added(at, base + offset, &row);
            }
            self.announce_m8_square(at, PacketType::ReceiveModData, net_mod_data(at, &net, self.start));
            self.fishing.nets.insert(at, net);
        } else {
            let offset = offset.ok_or("net object is missing")?;
            rows.remove(offset);
            writes.push(StoreWrite::delete(net_key(at)));
            self.commit_topology(at, rows, edits, writes)?;
            self.fishing.nets.remove(&at);
            self.tell_topology_removed(at, base + offset);
        }
        Ok(())
    }

    fn fishing_xp(&self, actor: i16, xp: f32) -> Result<(BodyHealth, StoreWrite), &'static str> {
        let mut body = self
            .bodies
            .get(&actor)
            .cloned()
            .ok_or("no fishing profile")?;
        self.award_xp(actor, &mut body.condition, "Fishing", xp);
        let write = self
            .profile_write(actor, &body)
            .ok_or("no fishing profile")?;
        Ok((body, write))
    }

    fn publish_fishing_xp(&mut self, actor: i16, body: BodyHealth) {
        let payload = body.condition.player_xp(actor);
        self.bodies.insert(actor, body);
        self.push(Target::Player(actor), PacketType::PlayerXp, payload);
    }
}

fn net_fields(net: &Net, start: super::health::WorldStart) -> Table {
    let timestamp = Game::calendar_ms_from(net.updated, start) as f64;
    let mut fields = vec![field("fishingNetTS", Value::Number(timestamp))];
    if net.bait > 0.0 {
        fields.push(field("fishingNetBait", Value::Number(f64::from(net.bait))));
    }
    fields
}

fn net_mod_data(at: At, net: &Net, start: super::health::WorldStart) -> Vec<u8> {
    let mut body = Vec::new();
    put_i32(&mut body, at.0);
    put_i32(&mut body, at.1);
    body.push(at.2 as i8 as u8);
    table::write_save(&net_fields(net, start), &mut body);
    body
}

#[cfg(test)]
mod tests {
    use super::*;
    use nec_game::{inventory::Inventory, loot::LootTables};
    use nec_persist::MemoryStore;
    use nec_proto::services::put_utf;

    fn stock_rod_requests() -> (Vec<u8>, Vec<u8>, Vec<u8>) {
        let decode = |hex: &str| -> Vec<u8> {
            (0..hex.len())
                .step_by(2)
                .map(|at| u8::from_str_radix(&hex[at..at + 2], 16).unwrap())
                .collect()
        };
        let cast = decode("0401000001713fb32f462784004610880000000000");
        let reel = decode("0402000000000000000186a009713fb32f46278400461088000000000000000001");
        let pickup = decode(concat!(
            "05010000001249535069636b757046697368416374696f6e000000000003010009636861726163746572",
            "08000000010003726f6406070000713fb32f010004666973681b"
        ));
        (cast, reel, pickup)
    }

    fn equip_captured_rod(game: &mut Game) -> ContainerId {
        for (actor, name) in [(1, "angler"), (2, "other")] {
            game.prepare_character(actor, name, 0, &[], &[], &[])
                .unwrap();
            game.slots.insert(actor, 0);
            game.positions.insert(actor, (10_723.5, 9_250.5, 0.0));
        }
        let bag = ContainerId::PlayerInventory { player: 1 };
        let rod = 1_900_000_047;
        let rod_registry = game.inventory.catalog().lookup("Base.FishingRod").unwrap();
        let rod_item = game.inventory.build_item(rod_registry, rod).unwrap();
        let mut gear = rod_item.mod_data().unwrap();
        gear.insert_str("fishing_Lure", "Base.Worm");
        game.inventory.insert_item(&bag, rod_item.with_mod_data(&gear).unwrap()).unwrap();
        game.hands.insert(1, (rod, -1));
        bag
    }

    #[test]
    fn roe_uses_the_servers_catch_labels_and_prefers_legendary() {
        let mut fishing = Fishing::default();
        fishing.tiers[2] = "Duży".into();
        fishing.tiers[3] = "Legendarny".into();
        assert_eq!(fishing.roe_multiplier("Legendarny Duży łosoś"), 0.15);
        assert_eq!(fishing.roe_multiplier("Duży łosoś"), 0.10);
        assert_eq!(fishing.roe_multiplier("Big Salmon"), 0.05);
    }

    #[test]
    fn installed_fish_use_stock_sizes_weights_names_and_rod_break_replacement() {
        let media = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
        let data = nec_game::GameData::load(&media, "Muldraugh, KY").unwrap();
        let mut game = Game::new(data.inventory(Box::new(MemoryStore::new()), 20));
        game.set_world(data.world.clone());
        game.load_fishing(Some(&media), 20).unwrap();
        let bag = equip_captured_rod(&mut game);
        let mut rng = Rng::new(1);
        assert_eq!(game.fishing.species.len(), 21);
        let mut seen = [false; 2];
        for name in &game.fishing.species {
            let cfg = &game.fishing.size_ranges[name];
            assert!(cfg.kg > 0. && cfg.factor > 0. && cfg.max > cfg.min, "{name}");
            let reg = game.inventory.catalog().lookup(name).unwrap();
            let raw = game.inventory.build_item(reg, 1234).unwrap();
            for level in [0, 5, 10] {
                let (item, len) = game.fishing.size_item(game.inventory.catalog(), name,
                    &raw, Some((level, true)), &mut rng).unwrap();
                assert!((cfg.min..=cfg.max.max(cfg.trophy_len)).contains(&len));
                if name != "Base.BaitFish" {
                    assert!(item.saved_display_name().unwrap().ends_with(&format!(" - {len}cm")));
                }
            }
            let (item, len) = game.fishing.size_item(game.inventory.catalog(), name,
                &raw, None, &mut rng).unwrap();
            assert_ne!(cfg.hand_suffix(len), "Big");
            assert_eq!(item.saved_display_name(), raw.saved_display_name());
        }
        let name = "Base.GreenSunfish";
        let reg = game.inventory.catalog().lookup(name).unwrap();
        let raw = game.inventory.build_item(reg, 1234).unwrap();
        for _ in 0..500 {
            let species = game.fishing.select_species("Base.Worm", 0, false, &mut rng).unwrap();
            assert!(game.fishing.size_ranges[species].kg <= 1.4);
            let (item, len) = game.fishing.size_item(game.inventory.catalog(), name,
                &raw, Some((0, false)), &mut rng).unwrap();
            if len == 12.0 {
                assert_eq!(item.saved_display_name(), Some("Small Green Sunfish - 12cm"));
                assert!((game.inventory.catalog().weight(&item) - 0.484).abs() < 0.001);
                seen[0] = true;
            }
            if len == 15.0 {
                assert_eq!(item.saved_display_name(), Some("Medium Green Sunfish - 15cm"));
                seen[1] = true;
            }
        }
        assert_eq!(seen, [true; 2]);
        let id = game.hands[&1].0;
        let command = Command { slot: 0, module: "fishing".into(), verb: "brokeRodLine".into(),
            args: vec![field("itemID", Value::Number(id as f64))] };
        game.on_rod_command(2, &command);
        assert_eq!(game.hands[&1].0, id);
        game.on_rod_command(1, &command);
        game.on_rod_command(1, &command);
        let items = game.inventory.items_in(&bag).unwrap();
        assert_eq!(items.len(), 1);
        assert_eq!(game.inventory.catalog().lookup("Base.FishingRodBreak"), Some(items[0].registry_id()));
        assert_eq!(game.hands[&1], (items[0].id(), items[0].id()));
    }

    #[test]
    fn reload_fishing_definitions_does_not_replace_cast_or_school() {
        let media = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
        let data = nec_game::GameData::load(&media, "Muldraugh, KY").unwrap();
        let mut game = Game::new(data.inventory(Box::new(MemoryStore::new()), 20));
        game.set_world(data.world.clone());
        game.setup_m7_options("", None, Some(&media)).unwrap();
        game.load_fishing(Some(&media), 20).unwrap();
        equip_captured_rod(&mut game);
        game.on_fishing_packet(1, PacketType::FishingAction, &stock_rod_requests().0, None);
        let at = game.fishing.active[&1].at;
        let minute = game.fishing_minutes();
        Schools::catch(&mut game.fishing.state, at, minute);
        game.fishing.schools.disabled.insert(spot(at), minute + 7);
        let saved = serde_json::to_vec(&game.fishing.state).unwrap();
        game.fishing.species.clear();
        for file in ["FishingZones.lua", "fishing_properties.lua", "fishing_properties.lua"] {
            assert_eq!(game.console_command(&format!("reloadlua {file}")), "Lua file reloaded");
            assert_eq!(game.fishing.active[&1].at, at);
            assert_eq!(game.fishing.schools.disabled[&spot(at)], minute + 7);
            assert_eq!(serde_json::to_vec(&game.fishing.state).unwrap(), saved);
        }
        assert_eq!(game.fishing.species.len(), 21);
        assert_eq!(game.fishing.baited_net_rewards.len(), 6);
        assert!(game.fishing.schools.has_zones());
    }

    #[test]
    fn stock_cast_checks_water_near_aim_and_caps_ping_compensation() {
        let media = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
        let data = nec_game::GameData::load(&media, "Muldraugh, KY").unwrap();
        let mut game = Game::new(data.inventory(Box::new(MemoryStore::new()), 20));
        game.set_world(data.world.clone());
        game.load_fishing(Some(&media), 20).unwrap();
        equip_captured_rod(&mut game);
        let (mut cast, _, _) = stock_rod_requests();
        for (distance, ping, allowed) in [
            (19.0, None, true), (19.01, Some(-10), false),
            (20.5, Some(250), true), (20.51, Some(250), false),
            (22.0, Some(500), true), (22.01, Some(900), false),
        ] {
            game.positions.insert(1, (10721.5 + distance, 9250.5, 0.0));
            game.outbox.clear();
            game.on_fishing_packet(1, PacketType::FishingAction, &cast, ping);
            assert_eq!(game.fishing.active.remove(&1).is_some(), allowed, "{distance} {ping:?}");
            assert_eq!(game.outbox.len(), 1);
            assert_eq!(game.outbox[0].target, Target::Player(1));
            if allowed {
                let mut expected = vec![4, 2, 0, 1, 0, 0, 0, 0, 0, 1, 0x86, 0xa0];
                expected.extend_from_slice(&cast[4..]);
                assert_eq!(game.outbox[0].payload, expected);
            }
        }
        // The offer flag belongs to the server. An ordinary cast cannot
        // become a catch by setting it on the request.
        game.positions.insert(1, (10722.5, 9250.5, 0.0));
        let mut claimed = cast.clone();
        claimed[4] |= FISH;
        game.outbox.clear();
        game.on_fishing_packet(1, PacketType::FishingAction, &claimed, None);
        assert!(game.fishing.active.is_empty());
        assert!(game.outbox.is_empty());

        // Walk from the captured water to the first dry shoreline square.
        let shore = (10722..10740).find(|&x| !game.water_tile((x, 9250, 0))).unwrap();
        assert!(!game.water_tile((shore + 1, 9250, 0)));
        game.positions.insert(1, (shore as f32 + 0.5, 9250.5, 0.0));
        cast[9..13].copy_from_slice(&((shore + 1) as f32).to_be_bytes());
        game.on_fishing_packet(1, PacketType::FishingAction, &cast, None);
        assert_eq!(game.fishing.active.remove(&1).unwrap().at, (shore + 1, 9250, 0));
        assert!(!game.fishing_water_near((10748, 9411, 0)));
    }

    #[test]
    fn fishing_power_requires_current_permission_and_retries_missed_nibbles() {
        let media = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
        let data = nec_game::GameData::load(&media, "Muldraugh, KY").unwrap();
        let (store, fail) = nec_game::fixtures::store_with_failure_injection(Box::new(MemoryStore::new()));
        let mut game = Game::new(data.inventory(store, 20));
        game.set_world(data.world.clone());
        game.load_fishing(Some(&media), 20).unwrap();
        game.console_command("adduser angler necrod-fixture");
        let login = nec_proto::Login {
            username: "angler".into(),
            password: crate::game::services::FIXTURE_VERIFIER.into(),
            client_version: "42.23.0".into(),
            auth_type: 1,
        };
        game.login_account(1, "127.0.0.1".parse().unwrap(), &login).unwrap();
        let bag = equip_captured_rod(&mut game);
        game.player_ready(1, (10723.5, 9250.5, 0.));
        game.mark_services_joined(1);
        let (cast, reel, pickup) = stock_rod_requests();
        let enable = |g: &mut Game| g.on_role_packet(1, PacketType::Cheats, &[0, 0, 0, 0, 0, 1, 8]);
        let start = |g: &mut Game| g.on_fishing_packet(1, PacketType::FishingAction, &cast, None);
        game.world_age = 0.0;
        enable(&mut game);
        start(&mut game);
        assert!(game.fishing.active[&1].accelerated_at.is_none());
        game.stop_fishing(1);
        game.console_command("setrole angler admin");
        assert!(!game.player_fishing_cheat(1));
        enable(&mut game);
        start(&mut game);
        let due = game.fishing.active[&1].accelerated_at.unwrap();
        assert_eq!(due, game.world_age + 185. / (120. * game.sandbox.minutes_per_day()));
        game.console_command("setrole angler user");
        game.world_age = due;
        game.tick_fishing();
        assert!(game.fishing.active[&1].offer.is_none());
        game.stop_fishing(1);
        game.console_command("setrole angler admin");
        enable(&mut game);
        start(&mut game);
        game.world_age = game.fishing.active[&1].accelerated_at.unwrap() - 0.00001;
        game.tick_fishing();
        assert!(game.fishing.active[&1].offer.is_none());
        // Use the ordinary school and generated item. Advance just past the deadline.
        for _ in 0..50 {
            game.world_age += 0.00002;
            game.tick_fishing();
            let active = game.fishing.active.get_mut(&1).unwrap();
            if active.offer.is_some() && !active.trash {
                break;
            }
            active.offer = None;
        }
        let active = &game.fishing.active[&1];
        assert!(!active.trash);
        let fish = active.offer.as_ref().unwrap().id();
        let rod = active.rod;
        game.world_age += game.fishing_hours(360.0);
        game.outbox.clear();
        fail();
        game.tick_fishing();
        assert!(game.fishing.active[&1].offer.is_some());
        assert!(game.outbox.iter().all(|m| m.kind != PacketType::FishingAction));
        game.on_fishing_packet(1, PacketType::FishingAction, &reel, None);
        assert!(game.fishing.active[&1].engaged_at.is_none());
        game.tick_fishing();
        let active = &game.fishing.active[&1];
        assert!(active.offer.is_none());
        let retry = active.accelerated_at.unwrap();
        assert!(retry > game.world_age);
        assert!(game.outbox.iter().any(|m| m.kind == PacketType::FishingAction
            && m.target == Target::Player(1) && m.payload[12..] == [FISH, 0]));
        assert!(game.own_inventory_item(1, &bag, rod).unwrap().mod_data().unwrap()
            .get_str("fishing_Lure").is_none());
        game.on_net_timed_action("127.0.0.1:16261".parse().unwrap(), 1, &pickup);
        assert!(game.own_inventory_item(1, &bag, fish).is_none());
        game.world_age = retry;
        game.tick_fishing();
        assert_ne!(game.fishing.active[&1].offer.as_ref().unwrap().id(), fish);
        assert!(game.outbox.iter().any(|m| m.kind == PacketType::FishingAction
            && m.payload[12..14] == [FISH, 1]));
        game.on_fishing_packet(1, PacketType::FishingAction, &reel, None);
        game.world_age += game.fishing_hours(400.);
        game.tick_fishing();
        assert!(game.fishing.active[&1].engaged_at.is_some());
    }

    #[test]
    fn stock_trash_uses_installed_pool_and_does_not_spend_bait_or_deplete_school() {
        let media = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
        let data = nec_game::GameData::load(&media, "Muldraugh, KY").unwrap();
        let mut game = Game::new(data.inventory(Box::new(MemoryStore::new()), 20));
        game.set_world(data.world.clone());
        game.load_fishing(Some(&media), 20).unwrap();
        assert_eq!(game.fishing.trash_items.len(), 5);
        let missing: Vec<_> = game.fishing.trash_items.iter()
            .filter(|name| game.inventory.catalog().lookup(name).is_none())
            .map(String::as_str).collect();
        assert_eq!(missing, ["Base.WaterBottleEmpty"]);
        let bag = equip_captured_rod(&mut game);
        let (cast, reel, pickup) = stock_rod_requests();
        game.world_age = 0.;
        game.on_fishing_packet(1, PacketType::FishingAction, &cast, None);
        let active = game.fishing.active.get_mut(&1).unwrap();
        active.lure = None; // no eligible species for this bobber
        let rod = active.rod;
        game.world_age = active.catch_at;
        game.tick_fishing();
        assert!(game.fishing.active[&1].trash);
        let fish = game.fishing.active[&1].offer.as_ref().unwrap().clone();
        let name = &game.inventory.catalog().info(fish.registry_id()).unwrap().full_type;
        assert!(game.fishing.trash_items.contains(name));
        let before = serde_json::to_vec(&game.fishing.state.schools).unwrap();
        game.on_fishing_packet(1, PacketType::FishingAction, &reel, None);
        game.on_net_timed_action("127.0.0.1:16261".parse().unwrap(), 1, &pickup);
        let due = game.timed.iter().find(|job| job.online_id == 1).unwrap().due_ms;
        game.finish_after_animals(due - 1);
        assert!(game.own_inventory_item(1, &bag, fish.id()).is_none());
        game.finish_after_animals(due);
        assert!(game.own_inventory_item(1, &bag, fish.id()).is_some());
        assert!(game.timed.iter().any(|a| a.online_id == 1 && a.due_ms > due));
        game.stop_timed_actions(1, None);
        assert!(!game.outbox.iter().any(|m| m.kind == PacketType::AddItemToMap));
        assert!(game.own_inventory_item(1, &bag, fish.id()).is_some());
        assert_eq!(game.own_inventory_item(1, &bag, rod).unwrap().mod_data().unwrap()
            .get_str("fishing_Lure"), Some("Base.Worm"));
        assert_eq!(serde_json::to_vec(&game.fishing.state.schools).unwrap(), before);
    }

    #[test]
    fn stopping_before_the_pickup_event_drops_one_catch_only() {
        let media = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
        let data = nec_game::GameData::load(&media, "Muldraugh, KY").unwrap();
        let mut game = Game::new(data.inventory(Box::new(MemoryStore::new()), 20));
        game.set_world(data.world.clone());
        game.load_fishing(Some(&media), 20).unwrap();
        let bag = equip_captured_rod(&mut game);
        let (cast, reel, pickup) = stock_rod_requests();
        game.on_fishing_packet(1, PacketType::FishingAction, &cast, None);
        game.world_age = game.fishing.active[&1].catch_at;
        game.tick_fishing();
        let id = game.fishing.active[&1].offer.as_ref().unwrap().id();
        game.on_fishing_packet(1, PacketType::FishingAction, &reel, None);
        let peer = "127.0.0.1:16261".parse().unwrap();
        game.on_net_timed_action(peer, 1, &pickup);
        let due = game.timed.iter().find(|job| job.online_id == 1).unwrap().due_ms;
        game.finish_after_animals(due - 1);
        game.stop_timed_actions(1, None);
        game.stop_timed_actions(1, None);
        game.on_net_timed_action(peer, 1, &pickup);
        game.finish_after_animals(due + 2000);
        let floor = ContainerId::Floor { x: 10723, y: 9250, z: 0, squares: vec![] };
        assert_eq!(game.inventory.items_in(&floor).unwrap().iter().filter(|i| i.id() == id).count(), 1);
        assert!(game.own_inventory_item(1, &bag, id).is_none());
        assert!(!game.fishing.active.contains_key(&1));
    }

    #[test]
    fn pickup_events_round_up_to_stock_ticks_and_never_exceed_done() {
        let mut job = Job {
            operation: Operation::Pickup { rod: 1, fish: 2, deadline: None },
            duration: 5340,
        };
        assert_eq!(job.start(1000, 5340), 4300);
        assert_eq!(job.start(1000, 20), 20);
        job.duration = 3740;
        assert_eq!(job.start(1000, 3740), 2700);
        assert_eq!(job.start(1000, 20), 20);
    }

    #[test]
    fn immediate_bite_reels_and_publishes_the_generated_catch_once() {
        let media = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
        let data = nec_game::GameData::load(&media, "Muldraugh, KY").unwrap();
        let (store, fail) = nec_game::fixtures::store_with_failure_injection(Box::new(MemoryStore::new()));
        let mut game = Game::new(data.inventory(store, 20));
        game.set_world(data.world.clone());
        game.load_fishing(Some(&media), 20).unwrap();
        let bag = equip_captured_rod(&mut game);
        let (cast, reel, pickup) = stock_rod_requests();
        let peer = "127.0.0.1:16261".parse().unwrap();
        game.world_age = 0.0;
        // Seed 20 has a natural school adjacent to the captured water tile.
        game.positions.insert(1, (10742.0, 9250.5, 0.0));
        let available = game.fishing.schools.fish_at(
            &game.fishing.state, (10_721, 9_250, 0), game.fishing_minutes(),
        );
        assert!(available > 0);
        game.on_fishing_packet(1, PacketType::FishingAction, &cast, Some(250));
        game.tick_fishing();
        let active = game.fishing.active.get_mut(&1).unwrap();
        assert!(active.offer.is_none() && active.catch_at > game.world_age);
        // Only make this cast due. Use the installed species, school and normal roll.
        active.catch_at = game.world_age;
        game.tick_fishing();
        let offered = game.fishing.active[&1].offer.clone().unwrap();
        let name = game.inventory.catalog().info(offered.registry_id()).unwrap().full_type.clone();
        let size = lua_number(&offered.mod_data().unwrap_or_default(), "fishing_FishSize");
        assert!(size.is_some(), "expected a stocked cast, got {name}");
        assert!(game.outbox.iter().any(|m| m.kind == PacketType::FishingAction
            && matches!(m.target, Target::Player(1)) && m.payload.ends_with(offered.as_bytes())));
        assert_eq!(game.inventory.items_in(&bag).unwrap().len(), 1);
        game.outbox.clear();
        game.on_fishing_packet(1, PacketType::FishingAction, &reel, None);
        assert!(game.fishing.active[&1].engaged_at.is_some());
        game.on_net_timed_action(peer, 1, &pickup);
        let due = game.timed.iter().find(|job| job.online_id == 1).unwrap().due_ms;
        game.finish_after_animals(due - 1);
        fail();
        game.finish_after_animals(due);
        assert!(game.fishing.active.contains_key(&1));
        assert!(game.own_inventory_item(1, &bag, offered.id()).is_none());
        assert_eq!(game.bodies[&1].condition.fishing_xp, 0.0);
        game.finish_after_animals(due + 100);
        assert!(game.own_inventory_item(1, &bag, offered.id()).is_some());
        assert!(game.timed.iter().any(|a| a.online_id == 1 && a.due_ms > due));
        game.finish_after_animals(due + 1300);
        assert!(!game.timed.iter().any(|a| a.online_id == 1));
        let items = game.inventory.items_in(&bag).unwrap();
        assert_eq!(items.len(), 2);
        let caught = items.iter().find(|i| i.id() == offered.id()).unwrap();
        assert_eq!(caught.registry_id(), offered.registry_id());
        assert_eq!(lua_number(&caught.mod_data().unwrap(), "fishing_FishSize"), size);
        let xp = game.bodies[&1].condition.fishing_xp;
        assert!(xp > 0.0);
        assert!(!game.fishing.active.contains_key(&1));
        game.on_net_timed_action(peer, 1, &pickup);
        game.skew_ms = 12_000;
        game.tick();
        assert_eq!(game.bodies[&1].condition.fishing_xp, xp);
        assert_eq!(game.inventory.items_in(&bag).unwrap().len(), 2);
        assert!(!game.outbox.iter().any(|m| m.kind == PacketType::ReplaceInventoryItemInContainer));
        let rod = items.iter().find(|i| i.id() == game.hands[&1].0).unwrap();
        let consumed = rod.mod_data().unwrap().get_str("fishing_Lure").is_none();
        let updates = game.outbox.iter().filter(|m| m.kind == PacketType::ClientCommand
            && m.payload.windows(11).any(|p| p == b"consumeLure")).count();
        assert_eq!(updates, usize::from(consumed));
        let mut adds = game.outbox.iter().filter(|m| m.kind == PacketType::AddInventoryItemToContainer);
        let add = adds.next().unwrap();
        assert!(matches!(add.target, Target::Player(1)));
        assert_eq!(add.payload, nec_proto::inventory::encode_add_items(&bag, std::slice::from_ref(caught)));
        assert!(adds.next().is_none());
        println!("{name} {} cm, id {}, XP {xp}, one inventory add", size.unwrap(), caught.id());
    }

    #[test]
    fn captured_stock_reel_and_nil_fish_pass_through_authoritative_pickup_once() {
        let media = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
        let data = nec_game::GameData::load(&media, "Muldraugh, KY").unwrap();
        let mut game = Game::new(data.inventory(Box::new(MemoryStore::new()), 29));
        game.set_world(data.world.clone());
        game.start.month = 12;
        game.load_fishing(Some(&media), 29).unwrap();
        let crappie = "Base.BlackCrappie";
        for (length, model) in [
            (14.0, "BlackCrappie_Hand_Little"),
            (15.0, "BlackCrappie_Hand_Medium"),
            (19.0, "BlackCrappie_Hand_Medium"),
            (20.0, "BlackCrappie_Hand_Big"),
        ] {
            assert_eq!(
                game.fishing.hand_model(crappie, length).as_deref(),
                Some(model)
            );
        }
        assert_eq!(
            game.fishing.hand_model("Base.BaitFish", 8.0).as_deref(),
            Some("LittleBaitFish")
        );
        let mut unsuffixed = Fishing::default();
        unsuffixed.models.insert("CustomFish_Hand".to_owned());
        assert_eq!(
            unsuffixed.hand_model("Base.CustomFish", 20.0).as_deref(),
            Some("CustomFish_Hand")
        );
        game.fishing.species.retain(|species| species == crappie);
        game.world_age = 0.0;
        // The capture fixes rod and cast coordinates. Active chum makes that
        // captured point suitable independently of this fixture's world seed.
        let chum = spot((10_721, 9_250, 0));
        let minute = game.fishing_minutes();
        game.fishing.state.chum.insert(chum, minute + 100);
        game.fishing.state.chum_full_at.insert(chum, minute);
        let bag = equip_captured_rod(&mut game);
        let (cast, reel, pickup) = stock_rod_requests();
        let peer = "127.0.0.1:16261".parse().unwrap();
        game.on_fishing_packet(1, PacketType::FishingAction, &cast, None);
        game.world_age = 0.0519;
        game.tick_fishing();
        let fish = game.fishing.active[&1].offer.as_ref().unwrap();
        let fish_id = fish.id();
        assert_eq!(
            game.inventory.catalog().lookup(crappie),
            Some(fish.registry_id())
        );
        let fields = fish.mod_data().unwrap();
        let length = lua_number(&fields, "fishing_FishSize").unwrap();
        assert!((10.0..=19.0).contains(&length));
        let hand = game.fishing.hand_model(crappie, length).unwrap();
        assert_eq!(
            fields.get_str("fishing_FishHandItem"),
            Some(hand.as_str())
        );
        let bite = game.outbox.last().unwrap();
        assert_eq!(bite.kind, PacketType::FishingAction);
        assert_eq!(bite.target, Target::Player(1));
        assert_eq!(bite.payload[12], CAST | FISH);
        assert_eq!(&bite.payload[13..29], &cast[5..]);
        assert_eq!(bite.payload[29], 1);
        assert!(bite.payload.ends_with(fish.as_bytes()));

        let mut forged = reel.clone();
        forged[16] ^= 1;
        game.on_fishing_packet(1, PacketType::FishingAction, &forged, None);
        game.on_fishing_packet(2, PacketType::FishingAction, &reel, None);
        assert!(game.fishing.active[&1].engaged_at.is_none());
        game.on_net_timed_action(peer, 1, &pickup);
        assert!(!game.timed.iter().any(|action| action.online_id == 1));

        game.on_fishing_packet(1, PacketType::FishingAction, &reel, None);
        assert!(game.fishing.active[&1].engaged_at.is_some());
        let mut forged = pickup.clone();
        *forged.last_mut().unwrap() = 6;
        forged.extend([7, 0, 0]);
        put_i32(&mut forged, fish_id + 1);
        game.on_net_timed_action(peer, 1, &forged);
        game.on_net_timed_action(peer, 2, &pickup);
        assert!(game.timed.is_empty());

        game.on_net_timed_action(peer, 1, &pickup);
        assert!(game.timed.iter().any(|action| action.online_id == 1));
        game.skew_ms = 6_000;
        game.tick();
        let inventory = game.inventory.items_in(&bag).unwrap();
        let mut catches = inventory.iter().filter(|item| item.id() == fish_id);
        let caught = catches.next().unwrap().mod_data().unwrap();
        assert_eq!(
            caught.get_str("fishing_FishHandItem"),
            Some(hand.as_str())
        );
        assert!(catches.next().is_none());
        assert_eq!(game.bodies[&1].condition.fishing_xp, length as f32 * 0.5);
        assert!(!game.fishing.active.contains_key(&1));
        game.on_net_timed_action(peer, 1, &pickup);
        game.skew_ms = 12_000;
        game.tick();
        assert_eq!(
            game.inventory
                .items_in(&bag)
                .unwrap()
                .iter()
                .filter(|item| item.id() == fish_id)
                .count(),
            1
        );
        assert_eq!(game.bodies[&1].condition.fishing_xp, length as f32 * 0.5);
    }

    #[test]
    fn net_check_uses_whole_hours_caps_rewards_and_breaks_once() {
        let media = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
        let data = nec_game::GameData::load(&media, "Muldraugh, KY").unwrap();
        let mut game = Game::new(data.inventory(Box::new(MemoryStore::new()), 29));
        game.set_world(data.world.clone());
        game.load_topology(Some(&media)).unwrap();
        game.start.month = 12;
        game.load_fishing(Some(&media), 29).unwrap();
        game.prepare_character(1, "angler", 0, &[], &[], &[]).unwrap();
        game.positions.insert(1, (10723.5, 9250.5, 0.));
        let at = (10721, 9250, 0);
        let bag = ContainerId::PlayerInventory { player: 1 };
        let registry = game.inventory.catalog().lookup("Base.FishingNet").unwrap();
        let bait = game.inventory.catalog().lookup("Base.Bread").unwrap();
        let mut check = |hours: f64, break_roll: bool, baited: bool| {
            let time = (1..200).map(|t| t as f64).find(|t| {
                let mut rng = Rng::new(spot(at) as u64 ^ t.to_bits() ^ 29);
                (rng.below(5) == 0) == break_roll
            }).unwrap();
            game.world_age = time;
            let run = |game: &mut Game, operation| game.finish_fishing_action(1, Job {operation, duration: 0});
            let give = |game: &mut Game, reg| {
                let id = game.inventory.allocate_container_id();
                let item = game.inventory.build_item(reg, id).unwrap();
                game.inventory.insert_item(&bag, item).unwrap();
                ItemRef(bag.clone(), id)
            };
            let net = give(&mut game, registry);
            run(&mut game, Operation::Place(at, "constructedobjects_01_14".into(), net)).unwrap();
            let reference = NetRef { at, id: game.fishing.nets[&at].id };
            if baited {
                let bread = give(&mut game, bait);
                run(&mut game, Operation::Bait(reference, bread)).unwrap();
                assert!(game.fishing.nets[&at].bait > 0.);
            }
            game.outbox.clear();
            game.world_age += hours;
            run(&mut game, Operation::Check(reference)).unwrap();
            assert!(run(&mut game, Operation::Check(reference)).is_err());
            let mut rewards = Vec::new();
            for m in &game.outbox {
                if m.kind != PacketType::AddInventoryItemToContainer { continue; }
                let offset = bag.encode().len() + 10;
                rewards.push(i16::from_be_bytes(m.payload[offset..offset+2].try_into().unwrap()));
            }
            if break_roll && hours >= 16. {
                assert!(!game.fishing.nets.contains_key(&at));
                assert_eq!(rewards, [game.inventory.catalog().lookup("Base.BrokenFishingNet").unwrap()]);
            } else {
                if hours >= 20. { assert_eq!(game.fishing.nets[&at].bait, 0.); }
                run(&mut game, Operation::Remove(reference)).unwrap();
            }
            rewards
        };
        check(15.99, true, false);
        check(16., true, true);
        let at_cap = check(20., false, true);
        assert!(!at_cap.is_empty());
        assert_eq!(at_cap, check(48., false, true));
    }

    #[test]
    fn native_fishing_net_and_chum_use_live_object_and_stock_school_keys() {
        let media = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
        let data = nec_game::GameData::load(&media, "Muldraugh, KY").unwrap();
        let mut game = Game::new(data.inventory(Box::new(MemoryStore::new()), 29));
        game.set_world(data.world.clone());
        game.load_topology(Some(&media)).unwrap();
        game.start.month = 12;
        game.load_fishing(Some(&media), 29).unwrap();
        assert_eq!(game.fishing.net_rewards.len(), 6);
        assert_eq!(game.fishing.baited_net_rewards.len(), 6);
        let at = (10_721, 9_250, 0);
        assert!(game.water_tile(at));
        for (actor, name) in [(1, "first"), (2, "second")] {
            game.prepare_character(actor, name, 0, &[], &[], &[])
                .unwrap();
            game.slots.insert(actor, 0);
            game.positions.insert(actor, (10_723.5, 9_250.5, 0.0));
        }
        let bag = ContainerId::PlayerInventory { player: 1 };
        let make = |game: &mut Game, name| {
            let registry = game.inventory.catalog().lookup(name).unwrap();
            let id = game.inventory.allocate_container_id();
            game.inventory.build_item(registry, id).unwrap()
        };
        let net_item = make(&mut game, "Base.FishingNet");
        let net_id = net_item.id();
        game.inventory.insert_item(&bag, net_item).unwrap();

        let request = |id, name, fields: &[(&str, Vec<u8>)]| {
            let mut body = vec![id, 1, 0, 0];
            put_utf(&mut body, name);
            put_utf(&mut body, "");
            put_i32(&mut body, fields.len() as i32);
            for (key, value) in fields {
                body.push(1);
                put_utf(&mut body, key);
                body.extend(value);
            }
            body
        };
        let mut square = vec![13];
        put_i32(&mut square, at.0);
        put_i32(&mut square, at.1);
        square.push(0);
        let item = |id| {
            let mut body = vec![6, 7, 0, 0];
            put_i32(&mut body, id);
            body
        };
        let mut sprite = vec![1];
        put_utf(&mut sprite, "constructedobjects_01_15");
        let peer = "127.0.0.1:16261".parse().unwrap();
        game.on_net_timed_action(
            peer,
            1,
            &request(
                1,
                "ISPlaceFishingNetAction",
                &[
                    ("square", square.clone()),
                    ("item", item(net_id)),
                    ("sprite", sprite),
                ],
            ),
        );
        game.skew_ms = 4_000;
        game.tick();
        let net = game.fishing.nets[&at].clone();
        assert_ne!(game.calendar_ms(net.updated), Game::world_calendar_ms(net.updated));
        assert_eq!(net_fields(&net, game.start)[0], field(
            "fishingNetTS", Value::Number(game.calendar_ms(net.updated) as f64)
        ));
        assert!(game.own_inventory_item(1, &bag, net_id).is_none());
        let index = game.site(at).unwrap().sprites.len() as i16;
        let object = |index| {
            let mut body = vec![7, 1];
            put_i16(&mut body, index);
            put_i32(&mut body, at.0);
            put_i32(&mut body, at.1);
            body.push(0);
            body
        };
        assert!(game.outbox.iter().any(|out| {
            out.target == Target::Player(2)
                && out.kind == PacketType::ReceiveModData
                && out.payload == net_mod_data(at, &net, game.start)
        }));
        let (wx, wy) = (at.0.div_euclid(8), at.1.div_euclid(8));
        let square_data = game.fishing_net_square_data(wx, wy);
        assert_eq!(
            square_data[0].0,
            (at.0.rem_euclid(8) as u8, at.1.rem_euclid(8) as u8, at.2)
        );
        assert_eq!(&square_data[0].1, &net_mod_data(at, &net, game.start)[9..]);
        let terrain = data.world.lookup_chunk(wx, wy);
        let nec_world::ChunkLookup::Chunk(ref chunk) = terrain else {
            panic!("net chunk missing")
        };
        let dynamic = game.dynamic_chunk_objects(wx, wy, chunk);
        let (baseline, _) = data.chunk_blob_with_dynamic(
            (wx, wy),
            &terrain,
            &[],
            &[],
            &[],
            &dynamic,
            &square_data,
            &[],
        );
        let mut secondary = vec![2];
        secondary.extend_from_slice(&square_data[0].1);
        assert!(baseline
            .windows(secondary.len())
            .any(|bytes| bytes == secondary));

        game.world_age += 1.25;
        let check = request(5, "ISCheckFishingNetAction", &[("trap", object(index))]);
        game.on_net_timed_action(peer, 1, &check);
        game.on_net_timed_action(peer, 2, &check);
        game.skew_ms = 4_900;
        game.tick();
        let xp = game.bodies[&1].condition.fishing_xp;
        assert!(matches!(xp, 0.25 | 0.5));
        assert_eq!(game.bodies[&2].condition.fishing_xp, 0.0);
        let profile = game.inventory.loaded_player_profile_key(1).unwrap();
        let saved = game.inventory.store().get(&profile).unwrap();
        assert_eq!(
            nec_proto::health::SavedProfile::decode(&saved)
                .unwrap()
                .condition
                .fishing_xp,
            xp
        );
        assert!(game
            .outbox
            .iter()
            .any(|out| { out.kind == PacketType::PlayerXp && out.target == Target::Player(1) }));
        let rows = game.fishing.nets[&at].clone();
        assert!(rows.updated > net.updated);
        assert_eq!(
            net_fields(&rows, game.start)[0],
            field(
                "fishingNetTS",
                Value::Number(game.calendar_ms(rows.updated) as f64)
            )
        );
        game.on_net_timed_action(
            peer,
            2,
            &request(
                2,
                "ISRemoveFishingNetAction",
                &[("trap", object(index + 1))],
            ),
        );
        game.skew_ms = 8_000;
        game.tick();
        assert_eq!(game.fishing.nets[&at].id, net.id);
        let remove = request(3, "ISRemoveFishingNetAction", &[("trap", object(index))]);
        game.on_net_timed_action(peer, 1, &remove);
        game.on_net_timed_action(peer, 2, &remove);
        game.skew_ms = 12_000;
        game.tick();
        assert!(!game.fishing.nets.contains_key(&at));
        let returned = |game: &mut Game, player| {
            game.inventory
                .items_in(&ContainerId::PlayerInventory { player })
                .unwrap()
                .iter()
                .filter(|item| {
                    item.registry_id()
                        == game.inventory.catalog().lookup("Base.FishingNet").unwrap()
                })
                .count()
        };
        assert_eq!(returned(&mut game, 1) + returned(&mut game, 2), 1);

        let chum = make(&mut game, "Base.Chum");
        let chum_id = chum.id();
        let mut contents = chum.food().unwrap();
        contents.hunger_change = Some(-0.25);
        game.inventory
            .insert_item(&bag, chum.with_food(&contents).unwrap())
            .unwrap();
        let end = game.fishing_minutes() + 200;
        game.on_net_timed_action(
            peer,
            1,
            &request(
                4,
                "AddChumToWaterAction",
                &[("square", square), ("chum", item(chum_id))],
            ),
        );
        game.skew_ms = 17_000;
        game.tick();
        assert_eq!(spot(at), 229_899_653);
        assert!(game.fishing.state.chum[&spot(at)] >= end);
        assert!(game.own_inventory_item(1, &bag, chum_id).is_none());
        let expiry = game.fishing.state.chum[&spot(at)];
        let full_at = game.fishing.state.chum_full_at[&spot(at)];
        assert!(full_at < expiry);
        game.fishing.state.chum.clear();
        game.load_fishing(None, 1).unwrap();
        assert_eq!(game.fishing.state.chum[&spot(at)], expiry);
        game.send_fishing_data(Target::Player(2));
        let mut snapshot = Reader::new(&game.outbox.last().unwrap().payload);
        snapshot.take(12).unwrap();
        assert_eq!(snapshot.i32().unwrap(), 1);
        assert_eq!(snapshot.i64().unwrap(), 229_899_653);
        assert_eq!(snapshot.i32().unwrap(), full_at);
        snapshot.finish().unwrap();
    }

    #[test]
    fn native_rod_bait_is_committed_once_and_stock_receives_live_lure_changes() {
        let media = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
        let scripts = nec_game::scripts::scan(&media.join("scripts")).unwrap();
        let inventory = Inventory::new(
            Box::new(nec_game::fixtures::FakeMap),
            Box::new(MemoryStore::new()),
            nec_game::inventory::ItemCatalog::from_scripts(&scripts),
            LootTables::default(),
            1,
        );
        let mut game = Game::new(inventory);
        game.load_fishing(Some(&media), 1).unwrap();
        game.prepare_character(1, "fisher", 0, &[], &[], &[])
            .unwrap();
        game.slots.insert(1, 0);
        let bag = ContainerId::PlayerInventory { player: 1 };
        let rod = 1_900_000_047;
        let bait = 1_900_000_048;
        for (name, id) in [("Base.FishingRod", rod), ("Base.Worm", bait)] {
            let registry = game.inventory.catalog().lookup(name).unwrap();
            let item = game.inventory.build_item(registry, id).unwrap();
            game.inventory.insert_item(&bag, item).unwrap();
        }
        let hex = concat!(
            "0d010000001241494174746163684c757265416374696f6e000000000003010009636861726163746572",
            "08000000010003726f6406070000713fb32f0100046c75726506070000713fb330"
        );
        let packet: Vec<_> = (0..hex.len())
            .step_by(2)
            .map(|at| u8::from_str_radix(&hex[at..at + 2], 16).unwrap())
            .collect();
        let peer = "127.0.0.1:16261".parse().unwrap();
        game.on_net_timed_action(peer, 1, &packet);
        game.skew_ms = 4_000;
        game.tick();
        let item = game.held_fishing_rod(1, rod).unwrap();
        assert_eq!(
            item.mod_data().unwrap().get_str("fishing_Lure"),
            Some("Base.Worm")
        );
        assert!(game.own_inventory_item(1, &bag, bait).is_none());
        let message = game
            .outbox
            .iter()
            .find(|message| message.kind == PacketType::ClientCommand)
            .unwrap();
        let mut callback = Reader::new(&message.payload);
        let command = Command::read_body(0, &mut callback).unwrap();
        assert_eq!(command.module, "fishing");
        assert_eq!(command.verb, "attachLure");
        assert_eq!(command.integer("rodId"), Some(rod));
        assert_eq!(command.integer("lureId"), Some(bait));
        assert_eq!(command.text("lureFullType"), Some("Base.Worm"));
        assert!(message.ordered_with_profile);
        let remove = || Job {
            operation: Operation::RemoveLure(ItemRef(bag.clone(), rod)),
            duration: 3_200,
        };
        game.finish_fishing_action(1, remove()).unwrap();
        assert!(game.finish_fishing_action(1, remove()).is_err());
        assert!(game.own_inventory_item(1, &bag, bait).is_none());

        let artificial = game.inventory.catalog().lookup("Base.JigLure").unwrap();
        let artificial_item = game.inventory.build_item(artificial, bait).unwrap();
        game.inventory.insert_item(&bag, artificial_item).unwrap();
        game.finish_fishing_action(
            1,
            Job {
                operation: Operation::AttachLure(
                    ItemRef(bag.clone(), rod),
                    ItemRef(bag.clone(), bait),
                ),
                duration: 3_200,
            },
        )
        .unwrap();
        game.finish_fishing_action(1, remove()).unwrap();
        assert!(game.finish_fishing_action(1, remove()).is_err());
        let items = game.inventory.items_in(&bag).unwrap();
        assert_eq!(
            items
                .iter()
                .filter(|item| item.registry_id() == artificial)
                .count(),
            1
        );
    }

    #[test]
    fn stock_remove_action_cancels_only_its_own_cast_and_stops_bites() {
        let inventory = Inventory::new(
            Box::new(nec_game::fixtures::FakeMap),
            Box::new(MemoryStore::new()),
            nec_game::fixtures::catalog(),
            LootTables::default(),
            1,
        );
        let mut game = Game::new(inventory);
        let at = (10, 10, 0);
        for actor in 1..=2 {
            game.positions.insert(actor, (10.5, 10.5, 0.0));
            game.slots.insert(actor, 0);
        }
        game.fishing.active.insert(
            1,
            Cast {
                id: 10,
                rod: 100,
                at,
                reach: 19.0,
                catch_at: game.world_age,
                accelerated_at: None,
                lure: None,
                expires: game.world_age + 1.0,
                offer: None,
                trash: false,
                bite_at: None,
                engaged_at: None,
            },
        );
        game.on_general_action(2, &[10, 0, 0, 0]);
        game.on_general_action(1, &[10, 0, 0, 7]);
        game.on_general_action(1, &[11, 0, 0, 0]);
        assert!(game.fishing.active.contains_key(&1));
        assert!(game.outbox.is_empty());

        game.on_general_action(1, &[10, 0, 0, 0]);
        assert!(!game.fishing.active.contains_key(&1));
        assert!(game.outbox.is_empty());
        game.outbox.clear();
        game.tick_fishing();
        assert!(game.outbox.is_empty());
    }

    #[test]
    fn month_only_calendar_rebases_fishing_timers_once() {
        let mut game = Game::new(Inventory::new(
            Box::new(nec_game::fixtures::FakeMap), Box::new(MemoryStore::new()),
            nec_game::fixtures::catalog(), LootTables::default(), 1,
        ));
        let now = game.fishing_minutes();
        let mut state = State::default();
        state.chum.insert(1, now + 160);
        state.chum_full_at.insert(1, now + 60);
        Schools::catch(&mut state, (15, 16, 0), now - 20);
        game.inventory.store_mut().commit(&[
            StoreWrite::put(Key::Meta("clock:start_month".into()), vec![12]),
            state_write(&state).unwrap(),
        ]).unwrap();
        for _ in 0..2 {
            game.load_world_start(&Default::default()).unwrap();
            game.load_fishing(None, 0).unwrap();
            let minute = game.fishing_minutes();
            assert_ne!(minute, now);
            assert_eq!(game.fishing.state.chum[&1], minute + 160);
            assert_eq!(game.fishing.state.chum_full_at[&1], minute + 60);
            assert_eq!(game.fishing.state.schools[0].last_catch, minute - 20);
        }
    }

    #[test]
    fn fishing_data_migrates_chum_and_ignores_legacy_catch_lockouts() {
        let inventory = Inventory::new(
            Box::new(nec_game::fixtures::FakeMap),
            Box::new(MemoryStore::new()),
            nec_game::fixtures::catalog(),
            LootTables::default(),
            1,
        );
        let mut game = Game::new(inventory);
        game.positions.insert(1, (10.0, 10.0, 0.0));
        game.send_fishing_data(Target::Player(1));
        assert_eq!(
            game.outbox[0].payload,
            [0, 0, 0x8f, 0x89, 0, 0, 0x9f, 0x85, 0, 0, 0, 0, 0, 0, 0, 0]
        );
        game.outbox.clear();
        let key = spot((15, 16, 0));
        let legacy = (15_i64 << 32) | 16;
        game.fishing.state.stock_coordinate_keys = false;
        let minute = game.fishing_minutes();
        game.fishing.state.chum.insert(legacy, minute + 100);
        let mut old = serde_json::to_value(&game.fishing.state).unwrap();
        old["exhausted"] = serde_json::json!({ legacy.to_string(): game.world_age + 1.0 });
        let write = StoreWrite::put(
            Key::Meta(STATE.to_owned()),
            serde_json::to_vec(&old).unwrap(),
        );
        game.inventory.store_mut().commit(&[write]).unwrap();
        game.load_fishing(None, 0).unwrap();
        assert!(game.fishing.state.stock_coordinate_keys);
        game.send_fishing_data(Target::Player(1));
        let mut r = Reader::new(&game.outbox[0].payload);
        assert_eq!(r.i32().unwrap(), 0x8f89);
        assert_eq!(r.i32().unwrap(), 0x9f85);
        assert_eq!(r.i32().unwrap(), 0);
        assert_eq!(r.i32().unwrap(), 1);
        assert_eq!(r.i64().unwrap(), key);
        assert_eq!(r.i32().unwrap(), minute);
        r.finish().unwrap();
    }
}
