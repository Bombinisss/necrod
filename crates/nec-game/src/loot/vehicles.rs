//! Resolve stock vehicle and clutter data as tables, without executing Lua.
use super::{parse_distribution, roll, Distribution, Rng, Spawn};
use crate::lua_table::{table_after, Table, Value};
use std::{collections::HashMap, fs, path::Path};

#[derive(Default)]
pub struct VehicleLoot {
    models: HashMap<String, Choices>,
    specific_ids: HashMap<String, String>,
    rooms: HashMap<String, HashMap<String, Distribution>>,
}

#[derive(Clone)]
struct Choices {
    normal: String,
    specific: Vec<String>,
}

fn reference(v: &Value) -> Option<&str> {
    match v {
        Value::Reference(name) => Some(name),
        _ => None,
    }
}

fn resolve<'a>(v: &'a Value, tables: &'a HashMap<String, Table>) -> Option<&'a Table> {
    match v {
        Value::Table(t) => Some(t),
        Value::Reference(name) => tables.get(name),
        _ => None,
    }
}

fn distribution(table: &Table, tables: &HashMap<String, Table>) -> Distribution {
    let mut resolved = table.clone();
    for (field, val) in &mut resolved.fields {
        if field == "items" || field == "junk" {
            if let Some(t) = resolve(val, tables) {
                let mut nested = t.clone();
                if field == "junk" {
                    for (name, v) in &mut nested.fields {
                        if name == "items" {
                            if let Some(items) = resolve(v, tables) {
                                *v = Value::Table(items.clone());
                            }
                        }
                    }
                }
                *val = Value::Table(nested);
            }
        }
    }
    parse_distribution(&resolved)
}

impl VehicleLoot {
    pub const SOURCES: &[&str] = &[
        "VehicleDistribution_GloveBoxJunk.lua",
        "VehicleDistribution_SeatJunk.lua",
        "VehicleDistribution_TrunkJunk.lua",
        "VehicleDistributions.lua",
    ];

    pub fn is_empty(&self) -> bool {
        self.models.is_empty() || self.rooms.is_empty()
    }

    pub fn load(media: &Path) -> Self {
        let dir = media.join("lua/server/Vehicles");
        let mut tables = HashMap::new();
        let mut data = Self::default();
        for &file in Self::SOURCES {
            let Ok(source) = fs::read_to_string(dir.join(file)) else {
                continue;
            };
            let mut offset = 0;
            for line in source.split_inclusive('\n') {
                let rest = &source[offset..];
                offset += line.len();
                let Some((name, body)) = line.split_once('=') else {
                    continue;
                };
                let name = name.trim();
                if (name.starts_with("VehicleDistributions.") || name.starts_with("ClutterTables."))
                    && body.trim_start().starts_with('{')
                {
                    if let Some(t) = table_after(rest, "=") {
                        tables.insert(name.to_owned(), t);
                    }
                }
            }
            let Some(root) = table_after(&source, "local distributionTable =") else {
                continue;
            };
            for (model, value) in root.fields {
                let Some(t) = resolve(&value, &tables) else {
                    continue;
                };
                let Some(normal) = t.get("Normal").and_then(reference) else {
                    continue;
                };
                let specific = t
                    .table("Specific")
                    .into_iter()
                    .flat_map(|t| &t.array)
                    .filter_map(reference)
                    .map(str::to_owned)
                    .collect();
                data.models.insert(
                    model,
                    Choices {
                        normal: normal.into(),
                        specific,
                    },
                );
            }
            for line in source.lines() {
                let Some((alias, base)) = line.trim().split_once(" = distributionTable.") else {
                    continue;
                };
                if let (Some(key), Some(choices)) = (
                    alias.strip_prefix("distributionTable."),
                    data.models.get(base.trim()),
                ) {
                    data.models.insert(key.into(), choices.clone());
                }
            }
        }
        for choices in data.models.values() {
            for name in std::iter::once(&choices.normal).chain(&choices.specific) {
                if data.rooms.contains_key(name) {
                    continue;
                }
                let Some(room) = tables.get(name) else {
                    continue;
                };
                if let Some(id) = room.string("specificId") {
                    data.specific_ids.insert(name.clone(), id.into());
                }
                let mut parsed = HashMap::new();
                // Repeated fields are assignments. The last one wins in Lua.
                for (part, val) in &room.fields {
                    if let Some(t) = resolve(val, &tables) {
                        parsed.insert(part.clone(), distribution(t, &tables));
                    }
                }
                data.rooms.insert(name.clone(), parsed);
            }
        }
        data
    }

    pub fn specific_room(
        &self,
        script: &str,
        skin: i32,
        id: &str,
    ) -> Option<&HashMap<String, Distribution>> {
        let model = script.strip_prefix("Base.").unwrap_or(script);
        let choices = self
            .models
            .get(&format!("{model}{skin}"))
            .or_else(|| self.models.get(model))?;
        let key = choices
            .specific
            .iter()
            .find(|k| self.specific_ids.get(*k).is_some_and(|s| s == id))?;
        self.rooms.get(key)
    }

    pub fn choose(
        &self,
        script: &str,
        skin: i32,
        special: u32,
        rng: &mut Rng,
    ) -> Option<&HashMap<String, Distribution>> {
        let model = script.strip_prefix("Base.").unwrap_or(script);
        if let Some(ch) = self.models.get(&format!("{model}{skin}")) {
            return self.rooms.get(&ch.normal);
        }
        let ch = self.models.get(model)?;
        let chance = if special > 0 { special } else { 8 };
        if rng.below(100) <= chance && !ch.specific.is_empty() {
            let name = &ch.specific[rng.below(ch.specific.len() as u32) as usize];
            if let Some(room) = self.rooms.get(name) {
                return Some(room);
            }
        }
        self.rooms.get(&ch.normal)
    }

    pub fn fill(
        dist: &Distribution,
        rng: &mut Rng,
        scale: super::Roll<'_>,
        mut add: impl FnMut(&str, &Distribution) -> Spawn,
    ) {
        if let Some(junk) = &dist.junk {
            roll(junk, rng, scale, &mut add, true)
        }
        roll(dist, rng, scale, &mut add, false)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn installed_vehicle_lists_resolve_clutter_aliases_and_specific_rooms() {
        let data = VehicleLoot::load(&Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets"));
        assert!(data
            .specific_room("Base.Van", 0, "Survivalist")
            .is_some());
        assert!(data.specific_room("Base.CarNormal", 0, "Survivalist").is_none());
        let normal = &data.models["CarNormal"];
        assert_eq!(normal.specific.len(), 9);
        let room = &data.rooms[&normal.normal];
        assert!(!room.contains_key("SeatFrontRight"));
        for part in ["GloveBox", "TruckBed", "SeatFrontLeft", "SeatRearRight"] {
            assert!(room[part].junk.as_ref().unwrap().items.len() > 10, "{part}");
        }
        assert_eq!(data.models["CarNormalSmashedLeft"].normal, normal.normal);
        let mut rng = Rng::new(42);
        let special = data.choose("Base.CarNormal", 0, 100, &mut rng).unwrap();
        assert!(!std::ptr::eq(room, special));
        for name in ["CarNormal", "Van", "Trailer"] {
            let model = &data.models[name];
            for key in std::iter::once(&model.normal).chain(&model.specific) {
                assert!(data.rooms.contains_key(key), "{key}");
            }
        }
    }
}
