//! Compile the installed stock forage tables before the game loop starts.

use crate::inventory::ItemCatalog;
use crate::loot::Rng;
use mlua::{ChunkMode, Function, Lua, LuaOptions, StdLib, Table, Value};
use std::collections::BTreeMap;
use std::fs;
use std::io;
use std::path::Path;

#[derive(Default)]
pub struct Definitions {
    pub zones: BTreeMap<String, ZoneDefinition>,
    pub categories: BTreeMap<String, CategoryDefinition>,
    pub items: BTreeMap<String, ItemDefinition>,
    pub trap_sizes: BTreeMap<String, Vec<(u32, u32)>>,
    pub affinities: BTreeMap<String, Vec<String>>,
}

pub struct ZoneDefinition {
    pub density_min: f64,
    pub density_max: f64,
    pub refill_percent: f64,
    pub abundance_setting: String,
}

pub struct CategoryDefinition {
    pub odds: Odds,
    pub focus_perk: String,
    pub focus_level: u8,
    pub focus_chance_min: f64,
    pub focus_chance_max: f64,
    pub affinity_create_chance: f64,
    pub affinity_move_chance: f64,
}

pub struct ItemDefinition {
    pub registry_id: i16,
    pub odds: Odds,
    pub categories: Vec<String>,
    pub skill: u8,
    pub perks: Vec<String>,
    pub spawn: Vec<Spawn>,
    min_count: u32,
    max_count: u32,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Spawn {
    Poison {
        chance: u32,
        power: (u32, u32),
        detection: i8,
    },
    RandomAge,
    WorldAge,
    WildFood,
    WildCrop {
        registry: i16,
        chance: u32,
        amount: u32,
    },
    JunkWeapon,
    Generic,
    Clothing,
    DeadAnimal,
}

pub struct Odds {
    zones: BTreeMap<String, f64>,
    months: [f64; 12],
    rain: f64,
    puddles: f64,
    snow: f64,
    night: f64,
}

#[derive(Clone, Copy)]
pub struct Conditions {
    /// Month 1–12 in the server's world clock.
    pub month: u8,
    pub rain: f64,
    pub puddles: f64,
    pub snow: f64,
}

impl Definitions {
    pub fn load(media: &Path, items: &ItemCatalog) -> io::Result<Self> {
        let invalid =
            |error: mlua::Error| io::Error::new(io::ErrorKind::InvalidData, error.to_string());
        let directory = media.join("lua/shared/Foraging");
        if !directory.join("forageSystem.lua").is_file() {
            return Ok(Self::default());
        }
        let lua = Lua::new_with(
            StdLib::TABLE | StdLib::STRING | StdLib::MATH,
            LuaOptions::default(),
        )
        .map_err(invalid)?;
        lua.set_memory_limit(32 * 1024 * 1024).map_err(invalid)?;
        for name in ["dofile", "load", "loadfile", "loadstring"] {
            lua.globals().set(name, Value::Nil).map_err(invalid)?;
        }
        lua.scope(|scope| {
            lua.globals().set(
                "necrodItemWeight",
                scope.create_function(|_, name: String| {
                    let info = items.lookup(&name).and_then(|id| items.info(id));
                    Ok(info
                        .filter(|info| !info.script.obsolete)
                        .map(|info| info.script.weight))
                })?,
            )?;
            compile(&lua, media, &directory, items)
        })
        .map_err(invalid)
    }

    pub fn roll<'a>(
        &'a self,
        zone: &str,
        conditions: Conditions,
        focus: Option<&str>,
        rng: &mut Rng,
    ) -> Option<(&'a str, &'a str, &'a ItemDefinition, u32)> {
        let category = match focus {
            Some(focus) => self.categories.get_key_value(focus)?.0.as_str(),
            None => weighted(
                self.categories
                    .iter()
                    .map(|(name, def)| (name.as_str(), def.odds.weight(zone, conditions))),
                rng,
            )?,
        };
        let (name, def) = weighted(
            self.items
                .iter()
                .filter(|(_, def)| def.categories.iter().any(|entry| entry == category))
                .map(|(name, def)| ((name, def), def.odds.weight(zone, conditions))),
            rng,
        )?;
        let count = if def.min_count == def.max_count {
            def.min_count
        } else {
            // Stock calls an exclusive upper bound, then adds one.
            def.min_count + 1 + rng.below(def.max_count - def.min_count)
        };
        Some((name.as_str(), category, def, count))
    }
}

impl Odds {
    fn read(def: &Table) -> mlua::Result<Self> {
        let zones = def
            .get::<Table>("zones")?
            .pairs()
            .collect::<mlua::Result<_>>()?;
        let valid = def.get::<Table>("validMonths")?;
        let mut months = [0.0; 12];
        for (index, value) in months.iter_mut().enumerate() {
            *value = valid.get::<Option<f64>>(index + 1)?.unwrap_or(0.0);
        }
        Ok(Self {
            zones,
            months,
            rain: def.get("rainChance")?,
            puddles: def.get("hasRainedChance")?,
            snow: def.get("snowChance")?,
            night: def.get("nightChance")?,
        })
    }

    fn weight(&self, zone: &str, conditions: Conditions) -> f64 {
        let base = self.zones.get(zone).copied().unwrap_or(0.0);
        let month = usize::from(conditions.month.wrapping_sub(1));
        let seasonal = self.months.get(month).copied().unwrap_or(0.0);
        let weather = (100.0
            + self.rain * conditions.rain
            + self.puddles * conditions.puddles
            + self.snow * conditions.snow)
            / 100.0;
        // processEntries passes the string from getTimeOfDay into a boolean check
        // in getTimeOfDayBonus. Stock consequently uses nightChance in these rolls.
        (base * seasonal * weather * (100.0 + self.night) / 100.0).max(0.0)
    }
}

fn weighted<T>(entries: impl Iterator<Item = (T, f64)>, rng: &mut Rng) -> Option<T> {
    let mut total = 0.0;
    let entries: Vec<_> = entries
        .filter_map(|(value, weight)| {
            if weight <= 0.0 {
                return None;
            }
            total += weight;
            Some((value, total))
        })
        .collect();
    let random = (rng.next_u64() >> 11) as f64 / (1_u64 << 53) as f64;
    let roll = total * random;
    entries
        .into_iter()
        .find_map(|(value, limit)| (roll < limit).then_some(value))
}

fn compile(
    lua: &Lua,
    media: &Path,
    directory: &Path,
    catalog: &ItemCatalog,
) -> mlua::Result<Definitions> {
    // The catalog initializer needs script metadata, event registration and a visual
    // texture placeholder. The Lua state is discarded after compiling these tables.
    lua.load(
        r#"
        function require(name)
            assert(name == "Foraging/forageSystem" or name == "Foraging/forageDefinitions", name)
        end
        function log() end
        function isServer() return true end
        function getTexture() return nil end
        DebugType = {}
        Events = { OnLoadedMapZones = { Add = log }, OnItemFound = { Add = log } }
        local itemClass = {
            getIcon = function() return "" end,
            getIconsForTexture = function() return nil end,
            getObsolete = function() return false end,
            getActualWeight = function(self) return self.weight end,
            setCanBeForaged = log, addForageFocusCategory = log, clearForageFocusCategories = log
        }
        local function findItem(_, name)
            local weight = necrodItemWeight(name)
            if weight then return setmetatable({ weight = weight }, { __index = itemClass }) end
        end
        ScriptManager = { instance = { getItem = findItem, FindItem = findItem } }
        function instanceItem(name) return findItem(nil, name) end
    "#,
    )
    .exec()?;
    for file in [
        "forageSystem.lua",
        "forageDefinitions.lua",
        "forageCategories.lua",
        "forageZones.lua",
        "scavenges.lua",
    ] {
        exec_file(lua, &directory.join(file))?;
    }
    let mut categories = fs::read_dir(directory.join("Categories"))
        .map_err(mlua::Error::external)?
        .map(|entry| entry.map(|file| file.path()))
        .collect::<io::Result<Vec<_>>>()
        .map_err(mlua::Error::external)?;
    categories.sort_unstable();
    for file in categories
        .into_iter()
        .filter(|file| file.extension().is_some_and(|ext| ext == "lua"))
    {
        exec_file(lua, &file)?;
    }
    lua.load(
        r#"
        forageSystem.itemBlacklist = { contains = function() return false end }
        forageSystem.populateCatDefs()
        forageSystem.populateZoneDefs()
        forageSystem.populateMixedZoneCategories()
        forageSystem.populateScavengeDefs()
        forageSystem.populateItemDefs()
    "#,
    )
    .exec()?;
    let system = lua.globals().get::<Table>("forageSystem")?;
    let mut definitions = Definitions::default();
    let trap_defs = media.join("lua/server/Traps/TrapDefinition.lua");
    if trap_defs.is_file() {
        exec_file(lua, &trap_defs)?;
        for definition in lua
            .globals()
            .get::<Table>("TrapAnimals")?
            .sequence_values::<Table>()
        {
            let definition = definition?;
            let Some(name) = definition.get::<Option<String>>("item")? else {
                continue;
            };
            let min = definition.get::<u32>("minSize")?;
            let max = definition.get::<u32>("maxSize")?;
            definitions
                .trap_sizes
                .entry(name)
                .or_default()
                .push((min, max));
        }
    }
    for entry in system.get::<Table>("zoneDefs")?.pairs::<String, Table>() {
        let (name, def) = entry?;
        definitions.zones.insert(
            name,
            ZoneDefinition {
                density_min: def.get("densityMin")?,
                density_max: def.get("densityMax")?,
                refill_percent: def.get("refillPercent")?,
                abundance_setting: def.get("abundanceSetting")?,
            },
        );
    }
    for entry in system.get::<Table>("catDefs")?.pairs::<String, Table>() {
        let (name, def) = entry?;
        if let Some(sprites) = def.get::<Option<Table>>("spriteAffinities")? {
            for sprite in sprites.sequence_values::<String>() {
                definitions
                    .affinities
                    .entry(sprite?)
                    .or_default()
                    .push(name.clone());
            }
        }
        definitions.categories.insert(
            name,
            CategoryDefinition {
                odds: Odds::read(&def)?,
                focus_perk: def.get("identifyCategoryPerk")?,
                focus_level: def.get("identifyCategoryLevel")?,
                focus_chance_min: def.get("focusChanceMin")?,
                focus_chance_max: def.get("focusChanceMax")?,
                affinity_create_chance: def.get("chanceToCreateIcon")?,
                affinity_move_chance: def.get("chanceToMoveIcon")?,
            },
        );
    }
    for entry in system.get::<Table>("itemDefs")?.pairs::<String, Table>() {
        let (name, def) = entry?;
        let Some(registry_id) = catalog.lookup(&name) else {
            continue;
        };
        let min_count = def.get::<u32>("minCount")?;
        let max_count = def.get::<u32>("maxCount")?.max(min_count);
        let spawn = spawn_functions(&system, &def, &name, catalog)?;
        definitions.items.insert(
            name,
            ItemDefinition {
                registry_id,
                odds: Odds::read(&def)?,
                categories: sequence(&def, "categories")?,
                skill: def.get("skill")?,
                perks: sequence(&def, "perks")?,
                spawn,
                min_count,
                max_count,
            },
        );
    }
    Ok(definitions)
}

fn spawn_functions(
    system: &Table,
    def: &Table,
    name: &str,
    catalog: &ItemCatalog,
) -> mlua::Result<Vec<Spawn>> {
    let mut rules = Vec::new();
    for callback in def
        .get::<Table>("spawnFuncs")?
        .sequence_values::<Function>()
    {
        let callback = callback?.to_pointer();
        let named = |key| -> mlua::Result<bool> {
            Ok(system.get::<Function>(key)?.to_pointer() == callback)
        };
        let rule = if named("doPoisonItemSpawn")? {
            Spawn::Poison {
                chance: def.get("poisonChance")?,
                power: (def.get("poisonPowerMin")?, def.get("poisonPowerMax")?),
                detection: def.get("poisonDetectionLevel")?,
            }
        } else if named("doRandomAgeSpawn")? {
            Spawn::RandomAge
        } else if named("doWorldAgeSpawn")? {
            Spawn::WorldAge
        } else if named("doWildFoodSpawn")? {
            Spawn::WildFood
        } else if named("doWildCropSpawn")? {
            let Some(seed) = system
                .get::<Table>("seedTable")?
                .get::<Option<Table>>(name)?
            else {
                continue;
            };
            let seed_type = seed.get::<String>("type")?;
            let Some(registry) = catalog.lookup(&seed_type) else {
                continue;
            };
            Spawn::WildCrop {
                registry,
                chance: seed.get("chance")?,
                amount: seed.get("amount")?,
            }
        } else if named("doJunkWeaponSpawn")? {
            Spawn::JunkWeapon
        } else if named("doGenericItemSpawn")? {
            Spawn::Generic
        } else if named("doClothingItemSpawn")? {
            Spawn::Clothing
        } else if named("doDeadTrapAnimalSpawn")? {
            Spawn::DeadAnimal
        } else {
            return Err(mlua::Error::RuntimeError(format!(
                "unknown forage spawn function on {name}"
            )));
        };
        rules.push(rule);
    }
    Ok(rules)
}

fn sequence(table: &Table, key: &str) -> mlua::Result<Vec<String>> {
    table.get::<Table>(key)?.sequence_values().collect()
}

fn exec_file(lua: &Lua, file: &Path) -> mlua::Result<()> {
    let contents = fs::read(file).map_err(mlua::Error::external)?;
    lua.load(contents)
        .set_name(file.display().to_string())
        .set_mode(ChunkMode::Text)
        .exec()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn installed_forage_generators_produce_stock_items() {
        let assets = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
        let data = crate::GameData::load(&assets, "Muldraugh, KY").unwrap();
        let definitions = Definitions::load(&assets, &data.items).unwrap();
        assert_eq!(definitions.items.len(), 1678);
        assert_eq!(definitions.zones["TownZone"].density_max, 5.0);
        assert_eq!(definitions.zones["TownZone"].refill_percent, 3.0);
        let berry = &definitions.items["Base.BerryGeneric5"];
        assert!(berry.categories.iter().any(|name| name == "Berries"));
        let conditions = Conditions {
            month: 7,
            rain: 0.0,
            puddles: 0.0,
            snow: 0.0,
        };
        let large = &definitions.items["Base.LargeAnimalBone"];
        let small = &definitions.items["Base.SmallAnimalBone"];
        for zone in ["Forest", "DeepForest", "PHForest", "PRForest", "BirchForest", "OrganicForest", "FarmLand"] {
            assert_eq!(large.odds.zones[zone], 2.0);
            assert_eq!(small.odds.zones[zone], 5.0);
        }
        let mut bones = Rng::new(42);
        let mut large_count = 0;
        for _ in 0..2000 {
            let (_, _, found, _) = definitions.roll("Vegitation", conditions, Some("Bones"), &mut bones).unwrap();
            assert_eq!(found.odds.zones["Vegitation"], 5.0);
            let (_, _, found, _) = definitions.roll("Forest", conditions, Some("Bones"), &mut bones).unwrap();
            large_count += usize::from(found.odds.zones["Forest"] == 2.0);
        }
        // Twelve large entries at two tickets and seven small entries at five.
        assert!((730..900).contains(&large_count), "{large_count}");
        let mut rng = Rng::new(29);
        let (name, category, item, count) = definitions
            .roll("TownZone", conditions, Some("Berries"), &mut rng)
            .unwrap();
        assert_eq!(category, "Berries");
        assert_eq!(data.items.lookup(name), Some(item.registry_id));
        assert!((item.min_count..=item.max_count).contains(&count));
    }
}
