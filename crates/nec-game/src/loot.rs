//! Container loot: which items a container holds the first time it is opened.
//!
//! The tables are the install's own (`media/lua/server/Items/Distributions.lua`
//! and `ProceduralDistributions.lua`), read as data. The roll follows
//! `ItemPickerJava`, which is **not** what `docs/M4-PERSISTENCE.md` section 8
//! first said: nothing here "picks one item by weight". Every roll visits every
//! item of the distribution and spawns each one independently with probability
//! `weight / 100` (the number in the table is a percentage). Only the choice
//! *between procedural lists* is a weighted draw.
//!
//! World and vehicle fills apply sandbox category rates and roll counts.
//! Procedural min/max counters per room
//! are not kept, and only tile-based procedural conditions are evaluated.

use std::collections::HashMap;

use crate::lua_table::{table_after, Table, Value};
mod shared;
pub(crate) mod locations;
pub use locations::Force;
pub mod vehicles;
#[cfg(test)]
mod stock_pools;
pub mod rates;

#[derive(Clone, Copy)]
pub struct Roll<'a> {
    pub scale: f64,
    pub intensity: Option<u8>,
    pub location: Option<&'a dyn Fn(Force, &[String]) -> bool>,
    pub policy: Option<(&'a rates::Policy, &'a crate::inventory::ItemCatalog)>,
}

impl Roll<'_> {
    fn density(self, dist: &Distribution, rng: &mut Rng) -> f32 {
        match self.policy {
            Some((policy, _)) if !dist.ignore_density => policy.density_bonus(self.intensity, rng),
            _ => 0.,
        }
    }

    pub fn unmodified(scale: f64) -> Self {
        Self { scale, policy: None, location: None, intensity: None }
    }
}

/// Container types that do not fall back to a room's `other` entry
/// (`ItemPickerJava.NO_GENERIC_LOOT_CONTAINERS`).
const NO_GENERIC: [&str; 41] = [
    "barbecue",
    "barbecuepropane",
    "bin",
    "brazier",
    "campfire",
    "cashregister",
    "clothingdryer",
    "clothingdryerbasic",
    "clothingrack",
    "clothingwasher",
    "coffeemaker",
    "coffin",
    "composter",
    "dishwasher",
    "doghouse",
    "dumpster",
    "fireplace",
    "freezer",
    "fridge",
    "icecream",
    "logs",
    "Mannequin",
    "medicine",
    "microwave",
    "newspaper_dispatch",
    "newspaper_herald",
    "newspaper_knews",
    "newspaper_times",
    "plankstash",
    "postbox",
    "shelter",
    "stonefurnace",
    "stove",
    "SurvivorCrate",
    "tent",
    "toaster",
    "trough",
    "vendingGt",
    "vendingpop",
    "vendingsnack",
    "woodstove",
];

/// A deterministic generator (xorshift64*), so a container's loot is a function
/// of the container and the world seed, never of the order players open things.
#[derive(Debug, Clone)]
pub struct Rng(u64);

impl Rng {
    pub fn new(seed: u64) -> Self {
        // SplitMix64 scramble so nearby seeds (adjacent squares) diverge.
        let mut z = seed.wrapping_add(0x9e37_79b9_7f4a_7c15);
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        Self((z ^ (z >> 31)) | 1)
    }

    pub(crate) fn from_state(bytes: &[u8]) -> Option<Self> {
        let state = u64::from_be_bytes(bytes.try_into().ok()?);
        (state != 0).then_some(Self(state))
    }

    pub(crate) fn state(&self) -> [u8; 8] {
        self.0.to_be_bytes()
    }

    pub fn next_u64(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        self.0 = x;
        x.wrapping_mul(0x2545_f491_4f6c_dd1d)
    }

    /// `Rand.Next(bound)`: `0..bound`.
    pub fn below(&mut self, bound: u32) -> u32 {
        if bound == 0 {
            return 0;
        }
        ((self.next_u64() >> 32) % u64::from(bound)) as u32
    }
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Distribution {
    pub rolls: f64,
    pub is_shop: bool,
    pub max_map: usize,
    pub bags: Option<Box<Distribution>>,
    pub stash_chance: i32,
    pub fill_rand: u32,
    pub skip_default_inventory: bool,
    pub no_auto_age: bool,
    pub ignore_density: bool,
    pub is_trash: bool,
    pub is_worn: bool,
    pub cook_food: bool,
    pub can_burn: bool,
    /// `(item name, weight)` in table order.
    pub items: Vec<(String, f64)>,
    pub junk: Option<Box<Distribution>>,
    pub procedural: bool,
    pub procedural_lists: Vec<ProceduralEntry>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ProceduralEntry {
    pub min: u32,
    pub max: u32,
    pub name: String,
    pub weight: i32,
    pub condition: Option<(Force, Vec<String>)>,
}

#[derive(Debug, Clone, Default)]
struct Room {
    is_shop: bool,
    containers: HashMap<String, Distribution>,
}

#[derive(Debug, Clone, Default)]
pub struct LootTables {
    zones: locations::Zones,
    rooms: HashMap<String, Room>,
    pub(crate) story_bags: HashMap<String, Distribution>,
    upgrades: HashMap<String, Vec<String>>,
    procedural: HashMap<String, Distribution>,
}

/// What happened when the roll asked for an item to be added.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Spawn {
    Added,
    /// The server cannot build this item yet (its class has fields the server
    /// does not write), or the name is not an item. The roll continues.
    Unsupported,
    /// No room left: `tryAddItemToContainer` returned null, and the reference
    /// abandons the rest of this distribution's roll.
    NoRoom,
}

impl LootTables {
    /// Read both table files' text.
    pub fn parse(distributions: &str, procedural: &str) -> Self {
        Self::parse_shared(distributions, procedural, &shared::Lists::default())
    }

    fn parse_shared(distributions: &str, procedural: &str, shared: &shared::Lists) -> Self {
        let mut tables = Self::default();
        if let Some(mut root) = table_after(distributions, "local distributionTable =") {
            shared.resolve(&mut root);
            for (room_name, value) in &root.fields {
                let Value::Table(room) = value else { continue };
                if room.number("rolls").is_some() {
                    tables.story_bags.insert(room_name.clone(), parse_distribution(room));
                    continue;
                }
                let mut parsed = Room {
                    is_shop: room.boolean("isShop").unwrap_or(false),
                    ..Room::default()
                };
                for (container_type, entry) in &room.fields {
                    if let Value::Table(table) = entry {
                        parsed
                            .containers
                            .insert(container_type.clone(), parse_distribution(table));
                    }
                }
                tables.rooms.insert(room_name.clone(), parsed);
            }
        }
        if let Some(mut list) = table_after(procedural, "ProceduralDistributions.list =") {
            shared.resolve(&mut list);
            for (name, value) in &list.fields {
                if let Value::Table(table) = value {
                    tables
                        .procedural
                        .insert(name.clone(), parse_distribution(table));
                }
            }
        }
        tables
    }

    /// IsoWorld triggers OnDistributionMerge before ItemPickerJava.Parse.
    /// Apply the stock direct assignments in source order. A missing target
    /// assigns nil, and an alias can replace an existing room (medicaloffice).
    pub fn with_suburbs(mut self, lua: &str) -> Self {
        for line in lua.lines() {
            let code = line.split("--").next().unwrap_or_default().trim();
            let Some((lhs, rhs)) = code.split_once('=') else { continue };
            let (Some(alias), Some(target)) = (
                lhs.trim().strip_prefix("SuburbsDistributions."),
                rhs.trim().trim_end_matches(';').strip_prefix("SuburbsDistributions."),
            ) else { continue };
            if ![alias, target].iter().all(|s| {
                !s.is_empty() && s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
            }) {
                continue;
            }
            let room = self.rooms.get(target).cloned();
            let bag = self.story_bags.get(target).cloned();
            self.rooms.remove(alias);
            self.story_bags.remove(alias);
            if let Some(room) = room {
                self.rooms.insert(alias.into(), room);
            } else if let Some(bag) = bag {
                self.story_bags.insert(alias.into(), bag);
            }
        }
        self.with_upgrades(lua)
    }

    /// Load the optional child-record distribution from the installed Lua data.
    pub fn with_upgrades(mut self, lua: &str) -> Self {
        if let Some(root) = table_after(lua, "WeaponUpgrades =") {
            for (key, value) in root.fields {
                let Value::Table(row) = value else { continue };
                let names: Vec<_> = row.array.into_iter().filter_map(|v| {
                    if let Value::Str(name) = v { Some(name) } else { None }
                }).collect();
                if !names.is_empty() {
                    self.upgrades.insert(key, names);
                }
            }
        }
        self
    }

    /// Stock draws with replacement. Keep at most one nested record per slot.
    pub(crate) fn populate_children(
        &self,
        catalog: &crate::inventory::ItemCatalog,
        item: nec_proto::item::ItemRecord,
        dist: &Distribution,
        seed: u64,
        new_id: impl FnMut() -> i32,
    ) -> nec_proto::item::ItemRecord {
        if dist.is_trash { return item; }
        self.add_upgrades(catalog, item, seed, false, new_id)
    }

    /// Story extras draw at least one upgrade. Ordinary container loot can
    /// draw zero. Both replace an earlier part in the same slot.
    pub(crate) fn add_upgrades(
        &self,
        catalog: &crate::inventory::ItemCatalog,
        item: nec_proto::item::ItemRecord,
        seed: u64,
        story: bool,
        mut new_id: impl FnMut() -> i32,
    ) -> nec_proto::item::ItemRecord {
        if self.upgrades.is_empty() { return item; }
        let Some(info) = catalog.info(item.registry_id()) else { return item };
        let key = info.full_type.rsplit('.').next().unwrap_or_default();
        let Some(row) = self.upgrades.get(key) else { return item };
        let Some(mut tail) = item.weapon() else { return item };
        let mut rng = Rng::new(seed ^ (item.id() as u64).rotate_left(17));
        for _ in 0..(u32::from(story) + rng.below(row.len() as u32)) {
            let name = &row[rng.below(row.len() as u32) as usize];
            let Some(reg) = catalog.lookup(name) else { continue };
            let Some(child) = catalog.build(reg, new_id(), seed) else { continue };
            let Some(script) = catalog.part_script(&child) else { continue };
            let Some(slot) = &script.slot else { continue };
            if let Some(pos) = tail.attachments.iter().position(|old| {
                catalog.part_script(old).is_some_and(|s| s.slot.as_ref() == Some(slot))
            }) {
                let old = tail.attachments.remove(pos);
                if let Some(previous) = catalog.part_script(&old) {
                    crate::item_build::adjust_part_fields(&mut tail, previous, false);
                }
            }
            crate::item_build::adjust_part_fields(&mut tail, script, true);
            tail.attachments.push(child);
        }
        item.with_weapon(&tail).unwrap_or(item)
    }

    pub fn upgrade_count(&self) -> usize {
        self.upgrades.len()
    }

    pub(crate) fn allows_stash(&self, room: Option<&str>, dist: &Distribution, corpse: bool) -> bool {
        corpse || dist.is_trash || (!dist.is_shop && !room.and_then(|r| self.rooms.get(r)).is_some_and(|r| r.is_shop))
    }

    pub(crate) fn has_exact_container(&self, room: &str, kind: &str) -> bool {
        self.rooms.get(room).is_some_and(|r| r.containers.contains_key(kind))
    }

    pub(crate) fn stash_bag(&self, table: &str, item: &str, fallback: Option<&str>) -> Option<&Distribution> {
        let containers = &self.rooms.get(table)?.containers;
        containers.get(item).or_else(|| containers.get(fallback?))
    }

    pub fn is_shop(&self, name: &str) -> bool {
        self.rooms.get(name).is_some_and(|room| room.is_shop)
    }

    pub fn room_count(&self) -> usize {
        self.rooms.len()
    }

    pub fn procedural_count(&self) -> usize {
        self.procedural.len()
    }

    /// The distribution that decides a container's contents:
    /// `ItemPickerJava.fillContainerInternal`, for a container on a map square.
    /// The result is the list of distributions to roll, in order.
    pub fn distributions_for(
        &self,
        room: Option<&str>,
        container_type: &str,
    ) -> Vec<&Distribution> {
        let all = self.rooms.get("all");
        let named = room.and_then(|name| self.rooms.get(name));
        let generic = !NO_GENERIC.contains(&container_type);
        // The room whose `all` / type / `other` entries are rolled.
        let chosen = match named {
            Some(room_dist) => {
                let has_entry = room_dist.containers.contains_key(container_type)
                    || (generic && room_dist.containers.contains_key("other"))
                    || room_dist.containers.contains_key("all");
                if has_entry {
                    room_dist
                } else {
                    match all {
                        Some(all) => all,
                        None => return Vec::new(),
                    }
                }
            }
            None => match all {
                Some(all) => all,
                None => return Vec::new(),
            },
        };
        let mut out = Vec::new();
        if let Some(dist) = chosen.containers.get("all") {
            out.push(dist);
        }
        let by_type = chosen
            .containers
            .get(container_type)
            .or_else(|| generic.then(|| chosen.containers.get("other")).flatten());
        if let Some(dist) = by_type {
            out.push(dist);
        }
        out
    }

    /// Roll a container's loot. `add` is asked to put each spawned item name into
    /// the container and says whether it worked.
    pub fn fill(
        &self,
        room: Option<&str>,
        container_type: &str,
        rng: &mut Rng,
        add: &mut dyn FnMut(&str, &Distribution) -> Spawn,
    ) {
        self.fill_scaled(room, container_type, rng, Roll::unmodified(1.0), add);
    }

    pub(crate) fn outfit_distribution(&self, name: Option<&str>) -> Option<&Distribution> {
        self.rooms.get("all")?.containers.get(&format!("Outfit_{}", name?))
    }

    pub fn fill_scaled(
        &self,
        room: Option<&str>,
        container_type: &str,
        rng: &mut Rng,
        scale: Roll<'_>,
        add: &mut dyn FnMut(&str, &Distribution) -> Spawn,
    ) {
        self.fill_room(room, container_type, rng, scale, None, add)
    }

    pub(crate) fn fill_room(
        &self,
        room: Option<&str>,
        container_type: &str,
        rng: &mut Rng,
        scale: Roll<'_>,
        mut counts: Option<&mut HashMap<String, u32>>,
        add: &mut dyn FnMut(&str, &Distribution) -> Spawn,
    ) {
        let distributions = if matches!(container_type, "inventorymale" | "inventoryfemale") {
            // ItemPickerJava.fillContainerInternal uses only the global outfit
            // and sex lists for bodies, even inside a named room.
            let Some(all) = self.rooms.get("all") else { return };
            let outfit = self.outfit_distribution(room);
            let mut lists = Vec::new();
            if let Some(dist) = outfit {
                lists.push(dist);
            }
            if !outfit.is_some_and(|d| d.skip_default_inventory) {
                lists.extend(all.containers.get(container_type));
            }
            lists
        } else {
            self.distributions_for(room, container_type)
        };
        for dist in distributions {
            if dist.procedural {
                self.roll_procedural(dist, rng, scale, counts.as_deref_mut(), add);
            } else {
                if let Some(junk) = &dist.junk {
                    roll(junk, rng, scale, add, true);
                }
                roll(dist, rng, scale, add, false);
            }
        }
    }

    /// The last matching tile rule replaces the weighted pool. The tile
    /// may belong to another object on the source square, e.g. a register.
    fn roll_procedural(
        &self,
        dist: &Distribution,
        rng: &mut Rng,
        scale: Roll<'_>,
        counts: Option<&mut HashMap<String, u32>>,
        add: &mut dyn FnMut(&str, &Distribution) -> Spawn,
    ) {
        // ItemPickerJava.rollItemInternal samples the parent before choosing
        // a procedural list. The chosen list's own density flag is not consulted.
        let density = scale.density(dist, rng);
        // A tile match clears earlier requirements, but a later min=1
        // list may still join it (notably the police storage locker).
        let mut required = Vec::new();
        let mut normal = Vec::new();
        for entry in &dist.procedural_lists {
            let count = counts.as_ref().map(|m| m.get(&entry.name).copied().unwrap_or(0));
            let (pool, weight) = if let Some((kind, names)) = &entry.condition {
                if (*kind == Force::Zones && count.is_some_and(|n| n >= entry.max))
                    || !scale.location.is_some_and(|matches| matches(*kind, names))
                {
                    continue;
                }
                required.clear();
                (&mut required, -1)
            } else if count == Some(0) && entry.min == 1 {
                (&mut required, entry.weight.max(1))
            } else if count.is_none_or(|n| n < entry.max) {
                (&mut normal, entry.weight.max(1))
            } else {
                continue;
            };
            // Stock maps are keyed by list name. A duplicate replaces its weight.
            if let Some(i) = pool.iter().position(|(e, _): &(&ProceduralEntry, i32)| e.name == entry.name) {
                pool[i] = (entry, weight);
            } else {
                pool.push((entry, weight));
            }
        }
        let mut candidates = if required.is_empty() { normal } else { required };
        if candidates.is_empty() {
            return;
        }
        if candidates.len() > 1 && candidates.iter().any(|(_, w)| *w < 0) {
            // With a -1 sentinel, iteration order affects even the probability.
            // Match Java String.hashCode and HashMap bucket order for mixed lists.
            let mask = ((candidates.len() * 4).div_ceil(3).next_power_of_two().max(16) - 1) as u32;
            candidates.sort_by_key(|(entry, _)| {
                let h = entry.name.encode_utf16().fold(0u32, |h, c| h.wrapping_mul(31).wrapping_add(c as u32));
                (h ^ (h >> 16)) & mask
            });
        }
        let total: i32 = candidates.iter().map(|(_, weight)| weight).sum();
        let chosen = if total == -1 {
            Some(candidates[rng.below(candidates.len() as u32) as usize].0)
        } else {
            let mut pick = if total == 0 { 0 } else { rng.below(total as u32) as i32 };
            candidates.into_iter().find_map(|(entry, weight)| {
                pick -= weight;
                (pick < 0).then_some(entry)
            })
        };
        let Some(entry) = chosen else { return };
        if let Some(list) = self.procedural.get(&entry.name) {
            if let Some(counts) = counts {
                *counts.entry(entry.name.clone()).or_default() += 1;
            }
            if let Some(junk) = &list.junk {
                roll(junk, rng, scale, add, true);
            }
            roll_with_density(list, rng, scale, add, false, density);
        }
    }
}

/// `doRollItemInternal`: `rolls` passes over every item; each spawns with
/// probability `weight * 100 / 10000`, a junk list 1.4 times as often.
pub(crate) fn roll(
    dist: &Distribution,
    rng: &mut Rng,
    scale: Roll<'_>,
    add: &mut dyn FnMut(&str, &Distribution) -> Spawn,
    junk: bool,
) {
    let density = if junk { 0. } else { scale.density(dist, rng) };
    roll_with_density(dist, rng, scale, add, junk, density);
}

fn roll_with_density(
    dist: &Distribution,
    rng: &mut Rng,
    scale: Roll<'_>,
    add: &mut dyn FnMut(&str, &Distribution) -> Spawn,
    junk: bool,
    density: f32,
) {
    // ItemPickerJava stores rolls as float, multiplies by a sandbox
    // double, then truncates to int and guarantees one pass per list.
    let rolls = ((f64::from(dist.rolls as f32) * scale.scale) as i32).max(1);
    for _ in 0..rolls {
        for (name, weight) in &dist.items {
            let chance = match scale.policy {
                Some((policy, catalog)) => policy.chance(catalog, name, *weight as f32, junk, density),
                None => *weight as f32 * if junk { 140.0 } else { 100.0 },
            };
            if (rng.below(10_000) as f32) < chance && add(name, dist) == Spawn::NoRoom {
                return;
            }
        }
    }
}

fn parse_distribution(table: &Table) -> Distribution {
    let mut dist = Distribution {
        // ExtractContainersFromLua truncates before applying RollsMultiplier.
        rolls: f64::from(table.number("rolls").unwrap_or(1.0) as i32),
        is_trash: table.boolean("isTrash").unwrap_or(false),
        is_worn: table.boolean("isWorn").unwrap_or(false),
        cook_food: table.boolean("cookFood").unwrap_or(false),
        can_burn: table.boolean("canBurn").unwrap_or(false),
        // ExtractContainersFromLua returns early for procedural containers.
        ignore_density: table.boolean("procedural").is_none() && table.boolean("ignoreZombieDensity").unwrap_or(false),
        is_shop: table.boolean("isShop").unwrap_or(false),
        skip_default_inventory: table.boolean("defaultInventoryLoot") == Some(false),
        max_map: table.number("maxMap").unwrap_or_default() as usize,
        bags: table.table("bags").map(|v| Box::new(parse_distribution(v))),
        fill_rand: table.number("fillRand").unwrap_or_default() as u32,
        stash_chance: table.number("stashChance").unwrap_or_default() as i32,
        no_auto_age: table.boolean("noAutoAge").unwrap_or(false),
        procedural: table.boolean("procedural").unwrap_or(false),
        ..Default::default()
    };
    if let Some(items) = table.table("items") {
        for pair in items.array.chunks(2) {
            if let [Value::Str(name), Value::Number(weight)] = pair {
                dist.items.push((name.clone(), *weight));
            }
        }
    }
    if let Some(junk) = table.table("junk") {
        dist.junk = Some(Box::new(parse_distribution(junk)));
    }
    if let Some(list) = table.table("procList") {
        for entry in &list.array {
            let Value::Table(entry) = entry else { continue };
            let Some(name) = entry.string("name") else {
                continue;
            };
            dist.procedural_lists.push(ProceduralEntry {
                min: entry.number("min").unwrap_or(0.0) as u32,
                max: entry.number("max").unwrap_or(99.0) as u32,
                name: name.to_owned(),
                weight: entry.number("weightChance").unwrap_or(1.0) as i32,
                condition: Force::parse(entry),
            });
        }
    }
    dist
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stash_bag_prefers_exact_type_before_container_fallback() {
        let tables = LootTables::parse(
            "local distributionTable = { cache = { Satchel = { rolls = 2 }, FoodBox = { rolls = 4 } } }",
            "",
        );
        let get = |kind, fallback| tables.stash_bag("cache", kind, fallback).map(|d| d.rolls);
        assert_eq!(get("Satchel", Some("FoodBox")), Some(2.0));
        assert_eq!(get("Other", Some("FoodBox")), Some(4.0));
        assert_eq!(get("Other", None), None);
        assert_eq!(get("Other", Some("other")), None);
    }

    const DISTRIBUTIONS: &str = r#"
Distributions = Distributions or {};
local distributionTable = {
    all = {
        crate = { rolls = 1, items = { "Hammer", 100 } },
        shelves = { procedural = true, procList = {
            { name = "Tools", weightChance = 3 },
            { name = "Forced", weightChance = 50, forceForTiles = "a_1" },
        } },
    },
    kitchen = {
        counter = { rolls = 2, items = { "Fork", 100, "Spoon", 0 }, junk = { rolls = 1, items = { "Rag", 50 } } },
        other = { rolls = 1, items = { "Plate", 100 } },
    },
    bathroom = {
        bin = { rolls = 1, items = { "Tissue", 100 } },
        other = { rolls = 1, items = { "Soap", 100 } },
    },
    storage = {
        all = { rolls = 1, items = { "Box", 100 } },
    },
}
SuburbsDistributions = distributionTable;
"#;

    const PROCEDURAL: &str = r#"
ProceduralDistributions = {};
ProceduralDistributions.list = {
    Tools = { rolls = 1, items = { "Screwdriver", 100, "Saw", 0 }, junk = { rolls = 1, items = { "Nail", 100 } } },
    Forced = { rolls = 1, items = { "Gold", 100 } },
}
"#;

    fn tables() -> LootTables {
        LootTables::parse(DISTRIBUTIONS, PROCEDURAL)
    }

    fn drawn(room: Option<&str>, kind: &str, seed: u64) -> Vec<String> {
        let mut out = Vec::new();
        tables().fill(room, kind, &mut Rng::new(seed), &mut |name, _| {
            out.push(name.to_owned());
            Spawn::Added
        });
        out
    }

    #[test]
    fn installed_nested_loot_rows_round_trip_and_skip_trash() {
        let media = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
        let loot = crate::load_loot(&media);
        let scripts = crate::scripts::scan(&media.join("scripts")).unwrap();
        let catalog = crate::inventory::ItemCatalog::from_scripts(&scripts);
        assert_eq!(loot.upgrades.len(), 10);
        let mut next = 100;
        let mut multi = 0;
        for (key, row) in &loot.upgrades {
            let reg = catalog.lookup(key).expect("installed parent");
            let base = catalog.build(reg, 10, 42).expect("constructible parent");
            let dist = Distribution { is_trash: true, ..Default::default() };
            let skipped = loot.populate_children(&catalog, base.clone(), &dist, 42, || panic!());
            assert_eq!(skipped.as_bytes(), base.as_bytes());
            let mut saw_empty = false;
            let mut saw_children = false;
            for seed in 1..=64 {
                let item = loot.populate_children(&catalog, base.clone(), &Distribution::default(), seed, || {
                    next += 1;
                    next
                });
                let tail = item.weapon().unwrap();
                assert!(tail.attachments.len() < row.len());
                let mut slots = std::collections::HashSet::new();
                for child in &tail.attachments {
                    let info = catalog.info(child.registry_id()).unwrap();
                    assert!(row.iter().any(|name| catalog.lookup(name) == Some(child.registry_id())));
                    assert!(slots.insert(info.script.weapon_part.slot.as_deref().unwrap()));
                    assert!(child.id() > 100 && child.id() <= next);
                }
                saw_empty |= tail.attachments.is_empty();
                saw_children |= !tail.attachments.is_empty();
                multi += usize::from(tail.attachments.len() > 1);
            }
            assert!(saw_empty && saw_children, "distribution {key}");
        }
        assert!(next > 100);
        assert!(multi > 0, "missing multi-child generated records");
    }

    #[test]
    fn procedural_density_uses_parent_before_list_selection_and_skips_junk() {
        let tables = LootTables::parse(
            &DISTRIBUTIONS.replace("procedural = true", "procedural = true, ignoreZombieDensity = true"),
            &PROCEDURAL.replace("Tools = { rolls", "Tools = { ignoreZombieDensity = true, rolls")
                .replace(r#""Nail", 100"#, r#""Nail", 0"#),
        );
        assert!(tables.procedural["Tools"].ignore_density);
        let mut policy = rates::Policy::default();
        policy.configure(&crate::population::Sandbox::parse("VERSION = 6, ZombiePopLootEffect = 20,"), true);
        let catalog = crate::inventory::ItemCatalog::default();
        let scale = Roll { policy: Some((&policy, &catalog)), intensity: Some(255), ..Roll::unmodified(1.) };
        let mut rng = Rng::new(827);
        let mut bonus = 0;
        for _ in 0..10_000 {
            tables.fill_scaled(None, "shelves", &mut rng, scale, &mut |name, _| {
                assert_ne!(name, "Nail");
                bonus += usize::from(name == "Saw");
                Spawn::Added
            });
        }
        assert!((90..240).contains(&bonus), "{bonus}");
    }

    #[test]
    fn square_tiles_override_the_weighted_pool_in_declaration_order() {
        let tables = LootTables::parse(&DISTRIBUTIONS.replace(
            r#"forceForTiles = "a_1" }"#,
            r#"forceForTiles = "a_1; b_2" }, { name = "Tools", forceForTiles = "c_3" }"#,
        ), PROCEDURAL);
        for (sprites, expected) in [
            (vec!["counter"], vec!["Nail", "Screwdriver"]),
            (vec!["counter", "b_2"], vec!["Gold"]),
            (vec!["c_3", "a_1"], vec!["Nail", "Screwdriver"]),
        ] {
            let mut out = Vec::new();
            let matches = |_, names: &[String]| names.iter().any(|s| sprites.contains(&s.as_str()));
            let settings = Roll { location: Some(&matches), ..Roll::unmodified(1.0) };
            tables.fill_scaled(None, "shelves", &mut Rng::new(1), settings, &mut |name, _| {
                out.push(name.to_owned());
                Spawn::Added
            });
            assert_eq!(out, expected);
        }
    }

    #[test]
    fn the_tables_parse_into_rooms_and_lists() {
        let tables = tables();
        assert_eq!(tables.room_count(), 4);
        assert_eq!(tables.procedural_count(), 2);
    }

    #[test]
    fn rolls_multiplier_truncates_each_list_and_keeps_a_one_pass_minimum() {
        let tables = LootTables::parse(&DISTRIBUTIONS.replace("rolls = 2,", "rolls = 2.9,"), PROCEDURAL);
        for (scale, regular, single) in [(0.1, 1, 1), (1.75, 3, 1), (2.5, 5, 2), (100.0, 200, 100)] {
            let mut names = Vec::new();
            tables.fill_scaled(Some("kitchen"), "counter", &mut Rng::new(1), Roll::unmodified(scale), &mut |name, _| {
                names.push(name.to_owned());
                Spawn::Added
            });
            assert_eq!(names.iter().filter(|n| *n == "Fork").count(), regular);
            names.clear();
            tables.fill_scaled(None, "shelves", &mut Rng::new(1), Roll::unmodified(scale), &mut |name, _| {
                names.push(name.to_owned());
                Spawn::Added
            });
            assert_eq!(names.len(), single * 2);
            assert!(names[..single].iter().all(|n| n == "Nail"));
            assert!(names[single..].iter().all(|n| n == "Screwdriver"));
            let mut count = 0;
            let dist = tables.distributions_for(None, "crate")[0];
            vehicles::VehicleLoot::fill(dist, &mut Rng::new(1), Roll::unmodified(scale), |_, _| {
                count += 1;
                Spawn::Added
            });
            assert_eq!(count, single);
        }
    }

    #[test]
    fn a_weight_is_a_percentage_chance_per_item_per_roll() {
        // 100 always spawns, 0 never does; with `rolls = 2` the item appears twice.
        let counter = drawn(Some("kitchen"), "counter", 1);
        assert_eq!(counter.iter().filter(|name| *name == "Fork").count(), 2);
        assert!(!drawn(Some("kitchen"), "counter", 1).contains(&"Spoon".to_owned()));
        // Nothing is "picked by weight": two 100-weight items both spawn.
        let both = LootTables::parse(
            "local distributionTable = { all = { x = { rolls = 1, items = { 'A', 100, 'B', 100 } } } }",
            "",
        );
        let mut got = Vec::new();
        both.fill(None, "x", &mut Rng::new(5), &mut |n, _| {
            got.push(n.to_owned());
            Spawn::Added
        });
        assert_eq!(got, ["A", "B"]);
    }

    #[test]
    fn a_junk_list_is_rolled_before_the_main_list() {
        let items = drawn(Some("kitchen"), "counter", 1);
        // `Rag` has weight 50 * 1.4 = 70%: depends on the seed, but when present
        // it comes first.
        if let Some(rag) = items.iter().position(|name| name == "Rag") {
            assert_eq!(rag, 0);
        }
        assert!(items.contains(&"Fork".to_owned()));
    }

    #[test]
    fn a_room_without_the_container_falls_back_to_other() {
        assert_eq!(drawn(Some("kitchen"), "sidetable", 1), ["Plate"]);
        // `bin` is in NO_GENERIC: the kitchen has no `bin`, so it does not use
        // `other`, and the room's entry set is empty for it: falls to `all`.
        assert_eq!(drawn(Some("kitchen"), "bin", 1), Vec::<String>::new());
        assert_eq!(drawn(Some("bathroom"), "bin", 1), ["Tissue"]);
    }

    #[test]
    fn an_unknown_or_missing_room_uses_the_all_table() {
        assert_eq!(drawn(None, "crate", 1), ["Hammer"]);
        assert_eq!(drawn(Some("nowhere"), "crate", 1), ["Hammer"]);
    }

    #[test]
    fn a_rooms_all_entry_is_rolled_as_well_as_its_container() {
        assert_eq!(drawn(Some("storage"), "crate", 1), ["Box"]);
    }

    #[test]
    fn a_procedural_container_rolls_one_unconditional_list() {
        // The conditional `Forced` list can never be chosen; `Tools` always is.
        for seed in 0..20 {
            let items = drawn(None, "shelves", seed);
            assert!(!items.contains(&"Gold".to_owned()));
            assert_eq!(items, ["Nail", "Screwdriver"], "junk first, seed {seed}");
        }
    }

    #[test]
    fn the_same_seed_gives_the_same_loot_and_another_seed_can_differ() {
        let dist = LootTables::parse(
            "local distributionTable = { all = { x = { rolls = 4, items = { 'A', 30, 'B', 30, 'C', 30 } } } }",
            "",
        );
        let run = |seed| {
            let mut got = Vec::new();
            dist.fill(None, "x", &mut Rng::new(seed), &mut |n, _| {
                got.push(n.to_owned());
                Spawn::Added
            });
            got
        };
        assert_eq!(run(7), run(7));
        assert!((0..50).any(|seed| run(seed) != run(7)));
    }

    #[test]
    fn no_room_abandons_the_rest_of_the_roll() {
        let mut calls = 0;
        tables().fill(Some("kitchen"), "counter", &mut Rng::new(1), &mut |_, _| {
            calls += 1;
            Spawn::NoRoom
        });
        // The junk list's first spawn fails and ends that list; the main list
        // then tries once and fails too. It does not keep rolling after either.
        assert!(calls <= 2, "{calls}");
    }

    #[test]
    fn installed_dresser_key_draws_follow_stock_rates_before_building_quota() {
        let media = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
        let loot = crate::load_loot(&media);
        let scripts = crate::scripts::scan(&media.join("scripts")).unwrap();
        let catalog = crate::inventory::ItemCatalog::from_scripts(&scripts);
        let mut keys = loot.procedural["BedroomDresser"].clone();
        keys.items.retain(|(name, _)| name == "Key1");
        assert_eq!(keys.items, vec![("Key1".to_owned(), 2.0); 3]);
        assert_eq!(keys.rolls, 4.);
        for (rate, selector, expected) in [(0., 4, 0), (0.4, 4, 960), (0.4, 6, 1920), (4., 4, 9600)] {
            let config = format!("VERSION = 6, Zombies = {selector}, KeyLootNew = {rate}, ZombieConfig = {{ PopulationMultiplier = 1.0, }},");
            let mut policy = rates::Policy::default();
            policy.configure(&crate::population::Sandbox::parse(&config), true);
            let settings = Roll { policy: Some((&policy, &catalog)), ..Roll::unmodified(1.) };
            let mut rng = Rng::new(827);
            let mut hits = 0i32;
            for _ in 0..10_000 {
                roll(&keys, &mut rng, settings, &mut |_, _| {
                    hits += 1;
                    Spawn::Added
                }, false);
            }
            eprintln!("rate={rate} selector={selector}: {hits} of 120000");
            assert!((hits - expected).abs() <= (5. * (expected as f32).sqrt()) as i32);
        }
    }

    #[test]
    fn chances_follow_the_percentage() {
        let dist = LootTables::parse(
            "local distributionTable = { all = { x = { rolls = 1, items = { 'A', 25 } } } }",
            "",
        );
        let mut hits = 0;
        let mut rng = Rng::new(99);
        for _ in 0..4_000 {
            dist.fill(None, "x", &mut rng, &mut |_, _| {
                hits += 1;
                Spawn::Added
            });
        }
        // 25% of 4000 = 1000, with comfortable slack.
        assert!((850..1150).contains(&hits), "{hits}");
    }
}
