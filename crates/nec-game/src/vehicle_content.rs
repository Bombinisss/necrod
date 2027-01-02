//! Vehicle scripts and map parking zones used by the authoritative vehicle registry.
mod parking;
mod roads;
pub use roads::{Road, RoadContext, RoadKind, RoadLayout, StoryCar};
pub use parking::Parked;
use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::path::Path;

#[derive(Clone, Debug, Default)]
pub struct Part {
    pub name: String,
    pub items: Vec<String>,
    pub container: Option<(String, i32)>,
    pub container_base_capacity: i32,
    pub container_condition_affects_capacity: bool,
    pub area: Option<String>,
    pub container_test: Option<String>,
    pub container_seat: Option<String>,
    pub door: bool,
    pub door_creation: Option<DoorCreation>,
    pub empty_on_create: bool,
    #[cfg(test)]
    pub create_callback: Option<String>,
    pub window: bool,
    pub parent: Option<String>,
    pub light: bool,
    pub specific_item: Option<bool>,
    pub require_key: bool,
    pub gas_tank: bool,
    pub air: bool,
    pub thermal_update: Option<ThermalUpdate>,
    pub install: Option<Mechanics>,
    pub uninstall: Option<Mechanics>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DoorCreation {
    Side,
    Trunk,
    UnlockedTrunk,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ThermalUpdate {
    Battery,
    GasTank,
    Engine,
    Headlight,
    Heater,
    PassengerCompartment,
}

#[derive(Clone, Debug)]
pub struct PassengerAccess {
    pub area: Option<String>,
    pub door: Option<String>,
    pub switches: Vec<String>,
    pub has_roof: bool,
    pub inside_offset: Option<[f32; 3]>,
    pub outside_offsets: [Option<[f32; 3]>; 2],
}

impl Default for PassengerAccess {
    fn default() -> Self {
        Self {
            area: None,
            door: None,
            switches: Vec::new(),
            has_roof: true,
            inside_offset: None,
            outside_offsets: [None; 2],
        }
    }
}

#[derive(Clone, Debug)]
pub struct Tool {
    pub tag: Option<String>,
    pub item: Option<String>,
    pub count: usize,
    pub keep: bool,
}

#[derive(Clone, Debug)]
pub struct Mechanics {
    pub time: i64,
    pub door: Option<String>,
    pub installed: Vec<String>,
    pub uninstalled: Vec<String>,
    pub empty: bool,
    pub tools: Vec<Tool>,
    pub skill: Option<u8>,
}

#[derive(Clone, Debug, Default)]
pub struct Script {
    pub name: String,
    pub car_model_name: Option<String>,
    pub never_spawn_key: bool,
    pub forced_color: Option<[f32; 3]>,
    pub special_loot_chance: u32,
    pub special_key_rings: Vec<String>,
    pub zombie_types: Vec<String>,
    pub special_key_ring_chance: u32,
    pub parts: Vec<Part>,
    pub passengers: Vec<String>,
    pub passenger_access: HashMap<String, PassengerAccess>,
    pub areas: HashMap<String, [f32; 4]>,
    pub wheels: usize,
    pub suspension_rest: f32,
    pub parked_height: f32,
    pub extents: [f32; 3],
    pub center_of_mass: [f32; 3],
    pub model_offset: [f32; 3],
    pub skins: usize,
    pub attachments: Vec<String>,
    /// Scaled attachment plus model offset, as in BaseVehicle.getAttachmentLocalPos.
    pub trailer_hitch: Option<[f32; 3]>,
    pub durability: [i32; 2],
    pub power: i32,
    pub engine_loudness: i32,
    pub engine_quality: i32,
    pub engine_idle_speed: f32,
    pub engine_repair_level: u8,
    pub speed: f32,
    pub mass: f32,
    pub gear_count: u8,
    pub lightbar: bool,
    pub animal_capacity: f32,
    pub damage_protection: Option<f32>,
    pub lacks_lighter: bool,
    pub alarm_loops: Vec<String>,
    pub horn_enabled: bool,
}

#[derive(Clone, Debug)]
pub struct Spawn {
    pub key: String,
    pub script: String,
    pub position: [f32; 3],
    pub facing_east: bool,
}

#[derive(Default)]
pub struct VehicleContent {
    pub cargo: std::sync::Arc<crate::loot::vehicles::VehicleLoot>,
    pub scripts: BTreeMap<String, Script>,
    parking: parking::Parking,
    roads: roads::Roads,
    parking_areas: Vec<[i32; 5]>,
    pub spawns: HashMap<(i32, i32), Vec<Spawn>>,
    pub repairs: HashMap<String, Vec<Repair>>,
    pub fuel_regions: FuelRegions,
}

#[derive(Clone, Default)]
pub struct FuelRegions {
    named: Vec<[i32; 4]>,
    no_gas: Vec<[i32; 4]>,
    no_power: Vec<[i32; 4]>,
    no_water: Vec<[i32; 4]>,
}

impl FuelRegions {
    fn add_map(&mut self, source: &str) {
        for line in source.lines() {
            let line = line.split("--").next().unwrap_or_default();
            let no_gas = line.contains(r#"type = "NoGas""#);
            let shared = line.contains(r#"type = "NoPowerOrWater""#);
            let no_power = shared || line.contains(r#"type = "NoPower""#);
            let no_water = shared || line.contains(r#"type = "NoWater""#);
            let named = line.contains(r#"type = "Region""#) && !line.contains(r#"name = "General""#);
            if !(no_gas || no_power || no_water || named) {
                continue;
            }
            let [Some(x), Some(y), Some(0), Some(width), Some(height)] =
                [" x = ", " y = ", " z = ", " width = ", " height = "]
                    .map(|field| number_field(line, field.trim_end()))
            else {
                continue;
            };
            if width > 0 && height > 0 {
                let area = [x, y, x.saturating_add(width), y.saturating_add(height)];
                if named {
                    self.named.push(area);
                }
                if no_gas {
                    self.no_gas.push(area);
                }
                if no_power {
                    self.no_power.push(area);
                }
                if no_water {
                    self.no_water.push(area);
                }
            }
        }
    }

    fn contains(regions: &[[i32; 4]], x: i32, y: i32) -> bool {
        regions
            .iter()
            .any(|&[x0, y0, x1, y1]| (x0..x1).contains(&x) && (y0..y1).contains(&y))
    }

    pub fn rural(&self, x: i32, y: i32) -> bool {
        !Self::contains(&self.named, x, y)
    }

    pub fn no_gas(&self, x: i32, y: i32) -> bool {
        Self::contains(&self.no_gas, x, y)
    }

    pub fn no_power(&self, x: i32, y: i32) -> bool {
        Self::contains(&self.no_power, x, y)
    }

    pub fn no_water(&self, x: i32, y: i32) -> bool {
        Self::contains(&self.no_water, x, y)
    }
}

#[derive(Clone, Debug)]
pub struct Fixer {
    pub material: (String, i32),
    pub skills: Vec<(String, u8)>,
}

#[derive(Clone, Debug)]
pub struct Repair {
    pub global: Option<(String, i32)>,
    pub fixers: Vec<Fixer>,
    pub modifier: f32,
}

#[derive(Clone, Debug)]
pub(crate) enum Node {
    Attribute(String, String),
    Line(String),
    Block(String, String, Vec<Node>),
}

pub(crate) fn parse_nodes(input: &str) -> Vec<Node> {
    let mut nodes = Vec::new();
    let mut groups: Vec<(String, Vec<Node>)> = Vec::new();
    let mut start = 0;
    for (index, c) in input.char_indices() {
        if !matches!(c, '{' | '}' | ',') {
            continue;
        }
        let token = input[start..index].trim();
        start = index + 1;
        let group = groups.last_mut().map_or(&mut nodes, |(_, group)| group);
        match c {
            '{' => groups.push((token.to_owned(), Vec::new())),
            ',' | '}' => {
                if let Some((key, value)) = token.split_once('=') {
                    group.push(Node::Attribute(
                        key.trim().to_owned(),
                        value.trim().to_owned(),
                    ));
                } else if !token.is_empty() {
                    group.push(Node::Line(token.to_owned()));
                }
                if c == '}' {
                    let Some((header, content)) = groups.pop() else {
                        return nodes;
                    };
                    let (kind, id) = header
                        .split_once(char::is_whitespace)
                        .unwrap_or((&header, ""));
                    groups
                        .last_mut()
                        .map_or(&mut nodes, |(_, group)| group)
                        .push(Node::Block(kind.to_owned(), id.trim().to_owned(), content));
                }
            }
            _ => unreachable!(),
        }
    }
    nodes
}

pub(crate) fn strip_comments(input: &str) -> String {
    let mut result = String::with_capacity(input.len());
    let mut rest = input;
    while let Some((prefix, comment)) = rest.split_once("/*") {
        result.push_str(prefix);
        let Some((_, after)) = comment.split_once("*/") else {
            return result;
        };
        rest = after;
    }
    result.push_str(rest);
    result
}

fn read_scripts(
    path: &Path,
    scripts: &mut BTreeMap<String, Vec<Node>>,
    templates: &mut BTreeMap<String, Vec<Node>>,
) {
    let Ok(entries) = fs::read_dir(path) else {
        return;
    };
    let mut files: Vec<_> = entries.flatten().map(|entry| entry.path()).collect();
    files.sort_unstable();
    for file in files {
        if file.is_dir() {
            read_scripts(&file, scripts, templates);
            continue;
        }
        if file.extension().is_none_or(|extension| extension != "txt") {
            continue;
        }
        let Ok(text) = fs::read_to_string(&file) else {
            continue;
        };
        for node in parse_nodes(&strip_comments(text.trim_start_matches('\u{feff}'))) {
            let Node::Block(kind, module, content) = node else {
                continue;
            };
            if kind != "module" {
                continue;
            }
            for node in content {
                let Node::Block(kind, id, script) = node else {
                    continue;
                };
                if kind == "vehicle" {
                    scripts.insert(format!("{module}.{id}"), script);
                } else if let Some(name) =
                    id.strip_prefix("vehicle ").filter(|_| kind == "template")
                {
                    templates.insert(format!("{module}.{name}"), script);
                }
            }
        }
    }
}

fn flatten(
    nodes: &[Node],
    module: &str,
    templates: &BTreeMap<String, Vec<Node>>,
    depth: u8,
    out: &mut Vec<Node>,
) {
    if depth == 12 {
        return;
    }
    for node in nodes {
        if let Node::Attribute(key, value) = node {
            if !matches!(key.as_str(), "template" | "template!") {
                out.push(node.clone());
                continue;
            }
            let mut path = value.split('/');
            let Some(name) = path.next() else { continue };
            let template = templates
                .get(&format!("{module}.{name}"))
                .or_else(|| templates.get(name));
            let Some(template) = template else { continue };
            if let (Some(kind), Some(id)) = (path.next(), path.next()) {
                let mut expanded = Vec::new();
                flatten(template, module, templates, depth + 1, &mut expanded);
                for entry in expanded {
                    if let Node::Block(entry_kind, entry_id, body) = entry {
                        if entry_kind == kind && (id == "*" || wildcard_matches(&entry_id, id)) {
                            let name = if id == "*" { entry_id } else { id.to_owned() };
                            out.push(Node::Block(entry_kind, name, body));
                        }
                    }
                }
            } else {
                flatten(template, module, templates, depth + 1, out);
            }
        } else {
            out.push(node.clone());
        }
    }
}

pub(crate) fn attribute<'a>(nodes: &'a [Node], key: &str) -> Option<&'a str> {
    nodes.iter().rev().find_map(|node| match node {
        Node::Attribute(k, v) if k == key => Some(v.as_str()),
        _ => None,
    })
}

fn unique(names: &mut Vec<String>, id: String) {
    if !names.contains(&id) {
        names.push(id);
    }
}

fn wildcard_matches(pattern: &str, value: &str) -> bool {
    pattern
        .split_once('*')
        .map_or(pattern == value, |(prefix, suffix)| {
            value.starts_with(prefix) && value.ends_with(suffix)
        })
}

fn mechanics(content: &[Node]) -> Mechanics {
    let list = |key| {
        attribute(content, key)
            .into_iter()
            .flat_map(|values| values.split(';'))
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(str::to_owned)
            .collect()
    };
    let tools = content
        .iter()
        .find_map(|node| match node {
            Node::Block(kind, _, tools) if kind == "items" => Some(tools),
            _ => None,
        })
        .into_iter()
        .flatten()
        .filter_map(|node| {
            let Node::Block(_, _, tool) = node else {
                return None;
            };
            let tag = attribute(tool, "tags").map(str::to_owned);
            let item = attribute(tool, "type").map(str::to_owned);
            (tag.is_some() || item.is_some()).then(|| Tool {
                tag,
                item,
                count: attribute(tool, "count")
                    .and_then(|value| value.parse().ok())
                    .unwrap_or(1),
                keep: attribute(tool, "keep") == Some("true"),
            })
        })
        .collect();
    Mechanics {
        time: attribute(content, "time")
            .and_then(|value| value.parse().ok())
            .unwrap_or(100),
        door: attribute(content, "door").map(str::to_owned),
        installed: list("requireInstalled"),
        uninstalled: list("requireUninstalled"),
        empty: attribute(content, "requireEmpty") == Some("true"),
        tools,
        skill: attribute(content, "skills").and_then(|skills| {
            skills
                .split(';')
                .find_map(|skill| skill.trim().strip_prefix("Mechanics:")?.parse().ok())
        }),
    }
}

fn update_part(part: &mut Part, properties: &[Node]) {
    if let Some(value) = attribute(properties, "parent") {
        part.parent = (!value.is_empty()).then(|| value.to_owned());
    }
    if let Some(value) = attribute(properties, "area") {
        part.area = (!value.is_empty()).then(|| value.to_owned());
    }
    if let Some(value) = attribute(properties, "specificItem") {
        part.specific_item = Some(value == "true");
    }
    if let Some(value) = attribute(properties, "mechanicRequireKey") {
        part.require_key = value == "true";
    }
    if let Some(items) = attribute(properties, "itemType") {
        part.items = items
            .split(';')
            .map(str::trim)
            .filter(|id| !id.is_empty())
            .map(str::to_owned)
            .collect();
    }
    for property in properties {
        let Node::Block(kind, table, content) = property else {
            continue;
        };
        if kind == "lua" {
            if let Some(create) = attribute(content, "create") {
                #[cfg(test)]
                { part.create_callback = Some(create.to_owned()); }
                part.empty_on_create = matches!(create,
                    "Vehicles.Create.Headlight_Racecar" | "Vehicles.Create.Radio_Racecar"
                    | "Vehicles.Create.Seat_Racecar");
                part.door_creation = match create {
                    "Vehicles.Create.Door" => Some(DoorCreation::Side),
                    "Vehicles.Create.TrunkDoor" => Some(DoorCreation::Trunk),
                    "Vehicles.Create.TrunkDoorOpen" => Some(DoorCreation::UnlockedTrunk),
                    _ => None,
                };
            }
            if let Some(update) = attribute(content, "update") {
                part.thermal_update = match update {
                    "Vehicles.Update.Battery" => Some(ThermalUpdate::Battery),
                    "Vehicles.Update.GasTank" => Some(ThermalUpdate::GasTank),
                    "Vehicles.Update.Engine" => Some(ThermalUpdate::Engine),
                    "Vehicles.Update.Headlight" => Some(ThermalUpdate::Headlight),
                    "Vehicles.Update.Heater" => Some(ThermalUpdate::Heater),
                    "Vehicles.Update.PassengerCompartment" => {
                        Some(ThermalUpdate::PassengerCompartment)
                    }
                    _ => None,
                };
            }
        }
        if kind == "container" {
            if let Some(value) = attribute(content, "capacity").and_then(|value| value.parse().ok())
            {
                part.container_base_capacity = value;
            }
            if let Some(value) = attribute(content, "conditionAffectsCapacity") {
                part.container_condition_affects_capacity = value == "true";
            }
            if let Some(value) = attribute(content, "test") {
                part.container_test = (!value.is_empty()).then(|| value.to_owned());
            }
            if let Some(value) = attribute(content, "seat") {
                part.container_seat = (!value.is_empty()).then(|| value.to_owned());
            }
        }
        match kind.as_str() {
            "container" if attribute(content, "contentType").is_none_or(str::is_empty) => {
                let saved = part
                    .container
                    .take()
                    .unwrap_or_else(|| ("vehicle".to_owned(), 30));
                part.container = Some((
                    attribute(content, "type")
                        .map(str::to_owned)
                        .unwrap_or(saved.0),
                    attribute(content, "capacity")
                        .and_then(|n| n.parse().ok())
                        .unwrap_or(saved.1),
                ));
            }
            "container" if attribute(content, "contentType") == Some("Gasoline") => {
                part.gas_tank = true;
            }
            "container" if attribute(content, "contentType") == Some("Air") => {
                part.air = true;
            }
            "table" if table == "install" => part.install = Some(mechanics(content)),
            "table" if table == "uninstall" => part.uninstall = Some(mechanics(content)),
            "door" => part.door = true,
            "window" => part.window = true,
            "lua"
                if matches!(
                    part.name.as_str(),
                    "HeadlightLeft" | "HeadlightRight" | "HeadlightRearLeft" | "HeadlightRearRight"
                ) =>
            {
                part.light |= attribute(content, "init") == Some("Vehicles.Init.Headlight")
                    || matches!(
                        attribute(content, "create"),
                        Some("Vehicles.Create.Headlight" | "Vehicles.Create.Headlight_Racecar")
                    );
            }
            _ => {}
        }
    }
}

fn compile(name: String, nodes: &[Node], templates: &BTreeMap<String, Vec<Node>>) -> Script {
    let module = name.split('.').next().unwrap_or("Base");
    let mut resolved = Vec::new();
    flatten(nodes, module, templates, 0, &mut resolved);
    let number = |key, default| {
        attribute(&resolved, key)
            .and_then(|value| value.parse().ok())
            .unwrap_or(default)
    };
    let scalar = |nodes: &[Node], key| {
        attribute(nodes, key)
            .and_then(|value| value.parse::<f32>().ok())
            .filter(|value| value.is_finite())
    };
    let vertical = |nodes: &[Node], key| {
        attribute(nodes, key)
            .and_then(|value| value.split_whitespace().nth(1)?.parse::<f32>().ok())
            .filter(|value| value.is_finite())
    };
    let model = resolved
        .iter()
        .find_map(|node| match node {
            Node::Block(kind, id, model) if kind == "model" && id.is_empty() => {
                Some(model.as_slice())
            }
            _ => None,
        })
        .unwrap_or(&[]);
    let scale = scalar(model, "scale")
        .filter(|value| *value > 0.0)
        .unwrap_or(1.0);
    let model_y = vertical(model, "offset").unwrap_or(0.0);
    let chassis = vertical(&resolved, "physicsChassisShape")
        .or_else(|| vertical(&resolved, "extents"))
        .unwrap_or(0.0);
    let chassis_clearance =
        (chassis * 0.5 - vertical(&resolved, "centerOfMassOffset").unwrap_or(0.0)) * scale;
    let scaled_vector = |key, fallback| {
        attribute(&resolved, key)
            .and_then(|raw| {
                let mut values = raw.split_whitespace().map(str::parse::<f32>);
                let vector = [
                    values.next()?.ok()?,
                    values.next()?.ok()?,
                    values.next()?.ok()?,
                ];
                vector
                    .iter()
                    .all(|value| value.is_finite())
                    .then(|| vector.map(|value| value * scale))
            })
            .unwrap_or(fallback)
    };
    let model_offset = attribute(model, "offset").and_then(parse_offset)
        .unwrap_or_default().map(|value| value * scale);
    let mut script = Script {
        name,
        car_model_name: attribute(&resolved, "carModelName").map(str::to_owned),
        forced_color: attribute(&resolved, "forcedColor").and_then(|v| {
            let mut fields = v.split_whitespace().map(str::parse::<f32>);
            let hsv = [fields.next()?.ok()?, fields.next()?.ok()?, fields.next()?.ok()?];
            hsv.into_iter().all(f32::is_finite).then_some(hsv)
        }),
        never_spawn_key: attribute(&resolved, "neverSpawnKey")
            .is_some_and(|v| v.eq_ignore_ascii_case("true")),
        special_loot_chance: number("specialLootChance", 0).max(0) as u32,
        zombie_types: attribute(&resolved, "zombieType").unwrap_or_default()
            .split(';').map(str::trim).filter(|s| !s.is_empty()).map(str::to_owned).collect(),
        special_key_rings: attribute(&resolved, "specialKeyRing").unwrap_or_default()
            .split(';').map(str::trim).filter(|s| !s.is_empty()).map(str::to_owned).collect(),
        special_key_ring_chance: number("specialKeyRingChance", 0).clamp(0, 100) as u32,
        durability: [number("frontEndHealth", 100), number("rearEndHealth", 100)],
        power: number("engineForce", 3000),
        engine_loudness: number("engineLoudness", 100),
        engine_quality: number("engineQuality", 100),
        engine_idle_speed: scalar(&resolved, "engineIdleSpeed").unwrap_or(750.0),
        engine_repair_level: number("engineRepairLevel", 0).clamp(0, 10) as u8,
        speed: scalar(&resolved, "maxSpeed").unwrap_or(120.0),
        mass: scalar(&resolved, "mass").unwrap_or(800.0),
        gear_count: number("gearRatioCount", 4).clamp(1, 8) as u8,
        animal_capacity: attribute(&resolved, "animalTrailerSize")
            .and_then(|value| value.parse().ok())
            .unwrap_or(0.0),
        damage_protection: scalar(&resolved, "playerDamageProtection")
            .filter(|value| *value >= 0.0),
        lacks_lighter: attribute(&resolved, "hasLighter")
            .is_some_and(|value| !value.eq_ignore_ascii_case("true")),
        suspension_rest: scalar(&resolved, "suspensionRestLength").unwrap_or(0.6) * scale,
        extents: scaled_vector("extents", [2.0, 1.0, 4.0]),
        center_of_mass: scaled_vector("centerOfMassOffset", [0.0; 3]),
        model_offset,
        ..Script::default()
    };
    let mechanic_type = number("mechanicType", 1);
    let mut wheels = HashMap::new();
    for node in resolved {
        let Node::Block(kind, id, properties) = node else {
            continue;
        };
        if id.contains('*') {
            if kind == "part" {
                for part in script
                    .parts
                    .iter_mut()
                    .filter(|part| wildcard_matches(&id, &part.name))
                {
                    update_part(part, &properties);
                }
            }
            continue;
        }
        match kind.as_str() {
            "lightbar" => script.lightbar = !properties.is_empty(),
            "sound" => {
                if let Some(horn) = attribute(&properties, "horn") {
                    script.horn_enabled = !horn.trim().is_empty();
                }
                if let Some(loops) = attribute(&properties, "alarmLoop") {
                    script.alarm_loops = loops.split_whitespace().map(str::to_owned).collect();
                }
            }
            "part" => {
                let at = match script.parts.iter().position(|part| part.name == id) {
                    Some(at) => at,
                    None => {
                        script.parts.push(Part {
                            name: id,
                            // VehicleParts.createParts sets condition only
                            // unless a Lua create callback installs the item.
                            empty_on_create: true,
                            ..Part::default()
                        });
                        script.parts.len() - 1
                    }
                };
                update_part(&mut script.parts[at], &properties);
            }
            "passenger" => {
                let access = script.passenger_access.entry(id.clone()).or_default();
                if let Some(area) = attribute(&properties, "area") {
                    access.area = (!area.is_empty()).then(|| area.to_owned());
                }
                if let Some(door) = attribute(&properties, "door") {
                    access.door = (!door.is_empty()).then(|| door.to_owned());
                }
                if let Some(roof) = attribute(&properties, "hasRoof") {
                    access.has_roof = roof.eq_ignore_ascii_case("true");
                }
                for property in &properties {
                    if let Node::Block(kind, destination, position) = property {
                        if kind == "switchSeat" {
                            unique(&mut access.switches, destination.clone());
                        } else if kind == "position" {
                            let offset = attribute(position, "offset").and_then(parse_offset);
                            match destination.as_str() {
                                "inside" if offset.is_some() => access.inside_offset = offset,
                                "outside" | "outside2" => {
                                    let index = usize::from(destination == "outside2");
                                    access.outside_offsets[index] =
                                        offset.map(|v| v.map(|value| value * scale));
                                }
                                _ => {}
                            }
                        }
                    }
                }
                unique(&mut script.passengers, id);
            }
            "area" => {
                let Some(dimensions) = attribute(&properties, "xywh") else {
                    continue;
                };
                let Ok(dimensions) = dimensions
                    .split_whitespace()
                    .map(str::parse::<f32>)
                    .collect::<Result<Vec<_>, _>>()
                else {
                    continue;
                };
                let Ok(dimensions) = <[f32; 4]>::try_from(dimensions) else {
                    continue;
                };
                if dimensions.iter().all(|value| value.is_finite()) {
                    script
                        .areas
                        .insert(id, dimensions.map(|value| value * scale));
                }
            }
            "wheel" => {
                let (radius, offset) = wheels.entry(id).or_insert((0.5, 0.0));
                *radius = scalar(&properties, "radius").unwrap_or(*radius);
                *offset = vertical(&properties, "offset").unwrap_or(*offset);
            }
            "skin" if attribute(&properties, "texture").is_some_and(|s| !s.trim().is_empty()) => {
                script.skins += 1;
            }
            "attachment" => {
                if id == "trailer" {
                    let local = attribute(&properties, "offset").and_then(parse_offset).unwrap_or_default();
                    script.trailer_hitch = Some(std::array::from_fn(|i| model_offset[i] + local[i] * scale));
                }
                unique(&mut script.attachments, id);
            }
            _ => {}
        }
    }
    for part in &mut script.parts {
        // Vehicles.Create.Seat_Racecar installs only the driver's seat.
        if part.items.is_empty() || (part.empty_on_create && part.container_seat.as_ref()
            .and_then(|id| script.passenger_access.get(id))
            .and_then(|seat| seat.area.as_deref()) == Some("SeatFrontLeft"))
        {
            part.empty_on_create = false;
        }
        if part.specific_item.unwrap_or(true) {
            for name in &mut part.items {
                name.push_str(&mechanic_type.to_string());
            }
        }
    }
    script.wheels = wheels.len();
    // Bullet receives the wheel's non-compressed center at modelY + wheelY.
    // The body must stay at least one scaled wheel radius above that center.
    script.parked_height = wheels
        .values()
        .map(|(radius, wheel_y)| (radius - wheel_y - model_y) * scale)
        .fold(0.0_f32.max(chassis_clearance), f32::max);
    script
}

fn parse_offset(raw: &str) -> Option<[f32; 3]> {
    let mut values = raw.split_whitespace().map(str::parse::<f32>);
    let offset = [values.next()?.ok()?, values.next()?.ok()?, values.next()?.ok()?];
    offset.into_iter().all(f32::is_finite).then_some(offset)
}

fn number_field(line: &str, field: &str) -> Option<i32> {
    line.split_once(field)?
        .1
        .split([',', '}'])
        .next()?
        .trim()
        .parse()
        .ok()
}

fn repair_material(text: &str) -> Option<(String, i32)> {
    let required = text.split(';').next()?.trim();
    let (name, uses) = required
        .split_once('=')
        .map_or((required, 1), |(name, uses)| {
            (name.trim(), uses.trim().parse().unwrap_or(0))
        });
    (uses > 0 && !name.is_empty()).then(|| (name.to_owned(), uses))
}

fn repairs(media: &Path) -> HashMap<String, Vec<Repair>> {
    let mut result: HashMap<String, Vec<Repair>> = HashMap::new();
    let Ok(text) = fs::read_to_string(media.join("scripts/generated/vehicles/vehiclesfixing.txt"))
    else {
        return result;
    };
    // FixingManager.getFixes filters the Base ScriptBucket's HashMap values.
    // The client sends an index in that order. Non-vehicle fixes also count
    // towards its capacity. ISFixAction uses the same lookup on carried items.
    let modules = parse_nodes(&strip_comments(&text));
    let general = fs::read_to_string(media.join("scripts/generated/fixing.txt")).unwrap_or_default();
    let general = parse_nodes(&strip_comments(&general));
    let count = modules.iter().chain(&general).filter_map(|node| match node {
        Node::Block(kind, name, entries) if kind == "module" && name == "Base" => Some(entries),
        _ => None,
    }).flatten().filter(|n| matches!(n, Node::Block(k, _, _) if k == "fixing")).count();
    let capacity = (count * 4).div_ceil(3).next_power_of_two().max(16);
    for module in modules.into_iter().chain(general) {
        let Node::Block(kind, _, mut children) = module else {
            continue;
        };
        if kind != "module" {
            continue;
        }
        children.sort_by_key(|entry| {
            let Node::Block(_, name, _) = entry else { return 0 };
            let hash = nec_proto::inventory::java_string_hash(name) as u32;
            (hash ^ (hash >> 16)) as usize & (capacity - 1)
        });
        for entry in children {
            let Node::Block(kind, _, spec) = entry else {
                continue;
            };
            if kind != "fixing" {
                continue;
            }
            let Some(targets) = attribute(&spec, "Require") else {
                continue;
            };
            let fixers: Vec<_> = spec
                .iter()
                .filter_map(|row| match row {
                    Node::Attribute(key, material) if key == "Fixer" => Some(Fixer {
                        material: repair_material(material)?,
                        skills: material.split(';').skip(1).filter_map(|field| {
                            let (skill, level) = field.split_once('=')?;
                            Some((skill.trim().to_owned(), level.trim().parse().ok()?))
                        }).collect(),
                    }),
                    _ => None,
                })
                .collect();
            if fixers.is_empty() {
                continue;
            }
            let rule = Repair {
                global: attribute(&spec, "GlobalItem").and_then(repair_material),
                modifier: attribute(&spec, "ConditionModifier")
                    .and_then(|value| value.parse().ok())
                    .unwrap_or(1.0),
                fixers,
            };
            for target in targets.split(';').map(str::trim) {
                result
                    .entry(target.to_owned())
                    .or_default()
                    .push(rule.clone());
            }
        }
    }
    result
}

impl VehicleContent {
    pub fn in_parking_area(&self, x: i32, y: i32, z: i32) -> bool {
        self.parking_areas.iter().any(|&[left, top, floor, width, height]| {
            floor == z && (left..left.saturating_add(width)).contains(&x)
                && (top..top.saturating_add(height)).contains(&y)
        })
    }

    pub fn load(media: &Path, game_map: &str) -> Self {
        let mut templates = BTreeMap::new();
        let mut scripts = BTreeMap::new();
        read_scripts(
            &media.join("scripts").join("generated").join("vehicles"),
            &mut scripts,
            &mut templates,
        );
        let mut all = Self {
            scripts: scripts
                .into_iter()
                .map(|(name, nodes)| (name.clone(), compile(name, &nodes, &templates)))
                .collect(),
            parking: parking::Parking::load(media),
            repairs: repairs(media),
            cargo: crate::loot::vehicles::VehicleLoot::load(media).into(),
            ..Self::default()
        };
        all.roads.load(media);
        for map in game_map.split(';').map(str::trim) {
            let directory = media.join("maps").join(map);
            if let Ok(regions) = fs::read_to_string(directory.join("regions.lua")) {
                all.fuel_regions.add_map(&regions);
                all.roads.index_regions(&regions);
            }
            all.roads.index_streets(map, &directory);
            let Ok(zones) = fs::read_to_string(directory.join("objects.lua")) else {
                continue;
            };
            all.roads.index_ranches(&zones);
            for line in zones
                .lines()
                .filter(|line| line.contains(r#"type = "ParkingStall""#))
            {
                let Some(x) = number_field(line, " x = ") else {
                    continue;
                };
                let Some(y) = number_field(line, " y = ") else {
                    continue;
                };
                let Some(z) = number_field(line, " z = ") else {
                    continue;
                };
                let Some(width) = number_field(line, " width = ") else {
                    continue;
                };
                let Some(height) = number_field(line, " height = ") else {
                    continue;
                };
                all.parking_areas.push([x, y, z, width, height]);
                if width < 3 || height < 3 {
                    continue;
                }
                let Some((_, zone)) = line.split_once(r#"name = ""#) else {
                    continue;
                };
                let Some((zone, _)) = zone.split_once('"') else {
                    continue;
                };
                all.parking.add(map, line, zone, [x, y, z, width, height]);
            }
        }
        all
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn native_vehicle_repair_indices_follow_the_stock_fixing_bucket() {
        let media = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
        let all = repairs(&media);
        for class in 1..=3 {
            for (part, screw_index) in [("TrunkDoor", 0), ("EngineDoor", 1)] {
                let key = format!("Base.{part}{class}");
                let options = &all[&key];
                assert_eq!(options.len(), 2);
                let screws = &options[screw_index];
                assert_eq!(screws.global, Some(("Base.Screws".into(), 8)), "{key}");
                assert_eq!(screws.fixers[0].material, ("Base.SheetMetal".into(), 1));
                let welding = &options[1 - screw_index];
                assert_eq!(welding.global, Some(("Base.BlowTorch".into(), 2)));
                assert_eq!(welding.fixers[1].material, ("Base.SmallSheetMetal".into(), 2));
            }
        }
    }

    #[test]
    fn authored_farm_garage_stall_has_exclusive_upper_bounds() {
        let media = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
        let content = VehicleContent::load(&media, "Muldraugh, KY");
        assert!(content.in_parking_area(10491, 10075, 0));
        assert!(content.in_parking_area(10493, 10079, 0));
        assert!(!content.in_parking_area(10494, 10077, 0));
        assert!(!content.in_parking_area(10492, 10077, 1));
    }
    #[test]
    fn authored_utility_zones_distinguish_water_and_power() {
        let mut zones = super::FuelRegions::default();
        zones.add_map(r#"
            { name = "Town", type = "Region", x = 10, y = 20, z = 0, width =2, height = 3 },
            { name = "General", type = "Region", x = 12, y = 20, z = 0, width = 2, height = 3 },
            { type = "NoWater", x = 10, y = 20, z = 0, width = 2, height = 3 },
            { type = "NoPower", x = 15, y = 20, z = 0, width = 2, height = 3 },
            { type = "NoPowerOrWater", x = 20, y = 20, z = 0, width = 2, height = 3 },
        "#);
        assert!(!zones.rural(11, 22));
        assert!(zones.rural(12, 22));
        assert!(zones.rural(0, 0));
        assert!(zones.no_water(11, 22));
        assert!(!zones.no_water(12, 22));
        assert!(!zones.no_power(11, 22));
        assert!(zones.no_power(15, 20));
        assert!(!zones.no_water(15, 20));
        assert!(zones.no_water(20, 20));
        assert!(zones.no_power(20, 20));
    }

    use super::*;

    #[test]
    fn installed_vehicle_creation_callbacks_cover_typed_parts() {
        let media = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
        let content = VehicleContent::load(&media, "Muldraugh, KY");
        assert!(content.scripts.len() > 120);
        let mut callbacks = BTreeMap::new();
        let mut missing = BTreeMap::new();
        let mut empty = 0;
        for script in content.scripts.values() {
            for part in &script.parts {
                let Some(callback) = part.create_callback.as_deref() else {
                    if !part.items.is_empty() {
                        assert!(part.empty_on_create);
                        missing.entry(part.name.as_str()).or_insert_with(Vec::new).push(script.name.as_str());
                    }
                    continue;
                };
                *callbacks.entry(callback).or_insert(0) += 1;
                let exceptional = matches!(callback, "Vehicles.Create.Headlight_Racecar"
                    | "Vehicles.Create.Radio_Racecar") ||
                    (callback == "Vehicles.Create.Seat_Racecar" && part.name != "SeatFrontLeft");
                assert_eq!(part.empty_on_create, exceptional, "{} {}", script.name, part.name);
                empty += usize::from(exceptional);
            }
        }
        eprintln!("{} vehicle scripts, {empty} exceptions, callbacks {callbacks:?}", content.scripts.len());
        assert_eq!(missing, BTreeMap::from([("HoodOrnament", vec!["Base.ModernCar_Martin"])]));
        assert_eq!(callbacks.len(), 16);
        assert_eq!(empty, 18);
    }

    #[test]
    fn stock_generated_vehicle_content_loads_part_and_attachment_order() {
        let media = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../Client/media");
        if !media.is_dir() {
            return;
        }
        let content = VehicleContent::load(&media, "Muldraugh, KY");
        let normal = &content.scripts["Base.CarNormal"];
        assert_eq!(
            normal.passengers,
            ["FrontLeft", "FrontRight", "RearLeft", "RearRight"]
        );
        assert_eq!(normal.wheels, 4);
        assert!(normal.skins > 0);
        assert!(normal
            .parts
            .iter()
            .any(|part| part.name == "DoorFrontLeft" && part.door));
        assert!(normal
            .parts
            .iter()
            .any(|part| part.name == "WindowFrontLeft" && part.window));
        assert!(normal
            .parts
            .iter()
            .any(|part| part.name == "TruckBed" && part.container.is_some()));
        assert!(content.scripts["Base.Trailer"]
            .attachments
            .iter()
            .any(|name| name == "trailer"));
        assert!(content.parking.stalls.values().map(Vec::len).sum::<usize>() > 100);
    }
}
