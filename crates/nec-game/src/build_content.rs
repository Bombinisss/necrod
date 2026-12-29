//! Installed construction recipes for supported world objects.
use crate::vehicle_content::{attribute, parse_nodes, strip_comments, Node};
use std::collections::HashMap;
use std::fs;
use std::path::Path;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Floor,
    Frame,
    Wall,
    Door,
    Gate,
    Window,
    Barricade(BarricadeMaterial),
    Container,
    Composter,
    AnimalFixture,
    Campfire,
    CookingPit,
    WindowGlass,
    LampPillar,
    Pole,
    Stairs,
    Outdoor,
    Furniture,
    Prop,
    RainCollector,
    CraftBench,
    DryingRack,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BarricadeMaterial {
    Plank,
    MetalSheet,
    MetalBar,
}

impl BarricadeMaterial {
    pub fn matches_item(self, full_type: &str) -> bool {
        match self {
            Self::Plank => full_type == "Base.Plank",
            Self::MetalSheet => full_type == "Base.SheetMetal",
            Self::MetalBar => matches!(full_type, "Base.MetalBar" | "Base.IronBar" | "Base.SteelBar"),
        }
    }
}

#[derive(Clone, Debug)]
pub struct Material {
    pub alternatives: Vec<String>,
    pub tag: Option<String>,
    pub count: usize,
    pub keep: bool,
    pub record: bool,
    pub wear_multiplier: Option<u8>,
    pub sharpness_check: bool,
    pub require_not_dull: bool,
    pub require_full: bool,
}

#[derive(Clone, Copy, Debug)]
pub struct Collector {
    pub capacity: f32,
    pub rain_factor: f32,
}

#[derive(Clone, Debug)]
pub struct Bench {
    pub skin: String,
    pub style: String,
    pub recipe_query: String,
    pub thumpable: bool,
}

#[derive(Clone, Debug)]
pub struct PillarLight {
    pub radius: i32,
    pub fuel: String,
    pub offsets: HashMap<String, (i32, i32)>,
}

#[derive(Clone, Debug)]
pub struct BuildRecipe {
    pub light: Option<PillarLight>,
    pub entity_style: Option<String>,
    pub crafting_bank: Option<String>,
    pub completion_sound: Option<String>,
    pub name: String,
    pub kind: Kind,
    pub need_to_learn: bool,
    pub against_wall: bool,
    pub corner: Option<String>,
    pub north: Option<String>,
    pub west: Option<String>,
    pub north_open: Option<String>,
    pub west_open: Option<String>,
    pub south: Option<String>,
    pub east: Option<String>,
    pub single: Option<String>,
    pub health: i32,
    pub bonus_health: i32,
    pub skill_base_health: i32,
    pub carpentry: u8,
    pub time: i64,
    pub experience: i32,
    pub previous: Vec<String>,
    pub materials: Vec<Material>,
    pub fixture_sprites: Vec<String>,
    pub collector: Option<Collector>,
    pub bench: Option<Bench>,
    pub skill: Option<(String, u8)>,
    pub skill_xp: Option<(String, f32)>,
    pub footprint: HashMap<String, Vec<BuildTile>>,
    /// SpriteOverlayConfig styles by name; each lists its progress variants in ascending order.
    pub overlays: HashMap<String, Vec<OverlayVariant>>,
    pub thumpable: bool,
    pub wear_skills: Vec<String>,
}

/// One `progress N` block of an overlay style. `faces` is keyed like `BuildRecipe::footprint`
/// (the face's master sprite) and holds the authored rows; `None` is a `false` cell.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OverlayVariant {
    pub progress: u32,
    pub faces: HashMap<String, Vec<Vec<Option<String>>>>,
}

impl BuildRecipe {
    /// ISBuildIsoEntity scales only the script bonus, never the base or skill component.
    pub fn scaled_bonus_health(&self, setting: u8) -> i32 {
        let percent = match setting {
            1 => 50,
            2 => 70,
            4 => 130,
            5 => 150,
            _ => 100,
        };
        self.bonus_health * percent / 100
    }

    pub fn uses_trade_skill(&self) -> bool {
        matches!(self.kind, Kind::AnimalFixture | Kind::Gate | Kind::Wall | Kind::Frame | Kind::Window | Kind::Door | Kind::Stairs | Kind::Container | Kind::Furniture)
            && (self.skill.is_some() || self.skill_xp.is_some())
    }

    /// The variant of `style` with the greatest progress not above `progress`.
    pub fn overlay_variant(&self, style: &str, progress: u32) -> Option<&OverlayVariant> {
        self.overlays.get(style)?.iter().rev().find(|variant| variant.progress <= progress)
    }

    /// Overlay sprite name for the tile at column `dx`, row `dy` of the face led by `master`.
    pub fn overlay_sprite(&self, style: &str, progress: u32, master: &str, dx: i32, dy: i32) -> Option<&str> {
        let rows = self.overlay_variant(style, progress)?.faces.get(master)?;
        rows.get(usize::try_from(dy).ok()?)?.get(usize::try_from(dx).ok()?)?.as_deref()
    }
}

fn overlay_styles(entity: &[Node], tiles: &[Node]) -> HashMap<String, Vec<OverlayVariant>> {
    let mut masters = HashMap::new();
    for face in ["N", "W", "S", "E"] {
        let first = block(tiles, "face", face)
            .and_then(|face| block(face, "layer", ""))
            .and_then(|layer| layer.iter().find_map(|node| match node {
                Node::Attribute(key, row) if key == "row" => row.split_whitespace().next(),
                _ => None,
            }));
        if let Some(first) = first {
            masters.insert(face, first.to_owned());
        }
    }
    let mut styles = HashMap::new();
    let Some(config) = block(entity, "component", "SpriteOverlayConfig") else { return styles };
    for node in config {
        let Node::Block(kind, style, variants) = node else { continue };
        if kind != "style" {
            continue;
        }
        let mut list = Vec::new();
        for variant in variants {
            let Node::Block(kind, progress, faces) = variant else { continue };
            let Some(progress) = (kind == "progress").then(|| progress.parse().ok()).flatten() else { continue };
            let mut by_master = HashMap::new();
            for face in faces {
                let Node::Block(kind, name, parts) = face else { continue };
                let (true, Some(master), Some(layer)) = (kind == "face", masters.get(name.as_str()), block(parts, "layer", "")) else {
                    continue;
                };
                let rows = layer.iter().filter_map(|node| match node {
                    Node::Attribute(key, row) if key == "row" => Some(
                        row.split_whitespace()
                            .map(|cell| (!matches!(cell, "true" | "false")).then(|| cell.to_owned()))
                            .collect(),
                    ),
                    _ => None,
                });
                by_master.insert(master.clone(), rows.collect());
            }
            list.push(OverlayVariant { progress, faces: by_master });
        }
        list.sort_by_key(|variant| variant.progress);
        styles.insert(style.clone(), list);
    }
    styles
}

#[derive(Clone, Debug)]
pub struct BuildTile {
    pub dx: i32,
    pub dy: i32,
    pub sprite: String,
}

impl BuildRecipe {
    pub fn sprite_for_rotation(&self, rotation: u8) -> Option<(bool, &str)> {
        let faces = [&self.west, &self.north, &self.east, &self.south];
        let start = usize::from(rotation.checked_sub(1)?);
        if start >= faces.len() {
            return None;
        }
        if let Some(sprite) = &self.single {
            return Some((false, sprite));
        }
        (start..start + faces.len()).find_map(|slot| {
            let slot = slot % faces.len();
            faces[slot].as_deref().map(|sprite| (slot == 1 || (matches!(self.kind, Kind::Stairs | Kind::Outdoor | Kind::Furniture | Kind::Container) && slot == 3), sprite))
        })
    }

    pub fn face_matches(&self, north: bool, sprite: &str) -> bool {
        if matches!(self.kind, Kind::CraftBench | Kind::DryingRack | Kind::LampPillar | Kind::CookingPit | Kind::Floor | Kind::Pole | Kind::Outdoor | Kind::Prop | Kind::Furniture) {
            return [
                &self.north,
                &self.west,
                &self.east,
                &self.south,
                &self.single,
            ]
            .into_iter()
            .flatten()
            .any(|face| face == sprite);
        }
        if self.kind == Kind::AnimalFixture {
            return self.fixture_sprites.iter().any(|name| name == sprite);
        }
        let options = if north {
            [&self.north, &self.south]
        } else {
            [&self.west, &self.east]
        };
        options.into_iter().flatten().any(|option| option == sprite)
            || (matches!(self.kind, Kind::Container | Kind::RainCollector)
                && self.south.as_deref() == Some(sprite))
    }
}

fn block<'a>(nodes: &'a [Node], kind: &str, key: &str) -> Option<&'a [Node]> {
    nodes.iter().find_map(|node| match node {
        Node::Block(k, id, nodes) if k == kind && id.eq_ignore_ascii_case(key) => {
            Some(nodes.as_slice())
        }
        _ => None,
    })
}

fn value<T: std::str::FromStr>(nodes: &[Node], key: &str, fallback: T) -> T {
    attribute(nodes, key)
        .and_then(|value| value.parse().ok())
        .unwrap_or(fallback)
}

fn input(node: &Node) -> Option<Material> {
    let Node::Line(row) = node else { return None };
    let row = row.strip_prefix("item ")?;
    let (count, option) = row.split_once(char::is_whitespace)?;
    let count = count.parse().ok()?;
    let (_, items) = option.split_once('[')?;
    let (items, tail) = items.split_once(']')?;
    let tag = option.trim_start().starts_with("tags[").then_some(items);
    let alternatives = if tag == Some("base:hammer") {
        vec![
            "Base.Hammer".to_owned(),
            "Base.HammerStone".to_owned(),
            "Base.BallPeenHammer".to_owned(),
        ]
    } else if tag.is_none() {
        items.split(';').map(str::trim).map(str::to_owned).collect()
    } else {
        Vec::new()
    };
    let flags = tail
        .split_whitespace()
        .find_map(|option| option.strip_prefix("flags[")?.strip_suffix(']'))
        .unwrap_or("");
    Some(Material {
        alternatives,
        tag: tag.map(str::to_owned),
        count,
        keep: tail.contains("mode:keep"),
        record: !flags.split(';').any(|flag| flag == "DontRecordInput"),
        wear_multiplier: flags
            .split(';')
            .filter_map(crate::craft_content::tool_wear_multiplier)
            .min(),
        require_full: flags.split(';').any(|flag| flag == "IsFull"),
        require_not_dull: flags.split(';').any(|flag| flag == "IsNotDull"),
        sharpness_check: flags.split(';').any(|flag| flag == "SharpnessCheck"),
    })
}

fn bench_spec(entity: &[Node], tiles: &[Node], kind: Kind) -> Option<Bench> {
    let component = block(
        entity,
        "component",
        if kind == Kind::CraftBench {
            "CraftBench"
        } else {
            "DryingCraftLogic"
        },
    )?;
    let ui = block(entity, "component", "UiConfig")?;
    if attribute(ui, "uiEnabled") != Some("true") {
        return None;
    }
    Some(Bench {
        skin: attribute(ui, "xuiSkin")?.to_owned(),
        style: attribute(ui, "entityStyle")?.to_owned(),
        recipe_query: attribute(component, "Recipes")?.to_owned(),
        thumpable: value(tiles, "isThumpable", true),
    })
}

// The second entity in this file has no CraftRecipe. It can be generated by
// Resource Garage without becoming a player construction recipe.
pub fn story_loom(media: &Path) -> Option<Bench> {
    let source = fs::read_to_string(media.join("scripts/generated/entities/agricultural/workstations/entity_simple_loom.txt")).ok()?;
    let tree = parse_nodes(&strip_comments(&source));
    let entity = block(block(&tree, "module", "Base")?, "entity", "Loom")?;
    bench_spec(entity, block(entity, "component", "SpriteConfig")?, Kind::CraftBench)
}

/// Zone stories install these workstations independently of player construction.
pub fn story_burners(media: &Path) -> HashMap<String, (String, Bench)> {
    let path = "scripts/generated/entities/blacksmith/workstations/entity_charcoal_burner.txt";
    let Ok(source) = fs::read_to_string(media.join(path)) else {
        return HashMap::new();
    };
    let tree = parse_nodes(&strip_comments(&source));
    block(&tree, "module", "Base")
        .unwrap_or_default()
        .iter()
        .filter_map(|node| {
            let Node::Block(kind, name, entity) = node else { return None };
            if kind != "entity" {
                return None;
            }
            let tiles = block(entity, "component", "SpriteConfig")?;
            let layer = block(block(tiles, "face", "SINGLE")?, "layer", "")?;
            // LightGreenBarrel has a leading empty cell ("false crafted_02_48").
            let sprite = attribute(layer, "row")?.split_whitespace().find(|&s| s != "false")?;
            let bench = bench_spec(entity, tiles, Kind::CraftBench)?;
            Some((sprite.to_owned(), (format!("Base.{name}"), bench)))
        })
        .collect()
}

fn recipe(name: &str, entity: &[Node], kind: Kind, actions: &[Node]) -> Option<BuildRecipe> {
    let tiles = block(entity, "component", "SpriteConfig")?;
    let craft = block(entity, "component", "CraftRecipe")?;
    if kind == Kind::Prop && !value(tiles, "isProp", false) {
        return None;
    }
    let mut footprint = HashMap::new();
    if kind == Kind::Gate && attribute(tiles, "dontNeedFrame") != Some("true") {
        return None;
    }
    if matches!(kind, Kind::CraftBench | Kind::DryingRack | Kind::Gate | Kind::Stairs | Kind::Prop | Kind::Furniture) {
        for face in ["N", "W", "S", "E", "SINGLE"] {
            let Some(layer) = block(tiles, "face", face).and_then(|face| block(face, "layer", "")) else {
                continue;
            };
            let rows: Vec<Vec<_>> = layer.iter().filter_map(|value| match value {
                Node::Attribute(key, row) if key == "row" => Some(row.split_whitespace().collect()),
                _ => None,
            }).collect();
            let width = rows.iter().map(Vec::len).max()?;
            if matches!(kind, Kind::CraftBench | Kind::Gate) && width == 1 && rows.len() == 1 {
                continue;
            }
            // Stock sizes the face by its widest row. The advanced forge has
            // three rows of widths 3, 1, 1. Racks require complete rectangles.
            let limit = match kind {
                Kind::CraftBench | Kind::Stairs => 3,
                Kind::Gate => 4,
                _ => 2,
            };
            if kind == Kind::Stairs && !matches!((width, rows.len()), (1, 3) | (3, 1)) {
                return None;
            }
            if kind == Kind::Gate && !matches!((width, rows.len()), (1, 2 | 4) | (2 | 4, 1)) {
                return None;
            }
            if !(1..=limit).contains(&width) || !(1..=limit).contains(&rows.len())
                || rows.iter().any(|row| row.is_empty() || kind == Kind::DryingRack && row.len() != width) {
                return None;
            }
            let mut shape = Vec::new();
            for dx in 0..width {
                for (dy, row) in rows.iter().enumerate() {
                    let Some(&sprite) = row.get(dx) else { continue };
                    if sprite == "false" && kind == Kind::CraftBench {
                        continue;
                    }
                    if matches!(sprite, "true" | "false") {
                        return None;
                    }
                    shape.push(BuildTile { dx: dx as i32, dy: dy as i32, sprite: sprite.into() });
                }
            }
            // SpriteConfigManager selects the first occupied tile in row order.
            // The build cursor can be on an empty corner of the bounding box.
            let master = shape.iter().enumerate()
                .min_by_key(|(_, tile)| (tile.dy, tile.dx))?.0;
            shape.swap(0, master);
            footprint.insert(shape[0].sprite.clone(), shape);
        }
        if kind == Kind::DryingRack
            && (footprint.is_empty() || block(entity, "component", "DryingCraftLogic").is_none())
        {
            return None;
        }
    }
    let tile = |face| {
        let layer = block(block(tiles, "face", face)?, "layer", "")?;
        // The build cursor anchors the first row. The second row of an
        // east-facing double trough is the storage tile, one square south.
        let row = if matches!(kind, Kind::CraftBench | Kind::DryingRack | Kind::Gate | Kind::Stairs | Kind::Prop | Kind::Furniture)
            || attribute(tiles, "OnCreate") == Some("BuildRecipeCode.feedingTrough.OnCreate")
        {
            layer.iter().find_map(|value| match value {
                Node::Attribute(key, row) if key == "row" => Some(row.as_str()),
                _ => None,
            })?
        } else {
            attribute(layer, "row")?
        };
        Some(row.split_whitespace().find(|&s| s != "false")?.to_owned())
    };
    let pair = |key| attribute(craft, key).and_then(|text| text.strip_prefix("Woodwork:"));
    let welded_fixture = matches!(kind, Kind::AnimalFixture | Kind::Gate | Kind::Wall | Kind::Frame | Kind::Window | Kind::Door | Kind::Stairs | Kind::Furniture | Kind::Container)
        && attribute(craft, "SkillRequired").is_some_and(|s| s.starts_with("MetalWelding:"));
    let masonry = matches!(kind, Kind::Frame | Kind::Wall | Kind::Window)
        && attribute(craft, "SkillRequired").is_some_and(|s| s.starts_with("Masonry:"));
    let mut skill_required = None;
    let mut skill_xp = None;
    // Stone cabinets award masonry XP and use concrete charges without a skill gate.
    let masonry_furniture = kind == Kind::Furniture
        && attribute(craft, "xpAward").is_some_and(|s| s.starts_with("Masonry:"));
    if welded_fixture || masonry || masonry_furniture || matches!(kind, Kind::Floor | Kind::CraftBench | Kind::DryingRack | Kind::Barricade(_) | Kind::CookingPit) {
        if let Some(skill) = attribute(craft, "SkillRequired") {
            let (skill, level) = skill.split_once(':')?;
            skill_required = Some((skill.to_owned(), level.parse().ok()?));
        }
        if let Some(xp) = attribute(craft, "xpAward") {
            let (skill, amount) = xp.split_once(':')?;
            let amount: f32 = amount.parse().ok()?;
            if !amount.is_finite() || amount < 0.0 {
                return None;
            }
            skill_xp = Some((skill.to_owned(), amount));
        }
    }
    let bench = if matches!(kind, Kind::CraftBench | Kind::DryingRack) {
        Some(bench_spec(entity, tiles, kind)?)
    } else {
        None
    };
    let collector = if kind == Kind::RainCollector {
        let fluid = block(entity, "component", "FluidContainer")?;
        let capacity = value(fluid, "Capacity", 0_f32);
        let rain_factor = value(fluid, "RainFactor", 0_f32);
        if !capacity.is_finite()
            || capacity <= 0.0
            || !rain_factor.is_finite()
            || rain_factor <= 0.0
        {
            return None;
        }
        Some(Collector {
            capacity,
            rain_factor,
        })
    } else {
        None
    };
    let fixture_sprites = if kind == Kind::AnimalFixture {
        if !welded_fixture && pair("SkillRequired").is_none() {
            return None;
        }
        tiles
            .iter()
            .filter_map(|node| match node {
                Node::Block(kind, _, contents) if kind == "face" => block(contents, "layer", ""),
                _ => None,
            })
            .flatten()
            .filter_map(|node| match node {
                Node::Attribute(key, value) if key == "row" => Some(value),
                _ => None,
            })
            .flat_map(|row| row.split_whitespace().map(str::to_owned))
            .collect()
    } else {
        Vec::new()
    };
    let default_bench_health =
        matches!(kind, Kind::Floor | Kind::LampPillar | Kind::Container | Kind::CraftBench | Kind::Outdoor | Kind::Furniture)
            && attribute(tiles, "health").is_none();
    let light = if kind == Kind::LampPillar {
        let mut offsets = HashMap::new();
        for face in ["W", "N", "E", "S"] {
            let config = block(tiles, "face", face)?;
            offsets.insert(tile(face)?, (
                value(config, "lightOffsetX", 0),
                value(config, "lightOffsetY", 0),
            ));
        }
        Some(PillarLight {
            radius: attribute(tiles, "lightRadius")?.parse().ok()?,
            fuel: attribute(tiles, "lightsourceFuel")?.to_owned(),
            offsets,
        })
    } else {
        None
    };
    let action = attribute(craft, "timedAction").and_then(|key| block(actions, "timedAction", key));
    Some(BuildRecipe {
        crafting_bank: action.and_then(|a| attribute(a, "sound")).map(str::to_owned),
        completion_sound: action.and_then(|a| attribute(a, "completionSound")).map(str::to_owned),
        light,
        entity_style: block(entity, "component", "UiConfig")
            .and_then(|ui| attribute(ui, "entityStyle")).map(str::to_owned),
        name: name.to_owned(),
        kind,
        need_to_learn: value(craft, "NeedToBeLearn", false),
        against_wall: value(tiles, "needToBeAgainstWall", false),
        corner: attribute(tiles, "corner").map(str::to_owned),
        north: tile("N"),
        west: tile("W"),
        north_open: tile("N_OPEN"),
        west_open: tile("W_OPEN"),
        south: tile("S"),
        east: tile("E"),
        single: matches!(kind, Kind::CraftBench | Kind::CookingPit | Kind::Floor | Kind::Pole | Kind::Prop).then(|| tile("SINGLE")).flatten(),
        health: value(tiles, "health", if default_bench_health || matches!(kind, Kind::Gate | Kind::Door | Kind::Frame)
            || masonry || (welded_fixture && kind != Kind::AnimalFixture) { 0 } else { 100 }),
        bonus_health: value(tiles, "bonusHealth", 0),
        skill_base_health: value(tiles, "skillBaseHealth", if default_bench_health || kind == Kind::Pole { 20 } else { 0 }),
        carpentry: pair("SkillRequired")
            .and_then(|level| level.parse().ok())
            .unwrap_or(0),
        experience: pair("xpAward").and_then(|xp| xp.parse().ok()).unwrap_or(0),
        time: value(craft, "time", 100),
        previous: attribute(tiles, "previousStage")
            .unwrap_or("")
            .split(';')
            .filter(|name| !name.is_empty())
            .map(str::to_owned)
            .collect(),
        fixture_sprites,
        collector,
        bench,
        skill: skill_required,
        skill_xp,
        overlays: if kind == Kind::DryingRack { overlay_styles(entity, tiles) } else { HashMap::new() },
        footprint,
        thumpable: value(tiles, "isThumpable", true),
        wear_skills: ["SkillRequired", "xpAward", "AutoLearnAny", "AutoLearnAll"]
            .into_iter()
            .filter_map(|key| attribute(craft, key))
            .flat_map(|value| value.split(';'))
            .filter_map(|entry| {
                entry
                    .trim()
                    .split_once(':')
                    .map(|(skill, _)| skill.to_owned())
            })
            .collect(),
        materials: block(craft, "inputs", "")?
            .iter()
            .filter_map(input)
            .collect(),
    })
}

pub fn load(media: &Path) -> HashMap<String, BuildRecipe> {
    const FILES: &[(&str, Kind)] = &[
        ("walls/entity_brick_floor.txt", Kind::Floor),
        ("walls/entity_metal_floorlvl1.txt", Kind::Floor),
        ("walls/entity_floor_dirt.txt", Kind::Floor),
        ("walls/entity_floor_gravel.txt", Kind::Floor),
        ("walls/entity_floor_sand.txt", Kind::Floor),
        ("walls/entity_wood_floorlvl1.txt", Kind::Floor),
        ("walls/entity_wood_floorlvl2.txt", Kind::Floor),
        ("walls/entity_wood_floorlvl3.txt", Kind::Floor),
        ("fences_low/entity_logfenceopen.txt", Kind::Gate),
        ("walls/entity_wood_fencegate.txt", Kind::Gate),
        ("walls/entity_wood_doubledoor.txt", Kind::Gate),
        ("walls/entity_metal_doublepolegate.txt", Kind::Gate),
        ("walls/entity_metal_doublewiregate.txt", Kind::Gate),
        ("walls/entity_metal_polefencegate.txt", Kind::Gate),
        ("walls/entity_metal_polefencegatesmall.txt", Kind::Gate),
        ("walls/entity_metal_wirefencegate.txt", Kind::Gate),
        ("walls/entity_metal_wirefencegatesmall.txt", Kind::Gate),
        ("fences_low/entity_logfence.txt", Kind::Wall),
        ("fences_low/entity_stickfence.txt", Kind::Wall),
        ("walls/entity_wood_fencelvl1.txt", Kind::Wall),
        ("walls/entity_wood_fencelvl2.txt", Kind::Wall),
        ("walls/entity_wood_fencelvl3.txt", Kind::Wall),
        ("walls/entity_wood_fencebarbedwirelvl1.txt", Kind::Wall),
        ("walls/entity_metal_wallframe.txt", Kind::Frame),
        ("walls/entity_metal_walllvl1.txt", Kind::Wall),
        ("walls/entity_metal_doorframelvl1.txt", Kind::Frame),
        ("walls/entity_metal_windowframelvl1.txt", Kind::Window),
        ("walls/entity_metal_doorlvl1.txt", Kind::Door),
        ("walls/entity_metal_walllvl2.txt", Kind::Wall),
        ("walls/entity_metal_doorframelvl2.txt", Kind::Frame),
        ("walls/entity_metal_windowframelvl2.txt", Kind::Window),
        ("walls/entity_metal_doorlvl2.txt", Kind::Door),
        ("walls/entity_metal_bigmetalfence.txt", Kind::Wall),
        ("walls/entity_metal_bigwirefence.txt", Kind::Wall),
        ("walls/entity_metal_smallpolefence.txt", Kind::Wall),
        ("walls/entity_metal_smallwirefence.txt", Kind::Wall),
        ("walls/entity_metal_fencelvl1.txt", Kind::Wall),
        ("walls/entity_metal_fencelvl2.txt", Kind::Wall),
        ("walls/entity_brick_walllvl1.txt", Kind::Wall),
        ("walls/entity_brick_doorframelvl1.txt", Kind::Frame),
        ("walls/entity_brick_windowframelvl1.txt", Kind::Window),
        ("walls/entity_brick_walllvl2.txt", Kind::Wall),
        ("walls/entity_brick_doorframelvl2.txt", Kind::Frame),
        ("walls/entity_brick_windowframelvl2.txt", Kind::Window),
        ("walls/entity_stone_wall.txt", Kind::Wall),
        ("walls/entity_stone_doorframe.txt", Kind::Frame),
        ("walls/entity_stone_windowframe.txt", Kind::Window),
        ("walls/entity_brick_fencelvl2.txt", Kind::Wall),
        ("walls/entity_logwall.txt", Kind::Wall),
        ("walls/entity_woodenwallframe.txt", Kind::Frame),
        ("walls/entity_wood_walllvl1.txt", Kind::Wall),
        ("walls/entity_wood_walllvl2.txt", Kind::Wall),
        ("walls/entity_wood_walllvl3.txt", Kind::Wall),
        ("outdoors/entity_leanto_shelter.txt", Kind::Prop),
        ("outdoors/entity_tarp_shelter.txt", Kind::Prop),
        ("outdoors/entity_leather_shelter.txt", Kind::Prop),
        ("furniture/entity_log_stool.txt", Kind::Prop),
        ("furniture/entity_other_log_stool.txt", Kind::Prop),
        ("furniture/entity_log_bench.txt", Kind::Furniture),
        ("furniture/entity_log_table.txt", Kind::Furniture),
        ("furniture/entity_rugged_stool.txt", Kind::Furniture),
        ("furniture/entity_rugged_table.txt", Kind::Furniture),
        ("furniture/entity_carpentry_chair_lvl1.txt", Kind::Furniture),
        ("furniture/entity_carpentry_chair_lvl2.txt", Kind::Furniture),
        ("furniture/entity_carpentry_chair_lvl3.txt", Kind::Furniture),
        ("furniture/entity_carpentry_table_lvl1.txt", Kind::Furniture),
        ("furniture/entity_carpentry_table_lvl2.txt", Kind::Furniture),
        ("furniture/entity_carpentry_table_lvl3.txt", Kind::Furniture),
        ("furniture/entity_carpentry_tablesmall_lvl1.txt", Kind::Furniture),
        ("furniture/entity_carpentry_tablesmall_lvl2.txt", Kind::Furniture),
        ("furniture/entity_carpentry_tablesmall_lvl3.txt", Kind::Furniture),
        ("furniture/entity_carpentry_bookcase_lvl1.txt", Kind::Furniture),
        ("furniture/entity_carpentry_bookcase_lvl2.txt", Kind::Furniture),
        ("furniture/entity_carpentry_bookcasesmall_lvl1.txt", Kind::Furniture),
        ("furniture/entity_carpentry_bookcasesmall_lvl2.txt", Kind::Furniture),
        ("furniture/entity_carpentry_tabledrawer_lvl1.txt", Kind::Furniture),
        ("furniture/entity_carpentry_tabledrawer_lvl2.txt", Kind::Furniture),
        ("furniture/entity_carpentry_tabledrawer_lvl3.txt", Kind::Furniture),
        ("furniture/entity_rugged_bookcase.txt", Kind::Furniture),
        ("furniture/entity_rugged_bookcasesmall.txt", Kind::Furniture),
        ("furniture/entity_carpentry_barelement_lvl1.txt", Kind::Container),
        ("furniture/entity_carpentry_barelement_lvl2.txt", Kind::Container),
        ("furniture/entity_carpentry_barelement_lvl3.txt", Kind::Container),
        ("furniture/entity_carpentry_barelementcorner_lvl1.txt", Kind::Container),
        ("furniture/entity_carpentry_barelementcorner_lvl2.txt", Kind::Container),
        ("furniture/entity_carpentry_barelementcorner_lvl3.txt", Kind::Container),
        ("outdoors/entity_sandbagwall.txt", Kind::Outdoor),
        ("outdoors/entity_wood_sign.txt", Kind::Outdoor),
        ("outdoors/entity_wood_picket.txt", Kind::Outdoor),
        ("outdoors/entity_wood_stake.txt", Kind::Outdoor),
        ("outdoors/entity_wood_cross.txt", Kind::Outdoor),
        ("outdoors/entity_rugged_cross.txt", Kind::Outdoor),
        ("outdoors/entity_stone_cairn.txt", Kind::Outdoor),
        ("outdoors/entity_skull_poleantlers.txt", Kind::Outdoor),
        ("outdoors/entity_skull_polebull.txt", Kind::Outdoor),
        ("outdoors/entity_skull_polecow.txt", Kind::Outdoor),
        ("outdoors/entity_skull_poledeer.txt", Kind::Outdoor),
        ("outdoors/entity_skull_poleDeerDoe.txt", Kind::Outdoor),
        ("outdoors/entity_skull_polepig.txt", Kind::Outdoor),
        ("outdoors/entity_skull_polesheep.txt", Kind::Outdoor),
        ("stairs/entity_log_stairs.txt", Kind::Stairs),
        ("stairs/entity_carpentry_stairs.txt", Kind::Stairs),
        ("stairs/entity_welding_stairs.txt", Kind::Stairs),
        ("walls/entity_log_doorframelvl1.txt", Kind::Frame),
        ("walls/entity_log_windowframelvl1.txt", Kind::Window),
        ("walls/entity_woodenpole.txt", Kind::Pole),
        ("walls/entity_wood_doorframelvl1.txt", Kind::Frame),
        ("walls/entity_wood_doorframelvl2.txt", Kind::Frame),
        ("walls/entity_wood_doorframelvl3.txt", Kind::Frame),
        ("walls/entity_woodendoorlvl1.txt", Kind::Door),
        ("walls/entity_woodendoorlvl2.txt", Kind::Door),
        ("walls/entity_woodendoorlvl3.txt", Kind::Door),
        ("walls/entity_wood_windowframelvl1.txt", Kind::Window),
        ("walls/entity_wood_windowframelvl2.txt", Kind::Window),
        ("walls/entity_wood_windowframelvl3.txt", Kind::Window),
        ("barricades/entity_barricade_planks.txt", Kind::Barricade(BarricadeMaterial::Plank)),
        ("barricades/entity_barricade_metalsheet.txt", Kind::Barricade(BarricadeMaterial::MetalSheet)),
        ("barricades/entity_barricade_metalbar.txt", Kind::Barricade(BarricadeMaterial::MetalBar)),
        ("furniture/entity_carpentry_crate_lvl1.txt", Kind::Container),
        ("furniture/entity_carpentry_crate_lvl2.txt", Kind::Container),
        ("furniture/entity_welding_counter_lvl1.txt", Kind::Furniture),
        ("furniture/entity_welding_counter_lvl2.txt", Kind::Furniture),
        ("furniture/entity_welding_countercorner_lvl1.txt", Kind::Container),
        ("furniture/entity_welding_countercorner_lvl2.txt", Kind::Container),
        ("furniture/entity_welding_lockersmall_lvl1.txt", Kind::Container),
        ("furniture/entity_welding_lockersmall_lvl2.txt", Kind::Container),
        ("furniture/entity_welding_lockerbig_lvl1.txt", Kind::Container),
        ("furniture/entity_welding_lockerbig_lvl2.txt", Kind::Container),
        ("furniture/entity_welding_crate_lvl1.txt", Kind::Container),
        ("furniture/entity_welding_crate_lvl2.txt", Kind::Container),
        ("furniture/entity_carpentry_shelves_lvl1.txt", Kind::Furniture),
        ("furniture/entity_carpentry_shelves_lvl2.txt", Kind::Furniture),
        ("furniture/entity_carpentry_shelvesdouble_lvl1.txt", Kind::Furniture),
        ("furniture/entity_welding_shelves_lvl1.txt", Kind::Furniture),
        ("furniture/entity_welding_shelves_lvl2.txt", Kind::Furniture),
        ("furniture/entity_carpentry_coffin.txt", Kind::Furniture),
        ("furniture/entity_carpentry_bed.txt", Kind::Furniture),
        ("furniture/entity_stone_cabinet.txt", Kind::Furniture),
        ("furniture/entity_welding_barreloven.txt", Kind::CookingPit),
        ("furniture/entity_wood_windowglass.txt", Kind::WindowGlass),
        ("outdoors/entity_campfire.txt", Kind::Campfire),
        ("agricultural/workstations/entity_cooking_pit.txt", Kind::CookingPit),
        ("agricultural/workstations/entity_simple_cooking_pit.txt", Kind::CookingPit),
        ("outdoors/entity_composter.txt", Kind::Composter),
        ("outdoors/entity_wood_lamppillar.txt", Kind::LampPillar),
        ("outdoors/entity_chopping_block.txt", Kind::CraftBench),
        ("outdoors/entity_raincollector.txt", Kind::RainCollector),
        ("outdoors/entity_amphora.txt", Kind::RainCollector),
        (
            "outdoors/entity_raincollector_tarp.txt",
            Kind::RainCollector,
        ),
        (
            "animals/workstations/entity_chickenhutch.txt",
            Kind::AnimalFixture,
        ),
        (
            "animals/workstations/entity_feedingtrough.txt",
            Kind::AnimalFixture,
        ),
        (
            "animals/workstations/entity_butcher_hook.txt",
            Kind::AnimalFixture,
        ),
        (
            "pottery/workstations/entity_hand_press.txt",
            Kind::CraftBench,
        ),
        (
            "pottery/workstations/entity_pottery_wheel.txt",
            Kind::CraftBench,
        ),
        (
            "pottery/workstations/entity_pottery_bench.txt",
            Kind::CraftBench,
        ),
        (
            "pottery/workstations/entity_kiln_small.txt",
            Kind::CraftBench,
        ),
        (
            "pottery/workstations/entity_kiln_large.txt",
            Kind::CraftBench,
        ),
        (
            "animals/workstations/entity_spinning_wheel.txt",
            Kind::CraftBench,
        ),
        ("animals/workstations/entity_butter_churn.txt", Kind::CraftBench),
        ("agricultural/workstations/entity_ripple_comb.txt", Kind::CraftBench),
        ("agricultural/workstations/entity_scutching_board.txt", Kind::CraftBench),
        ("agricultural/workstations/entity_heckle_comb.txt", Kind::CraftBench),
        ("agricultural/workstations/entity_simple_loom.txt", Kind::CraftBench),
        ("agricultural/workstations/entity_stone_mill.txt", Kind::CraftBench),
        ("blacksmith/workstations/entity_charcoal_burner.txt", Kind::CraftBench),
        ("blacksmith/workstations/entity_charcoal_pit.txt", Kind::CraftBench),
        ("blacksmith/workstations/entity_dome_kiln.txt", Kind::CraftBench),
        ("blacksmith/workstations/entity_forge_i.txt", Kind::CraftBench),
        ("blacksmith/workstations/entity_forge_ii.txt", Kind::CraftBench),
        ("blacksmith/workstations/entity_forge_iii.txt", Kind::CraftBench),
        ("blacksmith/workstations/entity_furnace_i.txt", Kind::CraftBench),
        ("blacksmith/workstations/entity_furnace_ii.txt", Kind::CraftBench),
        ("blacksmith/workstations/entity_furnace_iii.txt", Kind::CraftBench),
        (
            "agricultural/workstations/entity_stone_quern.txt",
            Kind::CraftBench,
        ),
        (
            "blacksmith/workstations/entity_grindstone.txt",
            Kind::CraftBench,
        ),
        (
            "agricultural/workstations/entity_Drying_Rack.txt",
            Kind::DryingRack,
        ),
        (
            "agricultural/workstations/entity_Herb_Drying_Rack.txt",
            Kind::DryingRack,
        ),
        // Holds two plain benches (SofteningBeam, TanninBarrel) and the three leather racks,
        // which are recognised per entity by their DryingCraftLogic component.
        (
            "animals/workstations/entity_leather_prep.txt",
            Kind::CraftBench,
        ),
    ];
    let actions = fs::read_to_string(media.join("scripts/generated/timedactions.txt"))
        .map(|s| parse_nodes(&strip_comments(&s))).unwrap_or_default();
    let actions = block(&actions, "module", "Base").unwrap_or_default();
    let mut recipes = HashMap::new();
    for &(file, kind) in FILES {
        let Ok(text) = fs::read_to_string(media.join("scripts/generated/entities").join(file))
        else {
            continue;
        };
        let tree = parse_nodes(&strip_comments(&text));
        let Some(module) = block(&tree, "module", "Base") else {
            continue;
        };
        for node in module {
            let Node::Block(label, name, entity) = node else {
                continue;
            };
            if label != "entity" {
                continue;
            }
            // The leather-prep file mixes plain benches with drying racks.
            let kind = if block(entity, "component", "DryingCraftLogic").is_some() {
                Kind::DryingRack
            } else {
                kind
            };
            if let Some(recipe) = recipe(name, entity, kind, actions) {
                recipes.insert(recipe.name.clone(), recipe);
            }
            if !matches!(
                kind,
                Kind::AnimalFixture | Kind::RainCollector | Kind::DryingRack | Kind::Composter
            ) && !file.ends_with("entity_leather_prep.txt")
                && !file.ends_with("entity_charcoal_burner.txt")
            {
                break;
            }
        }
    }
    recipes
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn construction_bonus_only_scales_the_window_bonus() {
        let all = load(&Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets"));
        for (setting, expected) in [(1, 200), (2, 280), (3, 400), (4, 520), (5, 600)] {
            let sandbox = crate::population::Sandbox::parse(&format!("ConstructionBonusPoints = {setting},"));
            for name in ["BrickWindowFrameLvl1", "BrickWindowFrameLvl2", "StoneWindowFrame",
                "MetalWindowFrameLvl1", "MetalWindowFrameLvl2"] {
                assert_eq!(all[name].scaled_bonus_health(sandbox.construction_bonus_points), expected);
            }
            assert_eq!(all["StoneWall"].scaled_bonus_health(sandbox.construction_bonus_points), 0);
        }
    }

    #[test]
    fn stock_construction_definitions_require_their_declared_materials_and_faces() {
        let media = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
        let all = load(&media);
        let pillar = &all["WoodLampPillar"];
        let light = pillar.light.as_ref().unwrap();
        assert_eq!((light.radius, light.fuel.as_str()), (10, "Base.Battery"));
        for (rotation, offset) in [(1, (-4, 0)), (2, (0, -4)), (3, (4, 0)), (4, (0, 4))] {
            let (_, sprite) = pillar.sprite_for_rotation(rotation).unwrap();
            assert_eq!(light.offsets[sprite], offset);
        }
        assert_eq!(pillar.materials.len(), 5);
        assert_eq!(pillar.materials[4].tag.as_deref(), Some("base:flashlightpillar"));
        let log = &all["LogWall"];
        assert_eq!(log.kind, Kind::Wall);
        assert!(log.previous.is_empty());
        assert!(log.face_matches(true, "carpentry_02_81"));
        assert!(log.face_matches(false, "carpentry_02_80"));
        assert_eq!((log.health, log.skill_base_health), (500, 50));
        assert_eq!(log.materials.len(), 2);
        assert_eq!(log.materials[0].alternatives, ["Base.Log"]);
        assert_eq!(log.materials[1].alternatives.len(), 5);
        assert!(log.materials.iter().all(|m| m.count == 4 && !m.keep));
        let crate_recipe = &all["Wood_Crate_Lvl1"];
        assert_eq!((crate_recipe.health, crate_recipe.skill_base_health), (0, 20));
        assert_eq!(crate_recipe.carpentry, 3);
        assert_eq!(crate_recipe.materials.len(), 3);
        assert!(crate_recipe.materials[0].keep);
        assert_eq!(crate_recipe.materials[1].alternatives, ["Base.Plank"]);
        assert_eq!(crate_recipe.materials[1].count, 4);
        assert!(crate_recipe.face_matches(false, "carpentry_01_19"));
        let wall = &all["WoodenWallLvl1"];
        assert_eq!(wall.previous[0], "WoodenWallFrame");
        assert!(!wall.face_matches(true, wall.west.as_deref().unwrap()));
        assert!(all["WoodenDoorLvl1"].north_open.is_some());
        // ISBuildIsoEntity clamps omitted base health to zero before adding skill.
        for level in 1..=3 {
            for family in ["WoodDoorFrameLvl", "WoodenDoorLvl"] {
                let recipe = &all[&format!("{family}{level}")];
                assert_eq!((recipe.health, recipe.skill_base_health), (0, 300));
            }
        }
        assert_eq!(all["LogDoorFrameLvl1"].health, 500);
        let amphora = &all["Amphora"];
        let reservoir = amphora.collector.as_ref().unwrap();
        assert_eq!(reservoir.capacity, 300.0);
        assert_eq!(reservoir.rain_factor, 0.4);
        assert_eq!(amphora.materials[0].tag.as_deref(), Some("base:masonstrowel"));
        assert!(amphora.materials[0].keep);
        assert_eq!(amphora.materials[1].alternatives, ["Base.Clay"]);
        assert_eq!(amphora.materials[1].count, 10);
        assert!(amphora.face_matches(true, "crafted_04_33"));
        assert!(amphora.face_matches(false, "crafted_04_35"));
        assert!(!all.contains_key("AmphoraClosed"));
    }
}
