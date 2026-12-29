use mlua::{ChunkMode, Lua, LuaOptions, StdLib, Table, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::{fs, io, path::Path};

#[derive(Default)]
pub struct Definitions {
    pub traps: BTreeMap<String, Trap>,
    pub animals: Vec<Animal>,
    pub zones: BTreeSet<String>,
    pub baits: BTreeSet<String>,
}

pub struct Trap {
    pub sprite: String,
    pub closed_sprite: String,
    pub north_sprite: Option<String>,
    pub north_closed_sprite: Option<String>,
    pub strength: u32,
    pub minimum_range: f32,
    pub debris: Vec<String>,
}

#[derive(Clone)]
pub struct Animal {
    pub kind: String,
    pub item: String,
    pub min_hour: u8,
    pub max_hour: u8,
    pub min_size: u32,
    pub max_size: u32,
    pub zones: BTreeMap<String, u32>,
    pub traps: BTreeMap<String, u32>,
    pub baits: BTreeMap<String, u32>,
    pub live: bool,
    pub species: Vec<String>,
    pub breeds: Vec<String>,
}

impl Animal {
    pub fn active_at(&self, hour: u8) -> bool {
        match self.min_hour.cmp(&self.max_hour) {
            std::cmp::Ordering::Equal => true,
            std::cmp::Ordering::Less => (self.min_hour..=self.max_hour).contains(&hour),
            std::cmp::Ordering::Greater => hour >= self.min_hour || hour <= self.max_hour,
        }
    }
}

impl Trap {
    pub fn sprites(&self, north: bool) -> (&str, &str) {
        if north {
            (
                self.north_sprite.as_deref().unwrap_or(&self.sprite),
                self.north_closed_sprite
                    .as_deref()
                    .unwrap_or(&self.closed_sprite),
            )
        } else {
            (&self.sprite, &self.closed_sprite)
        }
    }
}

impl Definitions {
    pub fn load(media: &Path) -> io::Result<Self> {
        let path = media.join("lua/server/Traps/TrapDefinition.lua");
        let source = match fs::read(&path) {
            Ok(source) => source,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Self::default()),
            Err(error) => return Err(error),
        };
        Self::compile(&source).map_err(|error| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                format!("{}: {error}", path.display()),
            )
        })
    }

    fn compile(source: &[u8]) -> mlua::Result<Self> {
        let lua = Lua::new_with(StdLib::TABLE, LuaOptions::default())?;
        lua.set_memory_limit(4 * 1024 * 1024)?;
        for name in ["load", "loadfile", "loadstring", "dofile"] {
            lua.globals().set(name, Value::Nil)?;
        }
        lua.load(source).set_mode(ChunkMode::Text).exec()?;
        let mut definitions = Self::default();
        for row in lua
            .globals()
            .get::<Table>("Traps")?
            .sequence_values::<Table>()
        {
            let row = row?;
            let debris = match row.get::<Value>("destroyItem")? {
                Value::String(item) => vec![item.to_str()?.to_owned()],
                Value::Table(items) => items
                    .sequence_values::<String>()
                    .collect::<mlua::Result<_>>()?,
                _ => vec!["Base.UnusableWood".to_owned()],
            };
            definitions.traps.insert(
                row.get("type")?,
                Trap {
                    sprite: row.get("sprite")?,
                    closed_sprite: row.get("closedSprite")?,
                    north_sprite: row.get("northSprite")?,
                    north_closed_sprite: row.get("northClosedSprite")?,
                    strength: row.get("trapStrength")?,
                    minimum_range: row.get::<Option<f32>>("minimumRange")?.unwrap_or(80.0),
                    debris,
                },
            );
        }
        for row in lua
            .globals()
            .get::<Table>("TrapAnimals")?
            .sequence_values::<Table>()
        {
            let row = row?;
            let weights = |name| {
                row.get::<Table>(name)?
                    .pairs::<String, u32>()
                    .collect::<mlua::Result<BTreeMap<_, _>>>()
            };
            let names = |name| {
                row.get::<Option<Table>>(name)?.map_or_else(
                    || Ok(Vec::new()),
                    |table| table.sequence_values::<String>().collect(),
                )
            };
            let animal = Animal {
                kind: row.get("type")?,
                item: row.get("item")?,
                min_hour: row.get("minHour")?,
                max_hour: row.get("maxHour")?,
                min_size: row.get("minSize")?,
                max_size: row.get("maxSize")?,
                zones: weights("zone")?,
                traps: weights("traps")?,
                baits: weights("baits")?,
                live: row.get::<Option<bool>>("canBeAlive")?.unwrap_or_default(),
                species: names("aliveAnimals")?,
                breeds: names("aliveBreed")?,
            };
            definitions.zones.extend(animal.zones.keys().cloned());
            definitions.baits.extend(animal.baits.keys().cloned());
            definitions.animals.push(animal);
        }
        Ok(definitions)
    }
}
