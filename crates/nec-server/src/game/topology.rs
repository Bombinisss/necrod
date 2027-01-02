use super::{
    generators::{self, Placed},
    medical::crafting::{craft_skill_level, held_weapon_level, wear_tool},
    Game, Target,
};
use nec_game::inventory::{
    ApplianceFoodPass, ApplianceFoodUpdates, BuiltContainer, Inventory, ItemEdit, Reject,
};
use nec_game::{
    body_damage::BodyHealth,
    build_content::{self, BarricadeMaterial, BuildRecipe, Kind},
};
use nec_persist::{Key, StoreWrite};
use nec_world::map::SurfaceMark;
use nec_proto::chunk::ObjectPos;
use nec_proto::inventory::{ContainerId, SyncIsoObject};
use nec_proto::item::ItemRecord;
use nec_proto::map_object::{LaundryKind, LaundrySave, ObjectBody, WindowSync, CLASS_BROKEN_GLASS};
use nec_proto::services::{put_i16, put_i32, put_i64, put_utf};
use nec_proto::timed_action::{self, Argument, Arguments, TimedRequest};
use nec_proto::{PacketType, Reader};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::io;
use std::path::Path;

pub(super) mod barricades;
mod editor;
mod editor_keys;
mod editor_fences;
mod editor_mannequins;
mod editor_bodies;
mod editor_zombies;
mod editor_enclosure;
mod floors;
pub(super) mod pillar;
mod sheet;
pub(super) use sheet::Sheet;
mod passage;
mod window_rope;
pub(super) use window_rope::WindowRope;
mod container_reach;
mod heat_vision;
pub(super) use heat_vision::VisionSquares;
pub(super) mod grass;
pub(super) mod ashes;
pub(super) mod gather;
pub(super) mod soil;
pub(super) mod graves;
pub(super) mod cold;
pub(super) mod trees;
pub(super) mod land_traps;
mod movable_plumbing;
mod movable_storage;
mod moveable_repair;
mod trashed;
pub(super) mod projectile;
mod rain_collectors;
mod water_dispenser;
mod sledgehammer;
pub(super) use rain_collectors::CollectorState;
pub(in crate::game) use water_dispenser::DispenserSwap;
pub(in crate::game) use water_dispenser::dispenser_write;
pub(super) use movable_plumbing::FixturePlacement;
pub(super) use movable_plumbing::FixturePickup;
pub(super) use movable_plumbing::FixtureMove;

const PREFIX: &str = "m8:square:";
const CLEANED_GRIME: &str = "map:cleaned-grime:";
const CLEANED_GRAFFITI: &str = "map:cleaned-graffiti:";
const REMOVED_MAP_OBJECTS: &str = "map:removed-object:";
const LEGACY_WOODWORK: &str = "m8:build:skill:";
const OCCUPIED_BUILD_EDGE: &str = "construction edge is occupied";
const METAL_SKILL_TOO_LOW: &str = "metalworking skill is too low";
pub(super) const MAX_DYNAMIC_OBJECTS: usize = 48;
pub(super) type At = (i32, i32, i32);

struct SavingDoor {
    at: At,
    index: i16,
    state: (bool, bool, bool, i32),
    previous_health: i32,
}

struct ZombieThump {
    zombie: i16,
    at: At,
    received_ms: u64,
    body: Vec<u8>,
}

enum DamageSource {
    Animal(i16),
    Zombie,
    Other,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum WindowAction {
    Smash = 0,
    RemoveGlass = 1,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct WindowJob {
    at: At,
    authored_index: usize,
    built_id: Option<i32>,
    action: WindowAction,
}

fn grain_rack_capacity() -> u16 {
    20
}

fn grain_rack_anim() -> String {
    "Untie_High".to_owned()
}
pub type DynamicChunkObject = (ObjectPos, i32, ObjectBody);

fn site_index(chunk: &nec_world::Chunk, (x, y, z): At) -> Option<usize> {
    let local = (x.rem_euclid(8), y.rem_euclid(8), z);
    chunk.squares.iter().position(|square| {
        (i32::from(square.x), i32::from(square.y), square.z) == local
    })
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(super) struct BenchFootprint {
    #[serde(default)]
    moved: bool,
    #[serde(default)]
    materials: BuildMaterials,
    #[serde(default)]
    rotated: bool,
    #[serde(default)]
    previous_move: bool,
    pub master: bool,
    origin: At,
    master_id: i32,
    other: At,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    extensions: Vec<At>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(super) struct FurnitureBuild {
    time: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[serde(alias = "storage_style")]
    entity_style: Option<String>,
    #[serde(default)]
    against_wall: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    corner: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    storage: Option<(String, i32)>,
    // Older saves only contain the two-face BuildWallNoTool furniture.
    #[serde(default)]
    rotation: u8,
    #[serde(default)]
    crafting_bank: Option<String>,
    #[serde(default)]
    completion_sound: Option<String>,
    material_order: Vec<String>,
    // A placed moveable stores item condition in modData instead of the
    // original construction table. Existing built objects retain their table.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    moved_condition: Option<(u8, u8)>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(super) enum Form {
    Mannequin(editor_mannequins::Display),
    Outdoor {
        // ISBuildIsoEntity also uses this thumpable for crafted furniture.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        furniture: Option<FurnitureBuild>,
        style: String,
        north: bool,
        blocks_placement: bool,
        can_pass_through: bool,
        hoppable: bool,
        thumpable: bool,
        materials: BuildMaterials,
    },
    Pillar(pillar::Pillar),
    LandTrap(land_traps::LandTrap),
    Grave(graves::Half),
    RainCollector(CollectorState),
    EmptyDispenser,
    Sheet { north: bool, open: bool, closed_sprite: i32 },
    CraftBench {
        north: bool,
        skin: String,
        style: String,
        recipe_query: String,
        #[serde(default)]
        footprint: Option<BenchFootprint>,
        thumpable: bool,
        #[serde(default)]
        blocks_placement: bool,
        #[serde(default)]
        can_pass_through: bool,
    },
    DryingRack {
        north: bool,
        master: bool,
        master_id: i32,
        origin: At,
        skin: String,
        style: String,
        recipe_query: String,
        thumpable: bool,
        blocks_placement: bool,
        can_pass_through: bool,
        /// Authored resource capacity and action animation. Racks saved before these existed
        /// were all grain racks, whose authored values are the defaults.
        #[serde(default = "grain_rack_capacity")]
        capacity: u16,
        #[serde(default = "grain_rack_anim")]
        anim: String,
        /// Applied SpriteOverlayConfig style (component 24), kept on the master row.
        #[serde(default)]
        overlay: Option<String>,
    },
    Furniture { storage: Option<(String, i32)> },
    StashStorage { kind: String },
    MovedPipedFixture {
        connected: bool,
        #[serde(default)]
        render_y_offset: i16,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        item_registry: Option<i16>,
    },
    MovedLaundry {
        kind: MovedLaundryKind,
        capacity: i32,
        connected: bool,
        item_registry: i16,
    },
    Thumpable {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[serde(alias = "storage_build")]
        entity_build: Option<Box<FurnitureBuild>>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        finish: Option<Box<super::painting::WallFinish>>,
        #[serde(default)]
        materials: BuildMaterials,
        north: bool,
        frame: bool,
        door: bool,
        open: bool,
        open_sprite: Option<i32>,
        lock_key: i32,
        lock_code: i32,
        padlocked: bool,
        container: bool,
    },
    Barricade {
        direction: u8,
        planks: [i16; 4],
        #[serde(default)]
        metal_health: i16,
        #[serde(default)]
        metal_bar_health: i16,
    },
    Generator(Placed),
    Charger(super::chargers::Placed),
    Campfire {
        #[serde(default)]
        authored: bool,
        fuel: f64,
        lit: bool,
        #[serde(default)]
        capacity: i32,
    },
    Fixture {
        class: u8,
        special: bool,
        header: u8,
        body: Vec<u8>,
    },
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(super) struct Object {
    pub id: i32,
    pub name: String,
    pub sprite: i32,
    pub health: i32,
    pub max_health: i32,
    pub form: Form,
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
pub(super) enum MovedLaundryKind {
    Washer,
    Dryer,
    Combination,
}

impl MovedLaundryKind {
    pub(super) fn from_kind(kind: LaundryKind) -> Option<Self> {
        match kind {
            LaundryKind::Washer => Some(Self::Washer),
            LaundryKind::Dryer => Some(Self::Dryer),
            LaundryKind::Combination => Some(Self::Combination),
            LaundryKind::Stacked => None,
        }
    }

    pub(super) fn kind(self) -> LaundryKind {
        match self {
            Self::Washer => LaundryKind::Washer,
            Self::Dryer => LaundryKind::Dryer,
            Self::Combination => LaundryKind::Combination,
        }
    }

    pub(super) fn plumbing(self, connected: bool) -> Option<bool> {
        (!matches!(self, Self::Dryer)).then_some(connected)
    }

    fn container_type(self, dryer_mode: bool) -> &'static str {
        match self {
            Self::Dryer => "clothingdryer",
            Self::Combination if dryer_mode => "clothingdryer",
            Self::Washer | Self::Combination => "clothingwasher",
        }
    }

    pub(super) fn body(
        self,
        state: LaundrySave,
        mut container: nec_proto::item::ItemContainerData,
        connected: bool,
    ) -> ObjectBody {
        container.kind = self.container_type(state.dryer_mode).to_owned();
        container.explored = true;
        state.moved_body(self.kind(), container, self.plumbing(connected))
    }
}

impl Object {
    pub(super) fn is_built_fireplace(&self) -> bool {
        matches!(self.name.as_str(), "Cooking_Pit" | "Simple_Cooking_Pit" | "BarrelOven")
    }

    pub(super) fn is_composter(&self) -> bool {
        matches!(&self.form, Form::Furniture { storage: Some((kind, _)) } if kind == "composter")
    }

    pub(super) fn is_built_window_frame(&self) -> bool {
        matches!(
            self.name.as_str(),
            "WoodenWindowFrameLvl1" | "WoodenWindowFrameLvl2" | "WoodenWindowFrameLvl3"
                | "LogWindowFrameLvl1" | "StoneWindowFrame" | "BrickWindowFrameLvl1" | "BrickWindowFrameLvl2"
                | "MetalWindowFrameLvl1" | "MetalWindowFrameLvl2"
        )
    }

    pub(super) fn container(&self) -> Option<(String, i32)> {
        match self.form {
            Form::Thumpable { container: true, ref entity_build, .. } => entity_build.as_ref()
                .and_then(|b| b.storage.clone())
                .or_else(|| Some(("crate".to_owned(), if self.name == "Wood_Crate_Lvl1" { 40 } else { 25 }))),
            Form::Mannequin(_) => Some(("mannequin".into(), 50)),
            Form::Furniture { ref storage } => storage.clone(),
            Form::Outdoor { furniture: Some(ref build), .. } => build.storage.clone(),
            Form::StashStorage { ref kind } => Some((kind.clone(), 50)),
            Form::MovedLaundry { kind, capacity, .. } => {
                Some((kind.container_type(false).to_owned(), capacity))
            }
            Form::Campfire { capacity, .. } => Some(("campfire".to_owned(), capacity)),
            _ => None,
        }
    }

    pub(super) fn body(&self, inventory: Option<&nec_proto::item::ItemContainerData>) -> ObjectBody {
        self.body_with_overlay(inventory, None)
    }

    /// `overlay` is the tile's stock IsoObject overlay sprite (rack tiles only).
    pub(super) fn body_with_overlay(
        &self,
        inventory: Option<&nec_proto::item::ItemContainerData>,
        overlay_sprite: Option<&str>,
    ) -> ObjectBody {
        if self.name == "EnclosureFence" && matches!(self.form, Form::Outdoor { .. }) {
            return editor_enclosure::fence_body(self);
        }
        // The extra post is a bare IsoThumpable, without the recipe entity.
        if self.name == "StairSupport" {
            let mut flags = 0x40_0100_0020_u64;
            if matches!(self.form, Form::Thumpable { north: true, .. }) { flags |= 4; }
            if self.health != 500 { flags |= 16; }
            let mut body = flags.to_be_bytes().to_vec();
            if self.health != 500 { put_i32(&mut body, self.health); }
            put_i32(&mut body, self.sprite);
            put_utf(&mut body, "ZombieThumpGeneric");
            return ObjectBody::Custom { class: 18, special: true, header: 32, body };
        }
        match &self.form {
            Form::Outdoor { furniture, style, north, blocks_placement, can_pass_through, hoppable, thumpable, materials } => {
                let mut body = vec![8];
                let name = self.name.strip_suffix(":panel").unwrap_or(&self.name);
                put_utf(&mut body, name);
                if let Some((kind, capacity)) = furniture.as_ref().and_then(|b| b.storage.as_ref()) {
                    // IsoObject creates the sprite's container before saving the entity.
                    put_i16(&mut body, 0x1002);
                    body.push(1);
                    let mut empty = nec_proto::item::ItemContainerData::new(kind, *capacity);
                    empty.explored = true;
                    inventory.unwrap_or(&empty).write(&mut body);
                    put_build_component_list(&mut body, name, name != self.name, Some(style));
                } else {
                    put_styled_components(&mut body, name, name != self.name, Some(style));
                }
                let mut flags = 8_u64 | 32 | 131_072;
                if furniture.is_some() {
                    flags |= (1 << 21) | (1 << 38);
                }
                if furniture.is_none() || self.health != self.max_health { flags |= 16; }
                if *north { flags |= 4; }
                if *blocks_placement { flags |= 8_388_608; }
                if *can_pass_through { flags |= 65_536; }
                if *hoppable { flags |= 33_554_432; }
                if *thumpable { flags |= 16_777_216; }
                if !materials.is_empty() { flags |= 1_u64 << 42; }
                body.extend(flags.to_be_bytes());
                put_i32(&mut body, self.max_health);
                if flags & 16 != 0 { put_i32(&mut body, self.health); }
                put_i32(&mut body, self.sprite);
                if let Some(build) = furniture {
                    build.write(&mut body, name, *north, materials, None, *blocks_placement, *can_pass_through);
                } else {
                    write_materials(&mut body, materials);
                }
                ObjectBody::Custom { class: 18, special: true, header: if furniture.is_some() { 100 } else { 68 }, body }
            }
            Form::Pillar(light) => light.body(self),
            Form::LandTrap(trap) => trap.body(self),
            Form::Grave(half) => half.body(self),
            Form::RainCollector(collector) => collector.body(self),
            Form::Sheet { north, open, closed_sprite } => ObjectBody::Curtain {
                north: *north, open: *open, closed_sprite: *closed_sprite, open_sprite: self.sprite,
            },
            Form::EmptyDispenser => rain_collectors::vessel_body(self, None),
            Form::StashStorage { .. } => {
                // StashSystem assigns the container directly to a non-thumpable
                // IsoThumpable. It does not set the buildable crate flags.
                let ObjectBody::Custom { header, mut body, .. } = ObjectBody::storage(
                    inventory.map_or(&[], std::slice::from_ref), None,
                ) else { unreachable!() };
                body.extend(32_u64.to_be_bytes()); // closed sprite, default health 500
                put_i32(&mut body, self.sprite);
                ObjectBody::Custom { class: 18, special: true, header, body }
            }
            Form::Mannequin(display) => display.body(inventory),
            Form::Furniture { storage: Some((kind, capacity)) } if kind == "shelter"
                && matches!(self.name.strip_suffix(":panel").unwrap_or(&self.name),
                    "LeanTo_Shelter" | "Tarp_Shelter" | "Leather_Shelter") => {
                let mut empty = nec_proto::item::ItemContainerData::new(kind, *capacity);
                empty.explored = true;
                self.prop_body(Some(inventory.unwrap_or(&empty)))
            }
            Form::Furniture { storage: None }
                if matches!(self.name.as_str(), "Log_Stool" | "Other_Log_Stool") => self.prop_body(None),
            Form::Furniture { .. } => inventory.map_or(ObjectBody::Plain, |items| {
                ObjectBody::storage(std::slice::from_ref(items), None)
            }),
            Form::CraftBench {
                north, skin, style, recipe_query, footprint, thumpable, blocks_placement, can_pass_through,
            } => {
                let mut body = vec![8]; // Literal IsoObject name.
                put_utf(&mut body, &self.name);
                put_i16(&mut body, 4096); // GameEntity component block.
                let full_type = format!("Base.{}", self.name);
                if let Some(footprint) = footprint {
                    let id = nec_game::dictionary::SPRITE_CONFIGS.iter()
                        .find_map(|&(name, id, _)| (name == full_type).then_some(id))
                        .expect("installed workstation SpriteConfig");
                    if footprint.moved {
                        return self.moved_bench_body(footprint, id, skin, style, recipe_query, &full_type);
                    }
                    body.push(if footprint.master { 4 } else { 2 });
                    let mut config = vec![1, 1];
                    put_i16(&mut config, id);
                    put_i64(&mut config, -1);
                    config.push(u8::from(footprint.master));
                    put_entity_component(&mut body, 3, &config);
                    if footprint.master {
                        put_craft_bench_components(&mut body, skin, style, recipe_query, &full_type);
                    } else {
                        let mut script = vec![0, 1];
                        put_utf(&mut script, &full_type);
                        put_entity_component(&mut body, 9, &script);
                    }
                } else {
                    body.push(3);
                    put_craft_bench_components(&mut body, skin, style, recipe_query, &full_type);
                }

                let mut flags = 8_u64 | 16 | 32 | 131_072;
                if footprint.as_ref().is_some_and(|tile| !tile.materials.is_empty()) {
                    flags |= 1_u64 << 42;
                }
                if *north {
                    flags |= 4;
                }
                if *thumpable {
                    flags |= 16_777_216;
                }
                if *blocks_placement {
                    flags |= 8_388_608;
                }
                if *can_pass_through {
                    flags |= 65_536;
                }
                body.extend(flags.to_be_bytes());
                put_i32(&mut body, self.max_health);
                put_i32(&mut body, self.health);
                put_i32(&mut body, self.sprite);
                if let Some(tile) = footprint {
                    write_materials(&mut body, &tile.materials);
                }
                ObjectBody::Custom { class: 18, special: true, header: 0x44, body }
            }
            Form::MovedPipedFixture { connected, render_y_offset, .. } => ObjectBody::MovedPipedFixture {
                connected: *connected,
                render_y_offset: *render_y_offset,
            },
            Form::MovedLaundry {
                kind,
                capacity,
                connected,
                ..
            } => kind.body(
                LaundrySave::default(),
                inventory.cloned().unwrap_or_else(|| {
                    nec_proto::item::ItemContainerData::new(kind.container_type(false), *capacity)
                }),
                *connected,
            ),
            Form::DryingRack {
                north,
                master,
                skin,
                style,
                recipe_query,
                thumpable,
                blocks_placement,
                can_pass_through,
                capacity,
                anim,
                overlay: applied,
                ..
            } => {
                let full_type = format!("Base.{}", self.name);
                let registry = |entries: &[(&str, i16, i64)]| {
                    entries
                        .iter()
                        .find_map(|&(name, id, _)| (name == full_type).then_some(id))
                        .expect("installed rack component registry")
                };
                let mut body = vec![8];
                put_utf(&mut body, &self.name);
                // Nested header: GameEntity, plus overlay sprite name + no tint (256|512) which
                // stock reads before loadEntity.
                match overlay_sprite {
                    Some(sprite) => {
                        put_i16(&mut body, 4096 | 256 | 512);
                        put_utf(&mut body, sprite);
                    }
                    None => put_i16(&mut body, 4096),
                }
                body.push(if *master { 8 } else { 2 });
                let mut sprite_config = vec![1, 1];
                put_i16(
                    &mut sprite_config,
                    registry(nec_game::dictionary::SPRITE_CONFIGS),
                );
                put_i64(&mut sprite_config, -1);
                sprite_config.push(u8::from(*master));
                put_entity_component(&mut body, 3, &sprite_config);
                if *master {
                    let mut ui = vec![1];
                    put_utf(&mut ui, skin);
                    ui.push(1);
                    put_utf(&mut ui, style);
                    ui.push(1);
                    put_entity_component(&mut body, 11, &ui);
                    put_entity_component(
                        &mut body,
                        18,
                        &nec_proto::item_resource::empty_drying_resources(*capacity),
                    );
                    put_entity_component(
                        &mut body,
                        22,
                        &nec_proto::item_resource::empty_drying_logic(
                            &recipe_query.to_ascii_lowercase(),
                            anim,
                        ),
                    );
                    let mut overlay = vec![1, 1];
                    put_i16(&mut overlay, registry(nec_game::dictionary::RACK_OVERLAYS));
                    put_i64(&mut overlay, -1);
                    match applied {
                        Some(style) => {
                            overlay.push(1);
                            put_utf(&mut overlay, style);
                        }
                        None => overlay.push(0),
                    }
                    put_entity_component(&mut body, 24, &overlay);
                    put_entity_component(&mut body, 20, &[]);
                    put_entity_component(&mut body, 25, &[]);
                }
                let mut script = vec![0, 1];
                put_utf(&mut script, &full_type);
                put_entity_component(&mut body, 9, &script);
                let flags = 8u64
                    | 32
                    | 131_072
                    | if self.health != self.max_health {
                        16
                    } else {
                        0
                    }
                    | if *north { 4 } else { 0 }
                    | if *thumpable { 16_777_216 } else { 0 }
                    | if *blocks_placement { 8_388_608 } else { 0 }
                    | if *can_pass_through { 65_536 } else { 0 };
                body.extend(flags.to_be_bytes());
                put_i32(&mut body, self.max_health);
                if self.health != self.max_health {
                    put_i32(&mut body, self.health);
                }
                put_i32(&mut body, self.sprite);
                ObjectBody::Custom {
                    class: 18,
                    special: true,
                    header: 0x44,
                    body,
                }
            }
            Form::Thumpable {
                north,
                frame,
                door,
                open,
                open_sprite,
                lock_key,
                lock_code,
                padlocked,
                container,
                materials,
                entity_build,
                finish,
            } => {
                let mut body = vec![8]; // IsoObject name block, literal UTF.
                let leaf = self.name == "LogGateLeaf";
                let name = if leaf { "LogGate" } else { self.name.strip_suffix(":panel").unwrap_or(&self.name) };
                let double = matches!(name, "DoubleDoor" | "DoubleWireGate" | "DoubleFenceGate");
                let paired = double || name == "LogGate";
                let metal_gate = matches!(name, "MetalPoleFenceGate" | "MetalPoleFenceGateSmall"
                    | "MetalWireFenceGate" | "MetalWireFenceGateSmall");
                let gate = paired || name == "WoodFenceGate" || metal_gate;
                put_utf(&mut body, name);
                let mut header = 4;
                let sign = finish.as_ref().and_then(|f| f.sign);
                if let Some((kind, capacity)) = entity_build.as_ref().and_then(|b| b.storage.as_ref()) {
                    header = 100;
                    put_i16(&mut body, 0x1002);
                    body.push(1);
                    let mut empty = nec_proto::item::ItemContainerData::new(kind, *capacity);
                    empty.explored = true;
                    inventory.unwrap_or(&empty).write(&mut body);
                    let style = entity_build.as_ref().and_then(|b| b.entity_style.as_deref());
                    put_build_component_list(&mut body, name, false, style);
                } else if let Some(build) = entity_build {
                    header |= 32 | 64; // Outline on mouseover and secondary header.
                    put_wall_components(&mut body, name, false, build.entity_style.as_deref(), sign);
                } else if let Some(inventory) = inventory {
                    header |= 64;
                    put_i16(&mut body, 2); // Second header, container flag.
                    body.push(1);
                    inventory.write(&mut body);
                }
                let mut flags = 8 | 16 | 32 | 131_072 | 16_777_216;
                let masonry = matches!(name, "BrickWallLvl1" | "BrickWallLvl2" | "BrickFenceLvl2"
                    | "BrickWindowFrameLvl1" | "BrickWindowFrameLvl2" | "BrickDoorFrameLvl1"
                    | "BrickDoorFrameLvl2" | "StoneDoorFrame" | "StoneWindowFrame" | "StoneWall");
                let wood_frame = name.starts_with("WoodDoorFrameLvl");
                let wood_door = name.starts_with("WoodenDoorLvl");
                let metal_door = matches!(name, "MetalDoorLvl1" | "MetalDoorLvl2");
                let welded = metal_door || matches!(name, "MetalWallFrame" | "MetalWallLvl1" | "MetalWallLvl2"
                    | "MetalDoorFrameLvl1" | "MetalDoorFrameLvl2" | "MetalWindowFrameLvl1" | "MetalWindowFrameLvl2");
                if finish.as_ref().is_some_and(|f| f.plastered) {
                    flags |= 524_288; // paintable
                } else if masonry && name.starts_with("Brick") && name != "BrickFenceLvl2" {
                    flags |= 262_144; // canBePlastered
                }
                let log_opening = matches!(name, "LogDoorFrameLvl1" | "LogWindowFrameLvl1");
                let pole = name == "WoodenPole";
                let stairs = matches!(name, "Log_Stairs" | "Wood_Stairs" | "Metal_Stairs");
                if stairs {
                    flags |= 4096 | 65_536; // isStairs and canPassThrough
                    if name != "Metal_Stairs" {
                        flags |= 8_388_608; // blockAllTheSquare on the two timber sets
                    }
                }
                if (masonry || welded || log_opening || wood_frame) && *frame {
                    flags &= !16_777_216; // isThumpable
                }
                if masonry || welded || (log_opening && entity_build.is_none()) || pole || stairs || gate || matches!(name, "MetalBigMetalFence" | "MetalBigWireFence"
                    | "MetalFenceLvl1" | "MetalFenceLvl2"
                    | "MetalSmallPoleFence" | "MetalSmallWireFence" | "LogFence" | "StickFence" | "BarbedWireFence"
                    | "WoodFenceLvl1" | "WoodFenceLvl2" | "WoodFenceLvl3")
                {
                    header |= 64;
                    put_wall_components(&mut body, name, leaf || ((double || stairs) && self.name != name), None, sign);
                    // Closed doors use the tile's edge. The north log leaf
                    // loses that edge when it swings to walls_logs_86.
                    // Tall fence sprites select the wall climb but still set isHoppable.
                    if (!welded || name == "MetalWallFrame") && (!masonry || name == "BrickFenceLvl2")
                        && !log_opening && !pole && !stairs && !double && !(leaf && *north)
                        && (!metal_gate || name.ends_with("Small"))
                    {
                        flags |= 33_554_432; // IsoThumpable.isHoppable
                    }
                }
                if gate || metal_door || wood_door {
                    flags |= 128; // Door thump damage override.
                    flags |= 1_u64 << 38; // Stock overrides ZombieThumbGeneric.
                }
                // Paired panels swing via DoubleDoor tile offsets, not openSprite.
                let open_sprite = open_sprite.filter(|_| !paired);
                if !materials.is_empty() {
                    flags |= 1_u64 << 42;
                }
                if *north {
                    flags |= 4;
                }
                if *open {
                    flags |= 1;
                }
                if pole || wood_frame || ((masonry || welded || log_opening) && (*frame || self.is_built_window_frame())) {
                    // Stock sets canPassThrough on the pole and these openings without isDoorFrame.
                    flags |= 65_536;
                } else if *frame {
                    flags |= 1024 | 65_536;
                }
                if *door {
                    flags |= 512;
                }
                if (*door && !paired) || self.is_built_window_frame() {
                    flags |= 32_768; // canBarricade
                }
                if (*door && !gate && !metal_door && !wood_door) || *container {
                    flags |= 1_u64 << 36; // canBeLockByPadlock
                }
                if entity_build.is_some() {
                    flags |= (1 << 21) | (1_u64 << 38);
                    if entity_build.as_ref().is_some_and(|build| build.moved_condition.is_some()) {
                        flags &= !(131_072 | (1 << 21));
                        flags |= 128 | (1 << 22); // thump damage, modData
                    }
                    if *container { flags |= 8_388_608; }
                    if name == "LogWall" { flags |= 33_554_432; }
                    if self.health == self.max_health { flags &= !16; }
                } else if *container {
                    flags |= 8_192 | 8_388_608;
                }
                if open_sprite.is_some() {
                    flags |= 64;
                }
                if *lock_key != -1 {
                    flags |= 1_u64 << 33;
                }
                if *lock_code != 0 {
                    flags |= 1_u64 << 37;
                }
                if *padlocked {
                    flags |= 1_u64 << 35;
                }
                body.extend_from_slice(&flags.to_be_bytes());
                put_i32(&mut body, self.max_health);
                if flags & 16 != 0 { put_i32(&mut body, self.health); }
                put_i32(&mut body, self.sprite);
                if let Some(sprite) = open_sprite {
                    put_i32(&mut body, sprite);
                }
                if gate || metal_door || wood_door {
                    put_i32(&mut body, 5);
                }
                if let Some(build) = entity_build {
                    let lock = container.then_some((*lock_key, *lock_code));
                    if let Some(condition) = build.moved_condition {
                        put_i32(&mut body, 1);
                        self.storage_mod_data(Some(condition)).write(&mut body);
                        if *lock_key != -1 { put_i32(&mut body, *lock_key); }
                        if *lock_code != 0 { put_i32(&mut body, *lock_code); }
                        put_utf(&mut body, "ZombieThumpGeneric");
                    } else {
                        build.write(&mut body, name, *north, materials, lock, *container, log_opening || wood_frame);
                    }
                } else {
                    if *lock_key != -1 {
                        put_i32(&mut body, *lock_key);
                    }
                    if *lock_code != 0 {
                        put_i32(&mut body, *lock_code);
                    }
                    if gate || metal_door {
                        put_utf(&mut body, "ZombieThumpGeneric");
                    }
                    write_materials(&mut body, materials);
                }
                ObjectBody::Custom {
                    class: 18,
                    special: true,
                    header,
                    body,
                }
            }
            Form::Barricade { direction, planks, metal_health, metal_bar_health } => {
                // Saved directions use clockwise edges. IsoDirections orders them counterclockwise.
                let mut body = vec![direction.wrapping_neg() & 7, 4];
                barricades::write_health(&mut body, planks, *metal_health, *metal_bar_health);
                ObjectBody::Custom {
                    class: 27,
                    special: true,
                    header: 0,
                    body,
                }
            }
            Form::Generator(generator) => generator.body(),
            Form::Charger(charger) => charger.body(),
            Form::Campfire {
                authored,
                fuel,
                lit,
                capacity,
            } => {
                let mut body = vec![8]; // Literal IsoObject name.
                put_utf(&mut body, "Campfire");
                put_i16(&mut body, if *authored { 6 } else { 2 }); // Container, optional base mod data.
                body.push(1);
                let mut container = inventory
                    .cloned()
                    .unwrap_or_else(|| nec_proto::item::ItemContainerData::new("campfire", *capacity));
                container.explored |= self.name != "Trash";
                container.write(&mut body);
                if *authored {
                    nec_proto::table::write_save(&super::fire::campfire_fields(*fuel, *lit), &mut body);
                    return ObjectBody::Custom { class: 0, special: false, header: 0x64, body };
                }
                // Stock campfires built from the construction menu use IsoThumpable.
                // The client looks for its subclass mod data when testing for an open fire.
                let flags: u64 = 8 | 32 | 4_194_304; // Max health, closed sprite, mod data.
                body.extend_from_slice(&flags.to_be_bytes());
                put_i32(&mut body, 0); // Stock decorative thumpable health.
                put_i32(&mut body, self.sprite);
                nec_proto::table::write_save(&super::fire::campfire_fields(*fuel, *lit), &mut body);
                ObjectBody::Custom {
                    class: 18,
                    special: true,
                    header: 4 | 32 | 64, // Name, mouseover outline and secondary header.
                    body,
                }
            }
            Form::Fixture { class: 19, special: false, header: 0, body } => {
                use nec_proto::world_item::{PLACED_TRAP_TAG_HEADER, write_placed_trap_tag};
                let mut tagged = Vec::new();
                write_placed_trap_tag(&mut tagged, self.id);
                tagged.extend(body);
                ObjectBody::Custom {
                    class: 19,
                    special: false,
                    header: PLACED_TRAP_TAG_HEADER,
                    body: tagged,
                }
            }
            Form::Fixture {
                class,
                special,
                header,
                body,
            } => ObjectBody::Custom {
                class: *class,
                special: *special,
                header: *header,
                body: body.clone(),
            },
        }
    }

    pub(super) fn visible_sprite(&self) -> i32 {
        match self.form {
            Form::Sheet { open: false, closed_sprite, .. } => closed_sprite,
            Form::Thumpable {
                open: true,
                open_sprite: Some(sprite),
                ..
            } => sprite,
            _ => self.sprite,
        }
    }
}

impl Object {
    fn prop_body(&self, storage: Option<&nec_proto::item::ItemContainerData>) -> ObjectBody {
        use nec_proto::classes::{LuaTable, LuaValue};
        let mut body = Vec::new();
        if let Some(inventory) = storage {
            put_i16(&mut body, 0x1002); // One container followed by entity components.
            body.push(1);
            inventory.write(&mut body);
        } else {
            put_i16(&mut body, 0x1000);
        }
        let name = self.name.strip_suffix(":panel").unwrap_or(&self.name);
        if name == "Leather_Shelter" {
            // The leather sprite resolves to its moveable item on both halves.
            body.push(1);
            let mut item = vec![1, 1];
            put_utf(&mut item, "Base.HideTent");
            put_entity_component(&mut body, 9, &item);
        } else {
            put_build_component_list(&mut body, name, self.name != name, None);
        }
        // ISMoveableSpriteProps.placeMoveableInternal uses a generic thumpable.
        let mut flags = 8_u64 | 32 | 128 | (1 << 22) | (1 << 23) | (1 << 24) | (1 << 38);
        if self.health != self.max_health { flags |= 16; }
        body.extend(flags.to_be_bytes());
        put_i32(&mut body, self.max_health);
        if self.health != self.max_health { put_i32(&mut body, self.health); }
        put_i32(&mut body, self.sprite);
        put_i32(&mut body, 1);
        let mut condition = LuaTable::default();
        condition.insert_num("value", 10.0);
        condition.insert_num("max", 10.0);
        let mut data = LuaTable::default();
        data.0.push((LuaValue::Str("itemCondition".into()), LuaValue::Table(condition)));
        data.write(&mut body);
        put_utf(&mut body, "ZombieThumpGeneric");
        ObjectBody::Custom { class: 18, special: true, header: 96, body }
    }

    // Stock placeMoveable creates a plain entity for the anchor and a
    // thumpable for its extension. Only the anchor owns the crafting UI.
    fn moved_bench_body(&self, group: &BenchFootprint, id: i16, skin: &str, style: &str,
                        query: &str, full_type: &str) -> ObjectBody {
        use nec_proto::classes::{LuaTable, LuaValue};
        let mut data = LuaTable::default();
        data.insert_str("Flatpack", "true");
        let master = group.master;
        // A rotation uses one temporary item per tile. The new anchor
        // is an IsoObject, so later turns only copy thumpable child data.
        if (master && !group.previous_move) || (!master && group.rotated) {
            self.save_bench_parameters(&mut data);
        }
        let mut condition = LuaTable::default();
        condition.insert_num("value", 10.0);
        condition.insert_num("max", 10.0);
        data.0.push((LuaValue::Str("itemCondition".into()), LuaValue::Table(condition)));
        if !master && group.previous_move {
            // Keep one prior snapshot without growing the save on every turn.
            data.0.push((LuaValue::Str("modData".into()), LuaValue::Table(data.clone())));
        }
        let mut body = Vec::new();
        if master {
            put_i16(&mut body, 0x1004);
            data.write(&mut body);
            put_master_sprite_config(&mut body, id, 5);
            put_bench_ui(&mut body, skin, style, query);
            put_entity_component(&mut body, 20, &[]); // Durability
        } else {
            if group.rotated {
                body.push(8);
                put_utf(&mut body, &self.name);
            }
            put_i16(&mut body, 0x1000);
            body.push(2);
            let mut config = vec![1, 1];
            put_i16(&mut config, id);
            put_i64(&mut config, -1);
            config.push(0);
            put_entity_component(&mut body, 3, &config);
        }
        put_bench_script(&mut body, full_type);
        if !master {
            // Max health, closed sprite, blocking, thump sound and mod data.
            body.extend(0x0040_01c0_00a8_u64.to_be_bytes());
            put_i32(&mut body, self.max_health);
            put_i32(&mut body, self.sprite);
            put_i32(&mut body, 1);
            data.write(&mut body);
            put_utf(&mut body, "ZombieThumpGeneric");
        }
        ObjectBody::Custom {
            class: if master { nec_proto::map_object::CLASS_OBJECT } else { 18 },
            special: true, header: if master { 0x40 } else if group.rotated { 0x64 } else { 0x60 }, body,
        }
    }

    fn save_bench_parameters(&self, data: &mut nec_proto::classes::LuaTable) {
        data.insert_str("name", &self.name);
        data.insert_num("health", self.health.into());
        data.insert_num("maxHealth", self.max_health.into());
        data.insert_str("thumpSound", "ZombieThumpGeneric");
    }
}

fn put_craft_bench_components(
    body: &mut Vec<u8>,
    skin: &str,
    style: &str,
    recipe_query: &str,
    full_type: &str,
) {
    put_bench_ui(body, skin, style, recipe_query);
    put_bench_script(body, full_type);
}

fn put_bench_ui(body: &mut Vec<u8>, skin: &str, style: &str, recipe_query: &str) {
    let mut ui = vec![1];
    put_utf(&mut ui, skin);
    ui.push(1);
    put_utf(&mut ui, style);
    ui.push(1);
    put_entity_component(body, 11, &ui);

    let mut recipes = Vec::new();
    // CraftBenchScript canonically sorts and lowercases each tag group.
    let groups: Vec<_> = recipe_query
        .split('-')
        .map(|group| {
            let mut tags: Vec<_> = group
                .split_terminator(';')
                .map(|tag| tag.trim().to_ascii_lowercase())
                .collect();
            tags.sort_unstable();
            tags.join(";")
        })
        .collect();
    put_utf(&mut recipes, &groups.join("-"));
    put_i32(&mut recipes, 0); // No fluid or energy input channels.
    put_i32(&mut recipes, 0);
    put_entity_component(body, 19, &recipes);
}

fn put_bench_script(body: &mut Vec<u8>, full_type: &str) {

    let mut script = vec![0, 1];
    put_utf(&mut script, full_type);
    put_entity_component(body, 9, &script);
}

fn authored_coffee_machine_body() -> ObjectBody {
    let (full_type, sprite_config_id, _) = nec_game::dictionary::COFFEE_MACHINE_SPRITE;
    let mut body = 0x1080_u16.to_be_bytes().to_vec(); // Render offset and entity.
    body.extend(1.0f32.to_be_bytes());
    put_master_sprite_config(&mut body, sprite_config_id, 4);
    put_craft_bench_components(
        &mut body,
        "default",
        "ES_Coffee_Machine",
        "coffeemachine",
        full_type,
    );
    ObjectBody::Custom {
        class: nec_proto::map_object::CLASS_OBJECT,
        special: false,
        header: 0x40,
        body,
    }
}

fn put_master_sprite_config(body: &mut Vec<u8>, sprite_config_id: i16, component_count: u8) {
    put_sprite_config(body, sprite_config_id, component_count, true);
}

fn put_sprite_config(body: &mut Vec<u8>, sprite_config_id: i16, component_count: u8, master: bool) {
    body.push(component_count);
    let mut sprite_config = vec![1, 1];
    put_i16(&mut sprite_config, sprite_config_id);
    put_i64(&mut sprite_config, -1);
    sprite_config.push(u8::from(master));
    put_entity_component(body, 3, &sprite_config);
}

fn put_entity_component(body: &mut Vec<u8>, id: i16, component: &[u8]) {
    put_i32(body, (2 + component.len()) as i32);
    put_i16(body, id);
    body.extend(component);
}

#[derive(Clone)]
enum SpecialBuild {
    Trap(land_traps::Placement),
    Grave(i32),
    Ramp(editor::Ramp),
}

#[derive(Clone)]
struct BuildJob {
    actor: i16,
    id: u8,
    at: At,
    recipe: String,
    north: bool,
    sprite: i32,
    open_sprite: Option<i32>,
    due: u64,
    material_sources: Vec<ContainerId>,
    entity_recipe: bool,
    special: Option<SpecialBuild>,
}

struct PendingBuild {
    job: BuildJob,
    // Only affects the terminal reply. Never retain a grant across the timer.
    cheat_at_accept: bool,
}

type BuildMaterials = std::collections::BTreeMap<String, u32>;

fn put_wall_components(body: &mut Vec<u8>, name: &str, child: bool, style: Option<&str>, sign: Option<(u8, [f32;3])>) {
    if let Some((id, rgb)) = sign {
        put_i16(body, 0x1700);
        put_utf(body, &format!("constructedobjects_signs_01_{id}"));
        body.extend(rgb.map(|v| (v * 255.0 - 128.0) as i8 as u8));
        body.push(127);
        put_build_component_list(body, name, child, style);
    } else {
        put_styled_components(body, name, child, style);
    }
}

fn put_build_components(body: &mut Vec<u8>, name: &str, child: bool) {
    put_styled_components(body, name, child, None);
}

fn put_styled_components(body: &mut Vec<u8>, name: &str, child: bool, style: Option<&str>) {
    put_i16(body, 4096);
    put_build_component_list(body, name, child, style);
}

fn put_build_component_list(body: &mut Vec<u8>, name: &str, child: bool, style: Option<&str>) {
    let full_type = format!("Base.{name}");
    let id = nec_game::dictionary::SPRITE_CONFIGS.iter()
        .find_map(|&(name, id, _)| (name == full_type).then_some(id))
        .expect("installed construction SpriteConfig");
    if child {
        put_sprite_config(body, id, 2, false);
    } else {
        put_master_sprite_config(body, id, 4);
        let mut ui = vec![1];
        put_utf(&mut ui, "default");
        ui.push(1);
        let style = if let Some(style) = style {
            style.to_owned()
        } else if name == "WoodFenceGate" {
            "ES_Wood_FenceGate".to_owned()
        } else if name == "LogDoorFrameLvl1" {
            "ES_Log_DoorframeLvl1".to_owned()
        } else if name == "LogWindowFrameLvl1" {
            "ES_Log_WindowframeLvl1".to_owned()
        } else if name == "WoodenPole" {
            "ES_Wood_Pole".to_owned()
        } else if name == "MetalWallFrame" {
            "ES_Metal_Wallframe".to_owned()
        } else if matches!(name, "MetalDoorLvl1" | "MetalDoorLvl2") {
            format!("ES_Metal_{}", &name[5..])
        } else if name == "DoubleDoor" {
            "ES_Dumbledoor".to_owned()
        } else {
            format!("ES_{name}")
        };
        put_utf(&mut ui, &style);
        // Log furniture SpriteConfigs opt into UiConfig.uiEnabled.
        ui.push(u8::from(matches!(name, "Log_Stool" | "Other_Log_Stool" | "Log_Table" | "Log_Bench")));
        put_entity_component(body, 11, &ui);
        put_entity_component(body, 20, &[]);
    }
    put_bench_script(body, &full_type);
}

impl FurnitureBuild {
    // Stock saves the builder's Lua table on each thumpable, including the
    // recorded ingredients and the selected face after getFace resolves it.
    fn write(
        &self, body: &mut Vec<u8>, name: &str, north: bool, materials: &BuildMaterials,
        lock: Option<(i32, i32)>, blocks_placement: bool, can_pass_through: bool,
    ) {
        use nec_proto::classes::{LuaTable, LuaValue};
        let rotation = match self.rotation {
            0 if north => 4.0,
            0 => 3.0,
            n => f64::from(n),
        };
        let mut data = LuaTable::default();
        data.insert_num("nSprite", rotation);
        for key in ["isLeftDown", "canBeBuild", "build"] { data.insert_bool(key, false); }
        data.insert_bool("north", north);
        data.insert_bool("south", false);
        data.insert_bool("east", false);
        data.insert_bool("west", !north);
        data.insert_bool("dragNilAfterPlace", true);
        data.insert_bool("isWallLike", false);
        data.insert_bool("isCorner", false);
        data.insert_bool("canBeAlwaysPlaced", true);
        data.insert_bool("isContainer", false);
        data.insert_bool("canPassThrough", can_pass_through);
        let wooden_door = name.starts_with("WoodenDoorLvl");
        data.insert_bool("canBarricade", name == "LogWindowFrameLvl1" || wooden_door);
        data.insert_num("thumpDmg", if wooden_door { 5.0 } else { 8.0 });
        data.insert_bool("isDoor", wooden_door);
        data.insert_bool("isDoorFrame", false);
        data.insert_num("crossSpeed", 1.0);
        data.insert_bool("blockAllTheSquare", blocks_placement);
        data.insert_bool("dismantable", true);
        data.insert_bool("canBePlastered", false);
        data.insert_bool("hoppable", name == "LogWall");
        data.insert_bool("isThumpable", !name.starts_with("WoodDoorFrameLvl"));
        data.insert_bool("isFloor", false);
        let mut needs = LuaTable::default();
        let mut entries = Vec::new();
        for item in &self.material_order {
            if let Some(&count) = materials.get(item) {
                needs.insert_num(&format!("need:{item}"), f64::from(count));
                entries.push((item.as_str(), f64::from(count)));
            }
        }
        data.0.push((LuaValue::Str("modData".into()), LuaValue::Table(needs)));
        data.insert_num("nSpriteCache", rotation);
        data.insert_str("name", name);
        for key in ["dontNeedFrame", "needWindowFrame", "needToBeAgainstWall", "isPole"] {
            data.insert_bool(key, key == "needToBeAgainstWall" && self.against_wall);
        }
        data.insert_num("bonusHealth", 0.0);
        data.insert_bool("buildLow", true);
        data.0.push((LuaValue::Str("spriteCache".into()), LuaValue::Table(LuaTable::default())));
        data.insert_bool("blockAfterPlace", false);
        if let Some(corner) = &self.corner { data.insert_str("corner", corner); }
        data.insert_bool("noNeedHammer", true);
        data.insert_num("maxTime", self.time as f64);
        if self.rotation == 0 {
            data.insert_str("craftingBank", "BuildingGeneric");
            data.insert_str("completionSound", "BuildWoodenStructureLarge");
        } else {
            if let Some(bank) = &self.crafting_bank { data.insert_str("craftingBank", bank); }
            if let Some(sound) = &self.completion_sound { data.insert_str("completionSound", sound); }
        }
        data.insert_bool("canBeLockedByPadlock", lock.is_some());
        data.insert_bool("blockBuild", false);
        data.insert_bool("drawFloorGrid", true);
        data.insert_bool("isStairs", false);
        data.write(body);
        if let Some((key, code)) = lock {
            if key != -1 { put_i32(body, key); }
            if code != 0 { put_i32(body, code); }
        }
        put_utf(body, "ZombieThumpGeneric");
        if !entries.is_empty() { nec_proto::table::write_save_numbers(&entries, body); }
    }
}

fn write_materials(body: &mut Vec<u8>, materials: &BuildMaterials) {
    if !materials.is_empty() {
        let entries = materials.iter().map(|(name, n)| (name.as_str(), f64::from(*n))).collect::<Vec<_>>();
        nec_proto::table::write_save_numbers(&entries, body);
    }
}

struct BuildSelection {
    materials: BuildMaterials,
    edits: Vec<ItemEdit>,
    // Allocate replacement IDs only when completing a validated build.
    depleted: Vec<(usize, String)>,
    replacement: Option<usize>,
    tools: Vec<BuildTool>,
    barricade_material: Option<ItemRecord>,
}

struct BuildTool {
    container: ContainerId,
    item: ItemRecord,
    wear_multiplier: Option<u8>,
    sharpness_check: bool,
}

/// Changes to make visible together once all square and item rows commit.
pub(super) struct StagedTopology {
    squares: Vec<(At, Vec<Object>)>,
    next: i32,
    region_changes: Vec<At>,
    removed_containers: Vec<i32>,
    removed_laundry: Vec<super::laundry::Machine>,
    generator_changes: Vec<(At, bool)>,
    refresh_range: bool,
    trap_changes: Vec<(At, bool)>,
    pump_reserves: Vec<generators::PumpReserve>,
    coverage: Option<nec_game::electricity::Coverage>,
    publish_regions: bool,
}

#[derive(Default)]
pub(super) struct Topology {
    repairs: moveable_repair::Parts,
    editor_tiles: HashMap<At, Vec<String>>,
    fences: nec_game::fences::Definitions,
    mannequins: editor_mannequins::Scripts,
    fence_sources: HashMap<(At, usize), i32>,
    tree_health: HashMap<At, trees::Damage>,
    pub(super) palette: nec_game::painting::Palette,
    floors: HashMap<At, floors::Floor>,
    cleared_vines: BTreeSet<At>,
    pub(in crate::game) recipes: HashMap<String, BuildRecipe>,
    story_burners: HashMap<String, (String, build_content::Bench)>,
    pub(in crate::game) story_loom: Option<build_content::Bench>,
    land_traps: nec_game::land_traps::Definitions,
    land_trap_sites: BTreeSet<At>,
    land_trap_hour: Option<i64>,
    land_trap_sound_tick: Option<i64>,
    squares: BTreeMap<At, Vec<Object>>,
    hanging_sites: BTreeSet<At>,
    pub(super) generator_sites: BTreeSet<At>,
    pub(super) loaded_generator_range: Option<(u8, u8)>,
    pub(super) retry_generator_range: bool,
    pillar_sites: BTreeSet<At>,
    pillar_minute: Option<i32>,
    pub(super) charger_sites: BTreeSet<At>,
    pending: HashMap<(i16, u8), PendingBuild>,
    ramp_editors: HashSet<i16>,
    property_editors: HashSet<i16>,
    zombie_editors: HashSet<i16>,
    next: i32,
    legacy_woodwork: HashMap<String, i32>,
    last_thumps: HashMap<i16, u64>,
    saving_door: Option<SavingDoor>,
    pub(super) region_requests: HashMap<i16, u64>,
    pub(super) sent_regions: HashMap<i16, super::region::SentRegions>,
    collector_sample_minute: Option<i64>,
    collector_tick: i64,
    pending_rain_seconds: f64,
    rain_at_drop: HashMap<(At, i32), f32>,
}

pub(super) fn square_key(at: At) -> Key {
    Key::Meta(format!("{PREFIX}{}:{}:{}", at.0, at.1, at.2))
}

fn decode_key(key: &str) -> Option<At> {
    let mut coord = key.strip_prefix(PREFIX)?.split(':');
    Some((
        coord.next()?.parse().ok()?,
        coord.next()?.parse().ok()?,
        coord.next()?.parse().ok()?,
    ))
}

fn response(id: u8, state: u8, actor: i16, duration: Option<i64>) -> Vec<u8> {
    let mut out = vec![id, state];
    put_i16(&mut out, actor);
    if let Some(duration) = duration {
        out.extend_from_slice(&duration.to_be_bytes());
    }
    out
}

// BuildAction.parse looks up a server-side ISBuildingObject descendant
// and passes the class itself as the first of a signed byte of arguments.
pub(super) fn build_class(data: &Arguments) -> Option<&str> {
    let Argument::Text(kind) = Argument::named(data, "Type")? else { return None };
    let Argument::Table(args) = Argument::named(data, "Arguments")? else { return None };
    let extra_player = kind == "TrapBO" && Argument::named(args, "player").is_none();
    if args.len() + usize::from(extra_player) >= i8::MAX as usize {
        return None;
    }
    super::action_classes::building(kind).then_some(kind)
}

#[cfg(test)]
pub(super) fn legacy_build_table(bytes: &mut Vec<u8>, class: &str) {
    put_i32(bytes, 2);
    bytes.push(1);
    put_utf(bytes, "Type");
    bytes.push(1);
    put_utf(bytes, class);
    bytes.push(1);
    put_utf(bytes, "Arguments");
    bytes.push(4);
    put_i32(bytes, 0);
}

fn build_table_name(arguments: &Arguments) -> Option<&str> {
    for key in ["objectInfo", "Name", "name", "recipe", "Type"] {
        if let Some(Argument::Text(name)) = Argument::named(arguments, key) {
            let bare = name.rsplit('.').next().unwrap_or(name);
            if key != "Type" || !bare.starts_with("IS") {
                return Some(bare);
            }
        }
    }
    None
}

// ParameterMeleeHitSurface.getMaterialFromString treats aliases case-insensitively
// before falling back to the exact Java enum name.
fn door_impact_material(prefix: &str) -> u8 {
    let prefix = [
        ("FarmGate", "MetalDoor"),
        ("MetalPoleGateDouble", "MetalGate"),
        ("MetalPoleGateSmall", "MetalGate"),
        ("WoodGateSmall", "WoodDoor"),
        ("WoodShackDoor", "WoodDoor"),
        ("WoodLogGate", "WoodGate"),
    ].into_iter().find_map(|(alias, material)| {
        prefix.eq_ignore_ascii_case(alias).then_some(material)
    }).unwrap_or(prefix);
    [
        "Default", "Body", "Fabric", "Glass", "Head", "Metal", "Plastic", "Stone",
        "Wood", "GarageDoor", "MetalDoor", "MetalGate", "PrisonMetalDoor",
        "SlidingGlassDoor", "WoodDoor", "WoodGate", "Tree",
    ].iter().position(|&name| name == prefix).unwrap_or(0) as u8
}

impl Game {
    pub(super) fn replace_trap_definitions(&mut self, traps: nec_game::land_traps::Definitions) {
        self.topology.land_traps = traps;
    }

    pub fn load_topology(&mut self, media: Option<&Path>) -> io::Result<()> {
        self.load_editor_tiles()?;
        self.load_editor_fences(media)?;
        self.load_container_labels()?;
        self.load_tree_damage()?;
        for (_, bytes) in self.inventory.store().meta_entries(REMOVED_MAP_OBJECTS)? {
            let (square, authored_index, sprite) = serde_json::from_slice(&bytes)?;
            self.apply_map_object_removal(nec_world::RemovedMapObject {
                square,
                authored_index,
                sprite,
            });
        }
        if let Some(map) = &self.map {
            for (prefix, mark) in [(CLEANED_GRIME, SurfaceMark::Grime), (CLEANED_GRAFFITI, SurfaceMark::Graffiti)] {
                for (_, bytes) in self.inventory.store().meta_entries(prefix)? {
                    map.clean_surface(serde_json::from_slice(&bytes)?, mark);
                }
            }
        }
        self.load_story_dirt()?;
        self.load_built_floors()?;
        self.initialize_animal_fixture_sprites();
        if let Some(media) = media {
            self.topology.palette = nec_game::painting::Palette::load(media)?;
            self.topology.repairs = moveable_repair::Parts::load(media)?;
            self.topology.mannequins = editor_mannequins::Scripts::load(media)?;
            self.topology.recipes = build_content::load(media);
            self.topology.story_burners = build_content::story_burners(media);
            self.topology.story_loom = build_content::story_loom(media);
            self.topology.land_traps = nec_game::land_traps::Definitions::load(media)?;
            self.craft_catalog = nec_game::craft_content::Catalog::load(media);
        }
        let entries = self.inventory.store().meta_entries(PREFIX)?;
        for (key, bytes) in entries {
            let at = decode_key(&key).ok_or_else(|| {
                io::Error::new(io::ErrorKind::InvalidData, "invalid dynamic square key")
            })?;
            let objects: Vec<Object> = serde_json::from_slice(&bytes)?;
            self.topology.next = self
                .topology
                .next
                .max(objects.iter().map(|object| object.id).max().unwrap_or(0));
            self.register_topology(at, objects);
        }
        if let Some(bytes) = self.inventory.store().meta("m8:build:next") {
            let cursor = i32::from_be_bytes(bytes.try_into().map_err(|_| {
                io::Error::new(io::ErrorKind::InvalidData, "invalid object cursor")
            })?);
            self.topology.next = self.topology.next.max(cursor);
        }
        for (key, bytes) in self.inventory.store().meta_entries(LEGACY_WOODWORK)? {
            let Ok(bytes) = bytes.try_into() else {
                continue;
            };
            self.topology.legacy_woodwork.insert(
                key.trim_start_matches(LEGACY_WOODWORK).to_owned(),
                i32::from_be_bytes(bytes),
            );
        }
        self.load_drying_items()?;
        self.load_mains_devices()?;
        Ok(())
    }

    fn apply_map_object_removal(&mut self, removal: nec_world::RemovedMapObject) {
        if removal.authored_index == grass::GROWN_VINE {
            self.topology.cleared_vines.insert(removal.square);
            return;
        }
        let Some(map) = &self.map else { return };
        let (x, y, z) = removal.square;
        let Some(square) = map.square(x, y, z) else { return };
        if removal.authored_index == nec_world::REMOVED_GROWTH {
            map.record_removed_object(removal);
            return;
        }
        // Vine slots are attachments. Removing one never renumbers the wall or its neighbors.
        if square.wall_vine == Some((removal.authored_index, removal.sprite)) {
            map.record_removed_object(removal);
            return;
        }
        let Some(index) = square.live_object_index(removal.authored_index) else { return };
        if square.sprites.get(index) != Some(&removal.sprite) {
            return;
        }
        let Ok(index) = i16::try_from(index) else { return };
        map.record_removed_object(removal);
        self.inventory.map_object_removed(removal.square, index);
        self.fires.map_object_removed(removal.square, index as usize);
        self.plumbing_sources.retain(|fixture, _| {
            (fixture.x, fixture.y, i32::from(fixture.z)) != removal.square || fixture.index < index
        });
        self.clear_changed_craft_bench_claims(removal.square);
        self.invalidate_redistribution_collision(removal.square);
    }

    fn register_topology(&mut self, at: At, mut objects: Vec<Object>) {
        // Earlier saves kept generated camp props as plain litter. Resolve
        // their stock sprite properties on both publication and restoration.
        for row in &mut objects {
            if matches!(row.form, Form::Furniture { storage: None }) {
                self.restore_editor_mannequin(row);
            }
            if row.name == "Trash" && matches!(row.form, Form::Furniture { storage: None } | Form::Campfire { .. }) {
                self.restore_scene_storage(at, row);
            }
        }
        if objects.iter().any(|row| row.is_window_rope() || matches!(row.form, Form::Sheet { .. })
            || row.name == "StairSupport" || self.map.as_ref().is_some_and(|map| map.tiles().is_stair(row.sprite))) {
            self.topology.hanging_sites.insert(at);
        } else {
            self.topology.hanging_sites.remove(&at);
        }
        self.invalidate_redistribution_collision(at);
        if objects.iter().any(|row| matches!(row.form, Form::Pillar(light) if light.active)) {
            self.topology.pillar_sites.insert(at);
        } else {
            self.topology.pillar_sites.remove(&at);
        }
        if objects.iter().any(|row| matches!(row.form, Form::Charger(_))) {
            self.topology.charger_sites.insert(at);
        } else {
            self.topology.charger_sites.remove(&at);
        }
        if objects.iter().any(|row| matches!(row.form, Form::LandTrap(_))) {
            self.topology.land_trap_sites.insert(at);
        } else {
            self.topology.land_trap_sites.remove(&at);
        }
        if objects
            .iter()
            .any(|row| matches!(row.form, Form::Generator(_)))
        {
            self.topology.generator_sites.insert(at);
        } else {
            self.topology.generator_sites.remove(&at);
        }
        // The leading barricades can sit among authored objects. Publish
        // their layout only after the topology transaction succeeds.
        let mut embedded = 0;
        if let Some(map) = &self.map {
            let deck = self.topology.floors.get(&at).is_some_and(floors::Floor::is_deck);
            let sides: Vec<_> = objects.iter().map_while(|row| match row.form {
                Form::Thumpable { .. } if deck && map.tiles().is_stair(row.sprite) => Some(8),
                // A player-hung opposite sheet already follows its panel
                // in the dynamic list. Keep the two together after the map.
                Form::Barricade { direction, .. } if !objects.iter().any(|other| {
                    matches!(other.form, Form::Sheet { .. })
                        && matches!((direction, other.sprite.rem_euclid(4)), (2, 1) | (4, 3))
                }) => Some(direction),
                _ => None,
            }).collect();
            if deck || !sides.is_empty() || matches!(self.object_rows(at).first().map(|r| &r.form), Some(Form::Barricade { .. })) {
                map.set_panel_sides(at, sides);
                embedded = self.site(at).map_or(0, |site| site.panel_slots.len());
            }
        }
        self.inventory.update_built_square(
            at,
            objects
                .iter()
                .skip(embedded)
                .map(|object| BuiltContainer {
                    // Stock rolls the woodstove distribution when a new barrel oven is opened.
                    scene_loot: matches!(object.name.as_str(), "Trash" | "BarrelOven") && object.container().is_some(),
                    durable: object.id,
                    sprite: object.sprite,
                    container: object
                        .container()
                        .or_else(|| self.fixture_container(object.sprite, &object.form)),
                })
                .collect(),
        );
        if objects.is_empty() {
            self.topology.squares.remove(&at);
        } else {
            self.topology.squares.insert(at, objects);
        }
    }

    pub(super) fn site(&self, at: At) -> Option<nec_world::ChunkSquare> {
        let at_chunk = (at.0.div_euclid(8), at.1.div_euclid(8));
        let mut chunk = self.map.as_ref()?.chunk(at_chunk.0, at_chunk.1)?;
        let Some(index) = site_index(&chunk, at) else {
            return self.hanging_site(at);
        };
        Some(self.site_with_burnt_sprites(at, chunk.squares.swap_remove(index)))
    }

    pub(super) fn site_in_chunk(&self, chunk: &nec_world::Chunk, at: At) -> Option<nec_world::ChunkSquare> {
        let Some(index) = site_index(chunk, at) else {
            return self.hanging_site(at);
        };
        Some(self.site_with_burnt_sprites(at, chunk.squares[index].clone()))
    }

    fn hanging_site(&self, at: At) -> Option<nec_world::ChunkSquare> {
        self.topology.hanging_sites.contains(&at).then(|| nec_world::ChunkSquare {
            x: at.0.rem_euclid(8) as u8,
            y: at.1.rem_euclid(8) as u8,
            z: at.2,
            ..Default::default()
        })
    }

    fn site_with_burnt_sprites(&self, at: At, mut square: nec_world::ChunkSquare) -> nec_world::ChunkSquare {
        for (index, sprite) in square.sprites.iter_mut().enumerate() {
            if let Some(burnt) = self.fires.burnt_sprite(at, index) {
                *sprite = burnt;
            }
        }
        square
    }

    pub(super) fn built_roof_above(&self, (x, y, z): At) -> bool {
        let Some(map) = &self.map else { return false };
        if z >= 31 {
            return false;
        }
        self.topology
            .squares
            .range((x, y, z + 1)..=(x, y, 31))
            .any(|(_, rows)| {
                rows.iter()
                    .any(|row| map.tiles().blocks_rain(row.visible_sprite()))
            })
    }

    pub(super) fn m8_recipients(&self, at: At, radius: f32) -> Vec<i16> {
        self.positions
            .iter()
            .filter_map(|(&actor, &(x, y, z))| {
                ((x - (at.0 as f32 + 0.5)).hypot(y - (at.1 as f32 + 0.5)) <= radius
                    && (z - at.2 as f32).abs() <= 2.0)
                    .then_some(actor)
            })
            .collect()
    }

    pub(super) fn near_site(&self, actor: i16, at: At, radius: f32) -> bool {
        self.positions.get(&actor).is_some_and(|&(x, y, z)| {
            (x - (at.0 as f32 + 0.5)).hypot(y - (at.1 as f32 + 0.5)) <= radius
                && (z - at.2 as f32).abs() < 0.75
        })
    }

    pub(super) fn world_editor_connected(&self, player: i16) -> bool {
        self.topology.property_editors.contains(&player)
    }

    // Stock references world inventory objects by their position among
    // authored sprites, construction, loose items and inserted gate panels.
    pub(super) fn floor_object_at(&self, object: nec_proto::timed_action::ObjectRef) -> Option<nec_game::inventory::FloorItem> {
        let at = (object.x, object.y, i32::from(object.z));
        let base = self.inventory.ground_objects(at.0, at.1, at.2)?;
        let index = usize::try_from(i8::try_from(object.index).ok()?).ok()?;
        let gates = self.inventory.gate_layout(at);
        self.inventory.floor_items_at(at).into_iter().enumerate().find_map(|(pos, item)| {
            let panels = gates.iter().filter(|(_, _, _, before)| !before.contains(&item.record.id())).count();
            (base + pos + panels == index).then_some(item)
        })
    }

    pub(super) fn announce_m8_square(&mut self, at: At, kind: PacketType, payload: Vec<u8>) {
        for actor in self.m8_recipients(at, 88.0) {
            self.push(Target::Player(actor), kind, payload.clone());
        }
    }

    pub fn dynamic_chunk_objects(
        &mut self,
        wx: i32,
        wy: i32,
        terrain: &nec_world::Chunk,
    ) -> Vec<DynamicChunkObject> {
        let progress = self.plant_progress();
        let tick = self.erosion_time()[2];
        let grass_base = self.map.as_ref().and_then(|world| world.tiles().sprite_id("e_newgrass_1_0"));
        let soil = nec_game::erosion::soil(wx, wy).2;
        // Upper walls can extend an erosion overlay across two levels.
        let mut upper = [[false; 8]; 8];
        for sq in terrain.squares.iter().filter(|sq| sq.z == 1) {
            upper[sq.y as usize][sq.x as usize] = true;
        }
        let coffee_sprites = [
            "appliances_cooking_01_56",
            "appliances_cooking_01_57",
            "appliances_cooking_01_58",
            "appliances_cooking_01_59",
        ]
        .map(|name| {
            let tags = self.craft_catalog.benches.get(name)?;
            if !tags.iter().any(|tag| tag.eq_ignore_ascii_case("CoffeeMachine")) {
                return None;
            }
            self.map.as_ref()?.tiles().sprite_id(name)
        });
        let mut objects = Vec::new();
        for square in &terrain.squares {
            let at = (
                wx * 8 + i32::from(square.x),
                wy * 8 + i32::from(square.y),
                square.z,
            );
            let season = nec_game::erosion::grass_season(at.0, at.1, progress);
            let above = upper[square.y as usize][square.x as usize];
            let tall = if at.2 == 0 && above {
                self.tall_vine_overlay(at, square, terrain, soil)
            } else {
                None
            };
            let on_nature = tall.is_some() && self.map.as_ref()
                .and_then(|map| map.tiles().sheet_of(*square.sprites.first()?))
                .is_some_and(|(floor, _)| floor.starts_with("blends_natural_01"))
                && (square.sprites.len() != 2
                    || !nec_game::town_plants::TownPlants::wall_without_growth(at.0, at.1));
            for (index, sprite) in square.sprites.iter().copied().enumerate() {
                if let Some(burnt) = self.fires.burnt_sprite(at, index) {
                    objects.push((
                        ObjectPos {
                            x: square.x,
                            y: square.y,
                            z: square.z,
                            index,
                        },
                        burnt,
                        ObjectBody::Plain,
                    ));
                } else if let Some(floor) = self.topology.floors.get(&at).filter(|f| f.sprite == sprite) {
                    let pos = ObjectPos { x: square.x, y: square.y, z: square.z, index };
                    objects.push((pos, sprite, floor.body()));
                } else if let Some((sprite, body)) = tall.as_ref()
                    .filter(|_| index == 0 && !on_nature)
                    .cloned()
                    .map(|body| (sprite, body))
                    .or_else(|| self.map.as_ref()
                        .and_then(|map| self.town_plants.pre_blend_grass(map, square, at, sprite, season))
                        .map(|sprite| (sprite, ObjectBody::ResolvedGrass)))
                    .or_else(|| {
                        if square.stock_nature && at.2 == 0 && self.sandbox.erosion_days >= 0
                            && index == square.stock_plant.as_ref().map_or(1, |plant| plant.slot)
                        {
                            if let Some(body) = self.town_plants.imported_category(
                                square, (at.0, at.1), soil, tick,
                            ) {
                                return Some((sprite, body));
                            }
                        }
                        if let Some(name) = self.town_plants.imported_name(square, index) {
                            return Some((sprite, ObjectBody::ImportedPlant(name)));
                        }
                        let replacement = self.town_plants.replacement(square, at, sprite, season);
                        let id = replacement.unwrap_or(sprite);
                        if index == 1 && at.2 == 0 && (at.0.rem_euclid(64) == 0 || at.1.rem_euclid(64) == 0) {
                            if let Some(map) = self.map.as_ref() {
                                let edges = self.erosion_cells.edges(at.0, at.1);
                                if let Some(wall) = self.town_plants.boundary_wall(
                                    map.tiles(), square, (at.0, at.1), soil, edges,
                                    upper[square.y as usize][square.x as usize],
                                ) {
                                    return Some((sprite, wall));
                                }
                            }
                        }
                        if self.sandbox.erosion_days >= 0 && at.2 == 0 && index + 1 == square.sprites.len() {
                            let above = upper[square.y as usize][square.x as usize];
                            if let Some(map) = self.map.as_ref() {
                                if index == 1 && !square.stock_nature && square.room.is_none()
                                    && map.tiles().natural_floor_sand(&square.sprites).is_some()
                                {
                                    if let Some(tree) = self.town_plants.grown_tree_body(
                                        map.tiles(), square, (at.0, at.1), soil, season, tick,
                                    ) {
                                        return Some(tree);
                                    }
                                    if let Some(tree) = nec_game::map_objects::placed_tree(
                                        map.tiles(), id, (at.0, at.1), soil, season, tick,
                                    ) {
                                        return Some(tree);
                                    }
                                }
                                if let Some(mut plant) = self.town_plants.placed_flower(
                                    map.tiles(), square, id, (at.0, at.1), soil, progress, tick,
                                    above && !on_nature && !self.topology.cleared_vines.contains(&at),
                                ) {
                                    if let (Some(ObjectBody::ErosionWall { overlay, .. }), ObjectBody::Seasonal(category))
                                        = (&tall, &mut plant.1)
                                    {
                                        category.wall = *overlay;
                                    }
                                    return Some(plant);
                                }
                            }
                            if let Some(base) = grass_base {
                                if let Some((tile, fence)) = self.town_plants.grass_record(square, id, base, season, tick) {
                                    let (noise, magic, value) = nec_game::erosion::grass_fields(at.0, at.1);
                                    let vine = fence.filter(|_| value >= 50).map(|axis| {
                                        let variant = axis + nec_game::erosion::square_roll(at.0, at.1, 2) as u8;
                                        let stage = u8::from(value > 55) + u8::from(value > 60);
                                        [variant, stage, 100 - value]
                                    });
                                    // A connected upper wall may need a second overlay record.
                                    if fence.is_some() && value > 65 && above {
                                        return replacement.map(|id| (id, ObjectBody::Plain));
                                    }
                                    return Some((base + i32::from(tile), ObjectBody::GrowingGrass {
                                        noise, soil, magic, tile, vine,
                                    }));
                                }
                            }
                        }
                        replacement.map(|id| (id, ObjectBody::Plain))
                    })
                    .or_else(|| self.compost_chunk(at, index as i16, sprite))
                    .or_else(|| self.authored_fire_chunk(at, square.legacy_object_index(index), sprite))
                    .or_else(|| {
                        self.laundry_chunk_body(at, index, sprite)
                        .or_else(|| self.plumbed_fixture_body(at, index, sprite))
                        .or_else(|| self.animal_terrain_body(at, index, sprite))
                        .or_else(|| self.pump_body(at, index, sprite))
                        .or_else(|| self.authored_dispenser_body(at, square.legacy_object_index(index), sprite))
                        .or_else(|| self.stove_chunk_body((at.0, at.1, at.2, index as i16), sprite))
                        .or_else(|| self.room_light_chunk_body(at, sprite))
                        .or_else(|| self.television_chunk_body(at, index, sprite))
                        .or_else(|| {
                            coffee_sprites.contains(&Some(sprite)).then(authored_coffee_machine_body)
                        })
                        .map(|body| (sprite, body))
                    })
                    .or_else(|| self.damaged_tree_body(at, square, index, sprite))
                {
                    let mut body = body;
                    self.apply_tree_damage(at, square, index, &mut body);
                    objects.push((
                        ObjectPos {
                            x: square.x,
                            y: square.y,
                            z: square.z,
                            index,
                        },
                        sprite,
                        body,
                    ));
                }
            }
            if at.2 == 0 && self.topology.cleared_vines.contains(&at) {
                // Remove the WallVines category without freezing the plant
                // sharing its square. A plain wall also needs initialized
                // erosion or the client would reselect the vine on load.
                let mut resolved = false;
                for (_, _, body) in objects.iter_mut().rev().take_while(|(pos, _, _)| {
                    (pos.x, pos.y, pos.z) == (square.x, square.y, square.z)
                }) {
                    match body {
                        ObjectBody::GrowingGrass { vine, .. } => *vine = None,
                        ObjectBody::Seasonal(plant) => plant.wall = None,
                        ObjectBody::ErosionWall { overlay, .. } => *overlay = None,
                        ObjectBody::SeasonalTree(_) => (),
                        _ => continue,
                    }
                    resolved = true;
                }
                if !resolved && !square.sprites.is_empty() {
                    let (noise, magic, value) = nec_game::erosion::grass_fields(at.0, at.1);
                    objects.push((
                        ObjectPos { x: square.x, y: square.y, z: square.z, index: 0 },
                        square.sprites[0],
                        ObjectBody::ErosionWall {
                            fields: [noise, soil, magic],
                            overlay: None,
                            street: self.street_cracks(at, square, value),
                        },
                    ));
                }
            }
        }
        // An empty pump can add a sign on an earlier square. Resolve all
        // authored fixtures before taking the snapshot of placed objects.
        for square in &terrain.squares {
            let at = (wx * 8 + i32::from(square.x), wy * 8 + i32::from(square.y), square.z);
            for (local, row) in self.objects_on_site(at).iter().enumerate() {
                let snapshot = self.chunk_brush_fire(at, row);
                let row = snapshot.as_ref().unwrap_or(row);
                let inventory = row
                    .container()
                    .and_then(|_| self.inventory.built_contents(row.id));
                if row.is_composter() {
                    let index = square.dynamic_index(local);
                    if let Some((sprite, body)) = inventory.and_then(|items| {
                        self.built_compost_baseline(at, index as i16, row.sprite, items)
                    }) {
                        objects.push((ObjectPos { x: square.x, y: square.y, z: square.z, index }, sprite, body));
                    }
                    continue;
                }
                objects.push((
                    ObjectPos {
                        x: square.x,
                        y: square.y,
                        z: square.z,
                        index: square.dynamic_index(local),
                    },
                    row.visible_sprite(),
                    self.moved_laundry_body(at, row, inventory.as_ref())
                        .or_else(|| self.scene_device_body(at, square.dynamic_index(local), row, inventory.as_ref()))
                        .or_else(|| self.animal_dynamic_body(at, square.dynamic_index(local), row))
                        .unwrap_or_else(|| {
                            row.body_with_overlay(
                                inventory.as_ref(),
                                self.rack_tile_overlay(at, row).as_deref(),
                            )
                        }),
                ));
            }
        }
        // Ropes, opposite-side curtains and elevated stair flights can occupy air omitted from the map.
        for &at in self.topology.hanging_sites.range((wx * 8, wy * 8, i32::MIN)..((wx + 1) * 8, i32::MIN, i32::MIN)) {
            if at.1.div_euclid(8) != wy || site_index(terrain, at).is_some() {
                continue;
            }
            for (index, row) in self.object_rows(at).iter().enumerate() {
                let pos = ObjectPos {
                    x: at.0.rem_euclid(8) as u8,
                    y: at.1.rem_euclid(8) as u8,
                    z: at.2,
                    index,
                };
                objects.push((pos, row.visible_sprite(), row.body(None)));
            }
        }
        objects
    }

    pub(super) fn objects_on_site(&self, at: At) -> Vec<Object> {
        self.object_rows(at).to_vec()
    }

    pub(super) fn object_rows(&self, at: At) -> &[Object] {
        self.topology.squares.get(&at).map_or(&[], Vec::as_slice)
    }

    pub(super) fn next_object_id(&self) -> Option<i32> {
        self.topology.next.checked_add(1)
    }

    pub(super) fn commit_topology(
        &mut self,
        at: At,
        rows: Vec<Object>,
        edits: &[ItemEdit],
        extra: Vec<StoreWrite>,
    ) -> Result<(), &'static str> {
        self.commit_topologies(vec![(at, rows)], edits, extra)
    }

    pub(super) fn commit_topologies(
        &mut self,
        squares: Vec<(At, Vec<Object>)>,
        edits: &[ItemEdit],
        extra: Vec<StoreWrite>,
    ) -> Result<(), &'static str> {
        self.commit_topology_edits(squares, edits, extra, None)
    }

    pub(super) fn commit_burn_topology(
        &mut self,
        squares: Vec<(At, Vec<Object>)>,
        destroyed: &HashSet<i32>,
        extra: Vec<StoreWrite>,
    ) -> Result<(), &'static str> {
        self.commit_topology_edits(squares, &[], extra, Some(destroyed))
    }

    pub(super) fn commit_cooking_topology(
        &mut self,
        squares: Vec<(At, Vec<Object>)>,
        pass: ApplianceFoodPass,
        extra: Vec<StoreWrite>,
    ) -> Result<ApplianceFoodUpdates, Reject> {
        self.commit_topology_records(
            squares, &[], extra, None,
            |inventory, writes, coverage| {
                if coverage.is_some() {
                    return Err(Reject::Storage("cooking fire changed generator coverage".into()));
                }
                inventory.commit_appliance_food(pass, writes)
            },
        )
        .map_err(|error| Reject::Storage(error.into()))
    }

    pub(super) fn commit_topology_edits(
        &mut self,
        squares: Vec<(At, Vec<Object>)>,
        edits: &[ItemEdit],
        extra: Vec<StoreWrite>,
        fire_losses: Option<&HashSet<i32>>,
    ) -> Result<(), &'static str> {
        self.commit_topology_records(
            squares, edits, extra, fire_losses,
            |inventory, writes, coverage| {
                if let Some(coverage) = coverage {
                    inventory.commit_item_edits_with_generator_power(edits, writes, coverage)
                } else {
                    inventory.apply_item_edits(edits, writes)
                }
            },
        )
    }

    pub(super) fn commit_cache_topology<T>(
        &mut self,
        squares: Vec<(At, Vec<Object>)>,
        extra: Vec<StoreWrite>,
        commit: impl FnOnce(
            &mut Inventory,
            Vec<StoreWrite>,
            &mut nec_game::inventory::CarPicker<'_>,
        ) -> Result<T, Reject>,
    ) -> Result<T, &'static str> {
        let (records, staged) = self.stage_topology_records(squares, &[], extra, None)?;
        let result = self.commit_cache_with_cars(records, commit)
            .map_err(|_| "cache square/item commit failed")?;
        self.publish_topology(staged);
        Ok(result)
    }

    pub(super) fn commit_topology_records<T>(
        &mut self,
        squares: Vec<(At, Vec<Object>)>,
        edits: &[ItemEdit],
        extra: Vec<StoreWrite>,
        fire_losses: Option<&HashSet<i32>>,
        commit: impl FnOnce(
            &mut Inventory,
            Vec<StoreWrite>,
            Option<&nec_game::electricity::Coverage>,
        ) -> Result<T, Reject>,
    ) -> Result<T, &'static str> {
        let (records, staged) = self.stage_topology_records(squares, edits, extra, fire_losses)?;
        let result = commit(&mut self.inventory, records, staged.coverage.as_ref())
            .map_err(|_| "square/item commit failed")?;
        self.publish_topology(staged);
        Ok(result)
    }

    pub(super) fn begin_plot_refresh(
        &mut self,
        squares: Vec<(At, Vec<Object>)>,
        extra: Vec<StoreWrite>,
    ) -> Result<Option<(nec_persist::CommitResult, StagedTopology)>, &'static str> {
        let (records, staged) = self.stage_topology_records(squares, &[], extra, None)?;
        if let Some(coverage) = &staged.coverage {
            self.inventory.commit_item_edits_with_generator_power(&[], records, coverage)
                .map_err(|_| "plot power commit failed")?;
        } else {
            if let Some(result) = self.inventory.queue_record_refresh(records.clone())
                .map_err(|_| "plot queue failed")?
            {
                return Ok(Some((result, staged)));
            }
            self.inventory.apply_item_edits(&[], records).map_err(|_| "plot commit failed")?;
        }
        self.publish_topology(staged);
        Ok(None)
    }

    fn stage_topology_records(
        &mut self,
        squares: Vec<(At, Vec<Object>)>,
        edits: &[ItemEdit],
        mut extra: Vec<StoreWrite>,
        fire_losses: Option<&HashSet<i32>>,
    ) -> Result<(Vec<StoreWrite>, StagedTopology), &'static str> {
        let mut next = self.topology.next;
        let mut region_changes = Vec::new();
        let mut removed_containers = Vec::new();
        let mut removed_laundry = Vec::new();
        let mut generator_changes = Vec::new();
        let mut refresh_range = false;
        let mut trap_changes = Vec::new();
        for (at, rows) in &squares {
            if rows.len() > MAX_DYNAMIC_OBJECTS {
                return Err("square is full");
            }
            let old = self.objects_on_site(*at);
            let has_trap = |objects: &[Object]| objects.iter().any(|row| matches!(row.form, Form::LandTrap(_)));
            let trap_placed = has_trap(rows);
            if trap_placed != has_trap(&old) {
                trap_changes.push((*at, trap_placed));
            }
            if self.topology.loaded_generator_range.is_some() {
                refresh_range |= rows.iter().any(|row| matches!(row.form, Form::Generator(_))
                    && !old.iter().any(|prev| prev.id == row.id && matches!(prev.form, Form::Generator(_))));
            }
            let active = generators::has_active_generator(rows);
            if active != generators::has_active_generator(&old) {
                generator_changes.push((*at, active));
            }
            if self.region_dynamic_flags(&old) != self.region_dynamic_flags(rows) {
                region_changes.push(*at);
            }
            next = next.max(rows.iter().map(|object| object.id).max().unwrap_or(0));
            for row in &old {
                if matches!(row.form, Form::Fixture { class: 38, .. })
                    && !rows.iter().any(|now| {
                        now.id == row.id && matches!(now.form, Form::Fixture { class: 38, .. })
                    })
                    && self.hutch_holds_eggs(*at, row.id)
                    && !(fire_losses.is_some() && self.hutch_eggs(*at).iter().flatten().all(|egg| {
                        edits.iter().any(|edit| {
                            matches!(edit.container, ContainerId::Floor { x, y, z, .. } if (x, y, i32::from(z)) == *at)
                                && edit.insert.as_ref() == Some(egg)
                        })
                    }))
                {
                    return Err("empty the hutch nests first");
                }
                if row.container().is_some()
                    && !rows
                        .iter()
                        .any(|now| now.id == row.id && now.container().is_some())
                {
                    if !fire_losses.is_some_and(|losses| losses.contains(&row.id)) {
                        let contents = self
                            .inventory
                            .built_contents(row.id)
                            .ok_or("cannot read built container")?;
                        if contents.items.iter().any(|item| !edits.iter().any(|edit|
                            matches!(edit.container, ContainerId::Floor { x, y, z, .. } if (x, y, i32::from(z)) == *at)
                                && edit.insert.as_ref() == Some(item))) {
                            return Err("empty the container first");
                        }
                    }
                    removed_containers.push(row.id);
                    if row.is_composter() {
                        Self::clear_composter(*at, &mut extra);
                    }
                    if let Some(machine) = self.moved_laundry_state_key(*at, row) {
                        extra.push(super::laundry::state_write(machine, Default::default()));
                        removed_laundry.push(machine);
                    }
                    extra.push(StoreWrite::delete(Key::Meta(format!(
                        "m8:built-container:{}",
                        row.id
                    ))));
                }
            }
            extra.push(if rows.is_empty() {
                StoreWrite::delete(square_key(*at))
            } else {
                StoreWrite::put(
                    square_key(*at),
                    serde_json::to_vec(rows).map_err(|_| "invalid square record")?,
                )
            });
        }
        if next != self.topology.next {
            extra.push(StoreWrite::put(
                Key::Meta("m8:build:next".to_owned()),
                next.to_be_bytes().to_vec(),
            ));
        }
        let mut pump_reserves = Vec::new();
        let coverage = if generator_changes.is_empty() && !refresh_range {
            None
        } else {
            let mut active = self.active_generator_sites();
            for &(at, live) in &generator_changes {
                if live {
                    active.insert(at);
                } else {
                    active.remove(&at);
                }
            }
            let rules = if refresh_range { self.sandbox.generator } else { self.generator_rules() };
            generators::ensure_clock_write(self, &mut extra);
            pump_reserves = if refresh_range {
                self.stage_new_generator_pumps(active.iter().copied(), rules, &mut extra)
            } else {
                self.stage_new_generator_pumps(
                    generator_changes.iter().filter_map(|&(at, live)| live.then_some(at)),
                    rules, &mut extra,
                )
            };
            let coverage = generators::generator_coverage(rules, active);
            Some(coverage)
        };
        Ok((extra, StagedTopology {
            squares, next, region_changes, removed_containers, removed_laundry,
            generator_changes, refresh_range, trap_changes, pump_reserves, coverage,
            publish_regions: fire_losses.is_none(),
        }))
    }

    pub(super) fn publish_topology(&mut self, staged: StagedTopology) {
        let StagedTopology {
            squares, next, region_changes, removed_containers, removed_laundry,
            generator_changes, refresh_range, trap_changes, pump_reserves, coverage, publish_regions,
        } = staged;
        self.topology.next = next;
        for (at, rows) in squares {
            self.register_topology(at, rows);
            self.clear_changed_craft_bench_claims(at);
        }
        if refresh_range {
            self.publish_generator_range();
        }
        for (at, active) in generator_changes {
            self.update_generator_exhaust(at, active);
        }
        if coverage.is_some() {
            self.check_mains_devices();
        }
        for (at, placed) in trap_changes {
            self.announce_land_trap_presence(at, placed);
        }
        for durable in removed_containers {
            self.inventory.forget_built_contents(durable);
        }
        for machine in removed_laundry {
            self.set_laundry_state(machine, Default::default());
        }
        for reserve in pump_reserves {
            self.publish_new_pump(reserve);
        }
        if publish_regions {
            self.publish_region_changes(&region_changes);
        }
    }

    pub(super) fn scene_device_body(
        &mut self, at: At, index: usize, row: &Object, inventory: Option<&nec_proto::item::ItemContainerData>,
    ) -> Option<ObjectBody> {
        if row.name == "Wooden_Windows" {
            let class = self.map.as_ref()?.tiles().class_of(row.sprite)?;
            let ObjectBody::Window(mut body) = nec_game::map_objects::object_body(Some(class)) else { return None };
            let state = self.built_glass_state(row.id);
            body.open = state.open;
            body.destroyed = state.destroyed;
            body.glass_removed = state.glass_removed;
            body.health = state.health;
            body.locked = state.locked;
            body.perma_locked = state.perma_locked;
            return Some(ObjectBody::Window(body));
        }
        if row.name != "Trash" && !row.is_built_fireplace() {
            return None;
        }
        let device = self.scene_fire_body(at, row.id, row.sprite, inventory)
            .or_else(|| self.television_chunk_body(at, index, row.sprite))?;
        let ObjectBody::Custom { class: nec_proto::map_object::CLASS_BARBECUE, body: fire, .. } = &device else {
            return Some(device);
        };
        let (sprite, _) = self.map.as_ref()?.tiles().name_of(row.sprite)?;
        let Some((name, bench)) = self.topology.story_burners.get(&sprite) else {
            return Some(device);
        };
        // RandomizedWorldBase.addCharcoalBurner attaches a master entity to
        // a special IsoBarbecue. Its fire state follows the IsoObject data.
        let id = nec_game::dictionary::SPRITE_CONFIGS.iter()
            .find_map(|&(key, id, _)| (key == name).then_some(id))?;
        let mut body = 4096_i16.to_be_bytes().to_vec();
        put_master_sprite_config(&mut body, id, 4);
        put_craft_bench_components(&mut body, &bench.skin, &bench.style, &bench.recipe_query, name);
        body.extend_from_slice(fire);
        Some(ObjectBody::Custom {
            class: nec_proto::map_object::CLASS_BARBECUE,
            special: true,
            header: 0x40,
            body,
        })
    }

    pub(super) fn tell_topology_added(&mut self, at: At, index: usize, row: &Object) {
        if row.is_composter() {
            self.send_built_composter(at, index, row.sprite);
            return;
        }
        let inventory = row
            .container()
            .and_then(|_| self.inventory.built_contents(row.id));
        let body = self
            .moved_laundry_body(at, row, inventory.as_ref())
            .or_else(|| self.scene_device_body(at, index, row, inventory.as_ref()))
            .or_else(|| self.animal_dynamic_body(at, index, row))
            .unwrap_or_else(|| {
                row.body_with_overlay(inventory.as_ref(), self.rack_tile_overlay(at, row).as_deref())
            });
        let body = body.to_remote(row.visible_sprite(), at, index as i32);
        if matches!(row.form, Form::Generator(_)) {
            self.announce_generator_square(at, PacketType::AddItemToMap, body);
        } else {
            self.announce_m8_square(at, PacketType::AddItemToMap, body);
        }
    }

    pub(super) fn tell_topology_removed(&mut self, at: At, index: usize) {
        self.announce_m8_square(
            at,
            PacketType::RemoveItemFromSquare,
            nec_proto::inventory::encode_remove_item_from_square(
                at.0,
                at.1,
                at.2 as i8,
                index as i16,
            ),
        );
    }

    pub(super) fn has_build_action(&self, actor: i16) -> bool {
        self.topology.pending.keys().any(|&(player, _)| player == actor)
            || self.placing_campfire(actor)
    }

    pub fn on_build_action(&mut self, actor: i16, bytes: &[u8]) {
        if self.on_campfire_build(actor, bytes) {
            return;
        }
        let mut r = Reader::new(bytes);
        let (Ok(id), Ok(state), Ok(slot)) = (r.u8(), r.u8(), r.i16()) else {
            return;
        };
        if self.slots.get(&actor).copied() != Some(slot) || self.dead.contains(&actor) {
            return;
        }
        if state == 0 && r.finish().is_ok() {
            self.topology.pending.remove(&(actor, id));
            return;
        }
        if state != 1 {
            return;
        }
        let job = self.build_request(actor, id, &mut r);
        let prepared = job.filter(|job| {
            if let Some(SpecialBuild::Ramp(ramp)) = &job.special {
                self.ramp_allowed(job, ramp)
            } else if let Some(SpecialBuild::Grave(tool)) = job.special {
                self.check_grave_site(job, tool).is_ok()
            } else if let Some(SpecialBuild::Trap(placement)) = &job.special {
                self.check_land_trap_placement(job, placement).is_ok()
            } else {
                // Stock checks the metalworking recipe at consumption, after the timer.
                matches!(self.check_build(job), Ok(_) | Err(METAL_SKILL_TOO_LOW))
            }
        });
        if let Some(mut job) = prepared {
            // BuildAction.start sets its clock after validation. The reply
            // advertises the full duration, even on a cold map lookup.
            let duration = if matches!(job.special, Some(SpecialBuild::Grave(_))) {
                self.build_duration_units(actor, 150)
            } else {
                self.build_duration_ms(actor)
            };
            job.due = self.build_deadline(duration);
            let cheat_at_accept = job.entity_recipe && self.player_build_cheat(actor);
            self.topology.pending.insert((actor, id), PendingBuild { job, cheat_at_accept });
            self.push(
                Target::Player(actor),
                PacketType::BuildAction,
                response(id, 2, actor, Some(duration)),
            );
        } else {
            self.push(
                Target::Player(actor),
                PacketType::BuildAction,
                response(id, 0, actor, None),
            );
        }
    }

    fn build_request(&mut self, actor: i16, id: u8, r: &mut Reader<'_>) -> Option<BuildJob> {
        let raw = [r.f32().ok()?, r.f32().ok()?, r.f32().ok()?];
        if raw
            .iter()
            .any(|coord| !coord.is_finite() || coord.fract() != 0.0 || coord.abs() > 100_000.0)
            || !(-32.0..32.0).contains(&raw[2])
        {
            return None;
        }
        let at = (raw[0] as i32, raw[1] as i32, raw[2] as i32);
        let legacy_north = r.bool().ok()?;
        let legacy_sprite = r.utf().ok()?;
        let arguments = timed_action::arguments(r.rest()).ok()?;
        let kind = build_class(&arguments)?;
        if kind == "ISBuildRampCursor" {
            return self.ramp_request(actor, id, at, &arguments);
        }
        if kind == "ISEmptyGraves" {
            return self.grave_build_request(actor, id, at, legacy_north, &legacy_sprite, &arguments);
        }
        if kind == "TrapBO" {
            return self.land_trap_build_request(actor, id, at, legacy_north, &legacy_sprite, &arguments);
        }
        if kind == "campingCampfire" { return None; }
        let hint = build_table_name(&arguments);
        let modern = (kind == "ISBuildIsoEntity").then_some(&arguments);
        let (recipe, north, name) = if let Some(modern) = modern {
            let Argument::Table(args) = Argument::named(modern, "Arguments")? else {
                return None;
            };
            let Argument::Text(entity) = Argument::named(args, "objectInfo")? else {
                return None;
            };
            let recipe = self
                .topology
                .recipes
                .get(entity.strip_prefix("Base.").unwrap_or(entity))?;
            if hint != Some(recipe.name.as_str()) {
                return None;
            }
            let rotation = Argument::named(args, "nSprite")?.number()?;
            if !matches!(rotation, 1.0 | 2.0 | 3.0 | 4.0) {
                return None;
            }
            let (north, name) = recipe.sprite_for_rotation(rotation as u8)?;
            if !legacy_sprite.is_empty() && legacy_sprite != name {
                return None;
            }
            (recipe, north, name)
        } else if let Some(recipe) = hint.and_then(|hint| self.topology.recipes.get(hint)) {
            if !recipe.face_matches(legacy_north, &legacy_sprite) {
                return None;
            }
            (recipe, legacy_north, legacy_sprite.as_str())
        } else {
            let mut recipes = self
                .topology
                .recipes
                .values()
                .filter(|recipe| recipe.face_matches(legacy_north, &legacy_sprite));
            let first = recipes.next()?;
            if recipes.next().is_some() {
                return None;
            }
            (first, legacy_north, legacy_sprite.as_str())
        };
        let sprites = self.map.as_ref()?.tiles();
        let sprite = sprites.sprite_id(name)?;
        let open = if north {
            &recipe.north_open
        } else {
            &recipe.west_open
        };
        let open_sprite = open.as_deref().and_then(|name| sprites.sprite_id(name));
        let root = ContainerId::PlayerInventory { player: actor };
        let mut material_sources = vec![root];
        if matches!(recipe.kind, Kind::DryingRack | Kind::Barricade(_)) {
            if let Some(Argument::List(sources)) = modern
                .and_then(|table| Argument::named(table, "Arguments"))
                .and_then(|argument| match argument {
                    Argument::Table(entries) => Argument::named(entries, "containers"),
                    _ => None,
                })
            {
                for source in sources {
                    let Argument::Container(source) = source else {
                        continue;
                    };
                    let mut source = source.clone();
                    self.resolve_container_player(actor, &mut source);
                    if matches!(source, ContainerId::InventoryContainer { player, .. } if player == actor)
                        && !material_sources.contains(&source)
                    {
                        material_sources.push(source);
                    }
                }
            }
        }
        let at = if let Some(master) = recipe.footprint.get(name).and_then(|shape| shape.first()) {
            (at.0 + master.dx, at.1 + master.dy, at.2)
        } else {
            at
        };
        Some(BuildJob {
            actor,
            id,
            at,
            recipe: recipe.name.clone(),
            north,
            sprite,
            open_sprite,
            due: 0,
            material_sources,
            entity_recipe: modern.is_some(),
            special: None,
        })
    }

    fn woodwork_xp(&self, actor: i16, body: &BodyHealth) -> f32 {
        if let Some(&xp) = body.condition.other_skill_xp.get("Woodwork") {
            return xp;
        }
        // Only old worlds with a separate construction XP ledger need
        // their original starting level reconstructed. A missing skill on
        // a modern profile means zero, even after an admin profession edit.
        if self.legacy_woodwork(actor).is_none() {
            return 0.0;
        }
        let profession = self
            .descriptors
            .get(&actor)
            .and_then(|desc| nec_proto::survivor_desc_profession(desc));
        let levels = self
            .experience
            .starting_levels(profession.as_deref(), &body.condition.traits);
        nec_proto::health::xp_for_perk_level(
            levels.get("Woodwork").copied().unwrap_or(0) as u8,
            false,
        )
    }

    pub(super) fn legacy_woodwork(&self, actor: i16) -> Option<(&str, i32)> {
        let name = self.names.get(&actor)?;
        Some((name.as_str(), *self.topology.legacy_woodwork.get(name)?))
    }

    pub(super) fn build_duration_ms(&self, actor: i16) -> i64 {
        self.build_duration_units(actor, 200 - i64::from(self.build_skill(actor)) * 5)
    }

    fn build_duration_units(&self, actor: i16, ordinary: i64) -> i64 {
        // BuildAction.getDuration applies Handy after the instant override.
        let base = if self.instant_actions_enabled(actor) {
            1
        } else {
            ordinary
        };
        let units = base - if self.player_has_trait(actor, "handy") { 50 } else { 0 };
        units * timed_action::DURATION_UNIT_MS
    }

    pub(super) fn build_deadline(&self, duration: i64) -> u64 {
        // Action.setTimeData uses AnimEventEmulator.getDurationMax for any
        // negative duration, including Handy with instant actions (-980).
        self.now_ms().saturating_add(u64::try_from(duration).unwrap_or(1_800_000))
    }

    pub(super) fn build_skill(&self, actor: i16) -> u8 {
        let xp = self
            .bodies
            .get(&actor)
            .map_or(0.0, |body| self.woodwork_xp(actor, body));
        let earned = self.legacy_woodwork(actor).map_or(0, |(_, xp)| xp.max(0));
        nec_proto::health::perk_level(xp + earned as f32, false)
    }

    fn stage_recipe_xp(
        &self,
        actor: i16,
        recipe: &BuildRecipe,
        records: &mut Vec<StoreWrite>,
    ) -> Result<Option<BodyHealth>, &'static str> {
        let Some((skill, amount)) = &recipe.skill_xp else { return Ok(None) };
        let mut body = self.bodies.get(&actor).cloned().ok_or("missing builder")?;
        self.award_xp(actor, &mut body.condition, skill, *amount);
        records.push(self.profile_write(actor, &body).ok_or("missing builder profile")?);
        Ok(Some(body))
    }

    fn stage_build_xp(
        &self,
        actor: i16,
        raw: f32,
        records: &mut Vec<StoreWrite>,
    ) -> Result<Option<BodyHealth>, &'static str> {
        let body = self.bodies.get(&actor).ok_or("missing builder")?;
        let original = body
            .condition
            .other_skill_xp
            .get("Woodwork")
            .copied()
            .unwrap_or(0.0);
        let starting = self.woodwork_xp(actor, body);
        let legacy = self.legacy_woodwork(actor);
        if raw == 0.0 && legacy.is_none() && starting == original {
            return Ok(None);
        }
        let mut updated = body.clone();
        let earned = legacy.map_or(0, |(_, xp)| xp.max(0));
        updated
            .condition
            .add_skill_xp("Woodwork", starting - original + earned as f32);
        self.award_xp(actor, &mut updated.condition, "Woodwork", raw);
        records.push(
            self.profile_write(actor, &updated)
                .ok_or("missing builder profile")?,
        );
        if let Some((name, _)) = legacy {
            records.push(StoreWrite::delete(Key::Meta(format!(
                "{LEGACY_WOODWORK}{name}"
            ))));
        }
        Ok(Some(updated))
    }

    fn install_build_xp(&mut self, actor: i16, body: BodyHealth) {
        if let Some(name) = self.names.get(&actor) {
            self.topology.legacy_woodwork.remove(name);
        }
        self.bodies.insert(actor, body);
    }

    fn publish_recipe_xp(&mut self, actor: i16, body: BodyHealth) {
        let packet = body.condition.player_xp(actor);
        self.bodies.insert(actor, body);
        self.push(Target::Player(actor), PacketType::PlayerXp, packet);
    }

    fn publish_build_xp(&mut self, actor: i16, body: BodyHealth) {
        let packet = body.condition.player_xp(actor);
        self.install_build_xp(actor, body);
        self.push(Target::Player(actor), PacketType::PlayerXp, packet);
    }

    pub(super) fn migrate_build_xp(&mut self, actor: i16) {
        let mut records = Vec::new();
        let Ok(Some(body)) = self.stage_build_xp(actor, 0.0, &mut records) else {
            return;
        };
        if let Err(error) = self.inventory.store_mut().commit(&records) {
            eprintln!("could not migrate Woodwork XP for player {actor}: {error}");
            return;
        }
        self.install_build_xp(actor, body);
    }

    fn check_build(
        &mut self,
        job: &BuildJob,
    ) -> Result<BuildSelection, &'static str> {
        let at = job.at;
        let recipe = self.topology.recipes[&job.recipe].clone();
        // ISBuildIsoEntity.walkTo approaches the bottom, two tiles from the anchor.
        let reach = if recipe.kind == Kind::Stairs {
            if job.north { (at.0 + 2, at.1, at.2) } else { (at.0, at.1 + 2, at.2) }
        } else {
            at
        };
        // ISBuildingObject.tryBuild skips walkTo with Build Cheat. Limit the
        // native cursor to the actor's current floor and streamed area.
        let privileged = self.player_build_cheat(job.actor);
        let remote = privileged && job.entity_recipe && self.within_fixture_reach(
            job.actor, at, u32::from(self.player_relevant_range(job.actor)) * 8,
        );
        if self.dead.contains(&job.actor)
            || !(remote || self.near_site(job.actor, reach, 2.75))
            || !self.house_construction_allowed(job.actor, at.0, at.1)
        {
            return Err("invalid construction reach or permission");
        }
        let site = self.build_site(at, recipe.kind).ok_or("construction needs a map square")?;
        // A barricade is supported by its window or door edge, including the exterior side.
        if !matches!(recipe.kind, Kind::Barricade(_) | Kind::Stairs)
            && self.map.as_ref().is_none_or(|map| !map.tiles().is_walkable_floor(&site.sprites))
        {
            return Err("construction needs support");
        }
        if !recipe.footprint.is_empty() {
            self.build_footprint(job, &recipe)?;
        }
        if recipe.kind == Kind::Stairs {
            self.stair_landing(job)?;
        }
        if recipe.kind == Kind::Floor {
            self.check_floor(job, &site)?;
        }
        if recipe.kind == Kind::Campfire && !self.can_build_campfire(job.actor, at) {
            return Err("campfire site is blocked");
        }
        let rows = self.objects_on_site(at);
        // ISBuildIsoEntity checks W/N shelves against the opposite tile's edge.
        // E/S shelves can share their own square with the supporting wall.
        if recipe.kind == Kind::WindowGlass {
            let tiles = self.map.as_ref().ok_or("missing window tiles")?.tiles();
            let frame = |sprite| matches!(tiles.class_of(sprite),
                Some(nec_world::ObjectClass::WindowFrame { north }) if *north == job.north);
            let edge = |sprite| matches!(tiles.class_of(sprite),
                Some(nec_world::ObjectClass::Window(w)) if w.north == job.north);
            if !edge(job.sprite) || site.sprites.iter().copied().any(edge) || rows.iter().any(|r| edge(r.sprite)) {
                return Err("invalid or occupied glass edge");
            }
            if !site.sprites.iter().copied().any(frame) && !rows.iter().any(|r| {
                frame(r.sprite) || (r.is_built_window_frame() &&
                    matches!(r.form, Form::Thumpable { north, .. } if north == job.north))
            }) {
                return Err("missing window frame");
            }
        }
        let occupied = if recipe.against_wall {
            let tiles = self.map.as_ref().ok_or("missing wall tiles")?.tiles();
            let is_face = |face: &Option<String>| face.as_deref().and_then(|s| tiles.sprite_id(s)) == Some(job.sprite);
            let support = (at.0 + i32::from(is_face(&recipe.west)), at.1 + i32::from(is_face(&recipe.north)), at.2);
            let wall = |sprite| {
                let [north, west, corner, ..] = tiles.story_edges(sprite);
                corner || if job.north { north } else { west }
            };
            let edge = self.site(support).ok_or("missing shelf support square")?;
            if !edge.sprites.iter().copied().any(wall) && !self.object_rows(support).iter().any(|r| wall(r.sprite)) {
                return Err("shelf needs a matching wall");
            }
            rows.iter().any(|r| support != at || !wall(r.sprite))
        } else {
            !rows.is_empty()
        };
        if matches!(recipe.kind, Kind::Composter | Kind::CookingPit | Kind::Outdoor | Kind::Furniture | Kind::Container) && (occupied || self.has_campfire_at(at)
            || self.map.as_ref().is_none_or(|map| site.sprites.iter().any(|&sprite| {
                map.tiles().construction_collision(sprite).0
                    || map.tiles().containers_of(sprite).is_some_and(|c| c.primary.as_deref() == Some("composter"))
            }))) {
            return Err("fixture site is occupied");
        }
        let mut replacement = rows.iter().position(|row| {
            recipe.previous.contains(&row.name)
                && matches!(row.form, Form::Thumpable { north, .. } if north == job.north)
        });
        if !recipe.previous.is_empty() && replacement.is_none() {
            return Err("previous construction stage missing");
        }
        if recipe.kind == Kind::Door
            && !rows.iter().any(|row| {
                matches!(row.form, Form::Thumpable { frame: true, north, .. } if north == job.north)
            })
        {
            return Err("door needs a compatible frame");
        }
        if recipe.kind == Kind::Door && rows.iter().any(|row| {
            matches!(row.form, Form::Thumpable { door: true, north, .. } if north == job.north)
        }) {
            return Err(OCCUPIED_BUILD_EDGE);
        }
        if let Kind::Barricade(material) = recipe.kind {
            replacement = self.check_barricade_placement(job, &recipe, material, &rows)?;
        }
        if matches!(recipe.kind, Kind::Frame | Kind::Wall | Kind::Window | Kind::Gate)
            && rows.iter().enumerate().any(|(index, row)| {
                Some(index) != replacement
                    && matches!(row.form, Form::Thumpable { north, .. } if north == job.north)
                    && self.topology.recipes.get(&row.name).is_some_and(|existing| {
                        matches!(existing.kind, Kind::Frame | Kind::Wall | Kind::Window | Kind::Door | Kind::Gate)
                    })
            })
        {
            return Err(OCCUPIED_BUILD_EDGE);
        }
        if rows
            .iter()
            .enumerate()
            .any(|(index, row)| Some(index) != replacement && row.sprite == job.sprite)
        {
            return Err("identical build already occupies square");
        }
        let metal = matches!(recipe.kind, Kind::Barricade(BarricadeMaterial::MetalSheet | BarricadeMaterial::MetalBar));
        let uses_trade_skill = recipe.uses_trade_skill();
        let workstation = matches!(recipe.kind, Kind::CraftBench | Kind::CookingPit);
        if workstation && (!rows.is_empty() || self.has_campfire_at(at)) {
            return Err("workstation site is occupied");
        }
        if !privileged && (matches!(recipe.kind, Kind::Gate | Kind::Floor) || uses_trade_skill) && recipe.need_to_learn
            && !self.knows_literal_recipe(job.actor, &recipe.name)
        {
            return Err("unlearned construction recipe");
        }
        if workstation || uses_trade_skill {
            if !privileged && recipe.skill.as_ref().is_some_and(|(skill, level)| {
                self.build_skill_level(job.actor, skill) < *level
            }) {
                return Err("construction skill is too low");
            }
        } else if !metal && !privileged && self.build_skill(job.actor) < recipe.carpentry {
            return Err("carpentry skill is too low");
        }
        let mut items = Vec::new();
        for (index, container) in job.material_sources.iter().enumerate() {
            match self.inventory.items_in(container) {
                Ok(records) => items.extend(records.into_iter().map(|item| (container, item))),
                Err(_) if index != 0 => continue,
                Err(_) => return Err("builder inventory unavailable"),
            }
        }
        let mut edits = Vec::new();
        let mut tools = Vec::new();
        let mut materials = BuildMaterials::new();
        let mut barricade_material = None;
        let mut depleted = Vec::new();
        let mut used = HashSet::new();
        if privileged {
            return Ok(BuildSelection { materials, edits, depleted, replacement, tools, barricade_material });
        }
        let use_charges = workstation || uses_trade_skill || recipe.kind == Kind::Floor;
        for material in &recipe.materials {
            let mut matching: Vec<_> = items.iter().filter(|(_, item)| {
                !used.contains(&item.id())
                    && (material.alternatives.iter().any(|name| {
                        self.inventory.catalog().lookup(name) == Some(item.registry_id())
                    }) || material.tag.as_ref().is_some_and(|tag| {
                        self.inventory
                            .catalog()
                            .info(item.registry_id())
                            .is_some_and(|info| {
                                tag.split(';')
                                    .any(|tag| info.script.tags.iter().any(|value| value == tag))
                            })
                    }))
                    && (!material.require_full || self.inventory.catalog().info(item.registry_id())
                        .is_some_and(|info| super::medical::crafting::passes_is_full(item, &info.script)))
                    && (!material.require_not_dull || self.inventory.catalog().info(item.registry_id())
                        .is_some_and(|info| super::medical::crafting::passes_not_dull(item, &info.script)))
                    && (!material.keep || item.condition().unwrap_or(1) > 0)
            }).collect();
            // CraftRecipeData tries each explicit input type before advancing
            // to the next. Keep container and item order within each type.
            if material.tag.is_none() && material.alternatives.len() > 1 {
                matching.sort_by_key(|(_, item)| {
                    material.alternatives.iter().position(|name| {
                        self.inventory.catalog().lookup(name) == Some(item.registry_id())
                    })
                });
            }
            let matching = matching.into_iter();
            if !material.keep && (use_charges
                || matches!(recipe.kind, Kind::DryingRack | Kind::Barricade(_))) {
                let mut remaining = material.count;
                for (container, item) in matching {
                    let info = self
                        .inventory
                        .catalog()
                        .info(item.registry_id())
                        .ok_or("missing construction item")?;
                    let script = &info.script;
                    let available = if script.kind == "drainable" {
                        item.base_fields()
                            .and_then(|base| base.uses)
                            .unwrap_or(1)
                            .max(0) as usize
                    } else {
                        1
                    };
                    let consumed = remaining.min(available);
                    if consumed == 0 {
                        continue;
                    }
                    let insert = if available > consumed
                        || (use_charges || matches!(recipe.kind, Kind::Barricade(_)))
                            && script.kind == "drainable"
                            && script.keep_on_deplete
                    {
                        Some(
                            self.inventory.catalog().with_item_uses(&item, (available - consumed) as i32)
                                .ok_or("invalid construction material uses")?,
                        )
                    } else {
                        if use_charges && script.kind == "drainable" {
                            if let Some(name) = &script.replace_on_deplete {
                                depleted.push((edits.len(), name.clone()));
                            }
                        }
                        None
                    };
                    if matches!(recipe.kind, Kind::Gate | Kind::Wall | Kind::Frame | Kind::Window | Kind::Door | Kind::Stairs | Kind::Floor
                        | Kind::Furniture | Kind::Container) && material.record {
                        // Built structures record each input item once, even when it supplies several uses.
                        *materials.entry(info.full_type.clone()).or_default() += 1;
                    } else if recipe.kind == Kind::CraftBench {
                        *materials.entry(info.full_type.clone()).or_default() += consumed as u32;
                    }
                    if let Kind::Barricade(kind) = recipe.kind {
                        if kind.matches_item(&info.full_type) {
                            barricade_material.get_or_insert_with(|| item.clone());
                        }
                    }
                    edits.push(ItemEdit {
                        container: (*container).clone(),
                        remove: Some(item.id()),
                        insert,
                    });
                    remaining -= consumed;
                    if remaining == 0 {
                        break;
                    }
                }
                if remaining != 0 {
                    return Err("construction material or tool is missing");
                }
                used.extend(edits.iter().filter_map(|edit| edit.remove));
                continue;
            }
            let selected: Vec<_> = matching.take(material.count).collect();
            if selected.len() != material.count {
                return Err("construction material or tool is missing");
            }
            if material.keep {
                used.extend(selected.iter().map(|(_, item)| item.id()));
                if material.wear_multiplier.is_some() || material.sharpness_check {
                    tools.extend(selected.iter().map(|(container, item)| BuildTool {
                        container: (*container).clone(),
                        item: item.clone(),
                        wear_multiplier: material.wear_multiplier,
                        sharpness_check: material.sharpness_check,
                    }));
                }
            } else {
                for (container, item) in selected {
                    let info = self.inventory.catalog().info(item.registry_id()).ok_or("unknown building material")?;
                    if !matches!(recipe.kind, Kind::Wall | Kind::Gate | Kind::Window | Kind::Frame | Kind::Stairs | Kind::Outdoor | Kind::Furniture) || material.record {
                        *materials.entry(info.full_type.clone()).or_default() += 1;
                    }
                    used.insert(item.id());
                    edits.push(ItemEdit {
                        container: (*container).clone(),
                        remove: Some(item.id()),
                        insert: None,
                    });
                }
            }
        }
        if metal && recipe.skill.as_ref().is_some_and(|(skill, level)| {
            self.build_skill_level(job.actor, skill) < *level
        }) {
            return Err(METAL_SKILL_TOO_LOW);
        }
        Ok(BuildSelection {
            materials,
            edits,
            depleted,
            replacement,
            tools,
            barricade_material,
        })
    }

    pub(super) fn tick_topology(&mut self, now: u64) {
        self.tick_land_traps();
        let mut jobs: Vec<_> = self
            .topology
            .pending
            .extract_if(|_, pending| pending.job.due <= now)
            .map(|(_, job)| job)
            .collect();
        jobs.sort_by_key(|p| (p.job.due, p.job.actor, p.job.id));
        for PendingBuild { job, cheat_at_accept } in jobs {
            // Stock completes these actions without placing or consuming anything.
            let complete = match self.finish_build(&job) {
                Ok(()) | Err(OCCUPIED_BUILD_EDGE | METAL_SKILL_TOO_LOW) => true,
                // Stock ends the accepted timer with Done if Build Cheat was
                // revoked and the player cannot perform the ordinary recipe.
                // Keep placement, inventory and persistence failures distinct.
                Err("invalid construction reach or permission"
                    | "unlearned construction recipe"
                    | "construction skill is too low"
                    | "carpentry skill is too low"
                    | "construction material or tool is missing") => {
                    cheat_at_accept && !self.player_build_cheat(job.actor)
                }
                Err(_) => false,
            };
            self.push(
                Target::Player(job.actor),
                PacketType::BuildAction,
                response(job.id, if complete { 3 } else { 0 }, job.actor, None),
            );
        }
    }

    pub(super) fn leave_topology(&mut self, actor: i16) {
        self.topology.ramp_editors.remove(&actor);
        self.topology.property_editors.remove(&actor);
        self.topology.zombie_editors.remove(&actor);
        self.topology.pending.retain(|_, pending| pending.job.actor != actor);
        self.topology.region_requests.remove(&actor);
        self.topology.sent_regions.remove(&actor);
    }

    // ISBuildIsoEntity computes a local minimum perk level for cheat builds,
    // but its actual skillBonus uses CraftRecipe.getHighestRelevantSkillLevel.
    // Recipe requirements gate construction and never grant levels or HP.
    fn entity_build_health(&self, actor: i16, recipe: &BuildRecipe) -> i32 {
        let skill = recipe.wear_skills.iter().map(|name| match name.as_str() {
            "Woodwork" => self.build_skill(actor),
            other => self.build_skill_level(actor, other),
        }).max().unwrap_or(0);
        recipe.health.max(0) + i32::from(skill) * recipe.skill_base_health
            + recipe.scaled_bonus_health(self.sandbox.construction_bonus_points)
    }

    fn finish_build(&mut self, job: &BuildJob) -> Result<(), &'static str> {
        if let Some(SpecialBuild::Ramp(ramp)) = &job.special {
            return self.finish_ramp(job, ramp);
        }
        if let Some(SpecialBuild::Grave(tool)) = job.special {
            return self.dig_grave(job, tool);
        }
        if let Some(SpecialBuild::Trap(placement)) = &job.special {
            return self.finish_land_trap_placement(job, placement);
        }
        let selection = self.check_build(job)?;
        let recipe = self.topology.recipes[&job.recipe].clone();
        // Only ISBuildIsoEntity performs CraftRecipeData. A legacy action
        // can resolve to the same sprite without executing a recipe.
        let mut records = Vec::new();
        let history = if job.entity_recipe {
            Some(self.stage_recipe_history(job.actor, &recipe.name, &mut records)?)
        } else {
            None
        };
        let skill = recipe.skill_xp.as_ref().map_or("Woodwork", |(name, _)| name.as_str());
        let before = self.build_notice_xp(job.actor, skill);
        self.commit_build_recipe(job, &recipe, selection, records)?;
        if let Some(packet) = history {
            let gain = self.build_notice_xp(job.actor, skill) - before;
            if let Some(line) = self.craft_xp_notice(skill, gain) {
                self.skill_notice(job.actor, &line);
            }
            self.push(Target::Player(job.actor), PacketType::SyncPlayerFields, packet);
        }
        Ok(())
    }

    fn build_notice_xp(&self, actor: i16, skill: &str) -> f32 {
        self.bodies.get(&actor).map_or(0.0, |body| {
            if skill == "Woodwork" {
                self.woodwork_xp(actor, body) + self.legacy_woodwork(actor).map_or(0, |(_, xp)| xp.max(0)) as f32
            } else {
                body.condition.skill_xp(skill)
            }
        })
    }

    fn commit_build_recipe(
        &mut self,
        job: &BuildJob,
        recipe: &BuildRecipe,
        selection: BuildSelection,
        mut records: Vec<StoreWrite>,
    ) -> Result<(), &'static str> {
        let BuildSelection { materials, mut edits, depleted, replacement, tools, barricade_material } = selection;
        for (index, name) in depleted {
            let registry = self.inventory.catalog().lookup(&name).ok_or("unknown depleted container")?;
            let id = self.inventory.allocate_container_id();
            edits[index].insert = Some(self.inventory.build_item(registry, id)
                .ok_or("cannot create depleted container")?);
        }
        let material_count = edits.len();
        let mut wear_rng = self.craft_wear_rng.clone();
        self.stage_build_tool_wear(job.actor, recipe, tools, &mut edits, &mut wear_rng)?;
        if recipe.kind == Kind::DryingRack {
            self.finish_drying_build(job, recipe, edits, material_count, records)?;
            self.craft_wear_rng = wear_rng;
            return Ok(());
        }
        if let Kind::Barricade(material) = recipe.kind {
            self.finish_barricade_build(job, recipe, material, replacement, barricade_material, edits, records)?;
            self.craft_wear_rng = wear_rng;
            return Ok(());
        }
        if recipe.kind == Kind::Floor {
            self.finish_floor(job, recipe, edits, materials, records)?;
            self.craft_wear_rng = wear_rng;
            return Ok(());
        }
        if recipe.kind == Kind::Campfire {
            self.build_campfire_with_records(job.actor, job.at, edits, records)?;
            self.craft_wear_rng = wear_rng;
            return Ok(());
        }
        let mut rows = self.objects_on_site(job.at);
        let site = self.build_site(job.at, recipe.kind).ok_or("missing build site")?;
        let index = site.dynamic_index(replacement.unwrap_or(rows.len()));
        let max_health = if recipe.kind == Kind::Prop {
            // Stock shelter halves and log stools have 10 HP regardless of the builder's skill.
            10
        } else if matches!(recipe.kind, Kind::CraftBench | Kind::Gate | Kind::Outdoor | Kind::Furniture | Kind::Container
            | Kind::Wall | Kind::Frame | Kind::Window | Kind::Door | Kind::LampPillar)
            || (recipe.kind != Kind::AnimalFixture && recipe.uses_trade_skill())
        {
            self.entity_build_health(job.actor, &recipe)
        } else {
            let skill = self.build_skill(job.actor).max(recipe.carpentry);
            (recipe.health + i32::from(skill) * recipe.skill_base_health).max(50)
        };
        let footprint = (!recipe.footprint.is_empty())
            .then(|| self.build_footprint(job, &recipe))
            .transpose()?;
        let wheel_materials = if recipe.name == "Pottery_Wheel" {
            materials.clone()
        } else {
            BuildMaterials::new()
        };
        let furniture = if matches!(recipe.kind, Kind::Furniture | Kind::Container)
            || recipe.name.starts_with("WoodDoorFrameLvl") || recipe.name.starts_with("WoodenDoorLvl")
            || matches!(recipe.name.as_str(), "LogWall" | "LogWindowFrameLvl1")
        {
            let tiles = self.map.as_ref().ok_or("missing furniture tiles")?.tiles();
            let mut material_order: Vec<_> = materials.keys().cloned().collect();
            material_order.sort_by_key(|name| recipe.materials.iter()
                .position(|input| input.alternatives.contains(name)).unwrap_or(usize::MAX));
            let faces = [&recipe.west, &recipe.north, &recipe.east, &recipe.south];
            let rotation = faces.iter().position(|face| {
                face.as_deref().and_then(|sprite| tiles.sprite_id(sprite)) == Some(job.sprite)
            }).ok_or("missing furniture face")? as u8 + 1;
            let storage = self.furniture_storage(job.sprite);
            if recipe.kind == Kind::Container && storage.is_none() { return Err("missing storage sprite"); }
            Some(FurnitureBuild {
                time: recipe.time,
                storage,
                against_wall: recipe.against_wall,
                corner: recipe.corner.clone(),
                entity_style: if recipe.kind == Kind::Furniture { None } else { recipe.entity_style.clone() },
                rotation,
                crafting_bank: recipe.crafting_bank.clone(),
                completion_sound: recipe.completion_sound.clone(),
                material_order,
                moved_condition: None,
            })
        } else { None };
        let form = match recipe.kind {
            // ISBuildIsoEntity routes props through placeMoveableInternal.
            Kind::Prop => self.furniture_form(job.sprite),
            Kind::Outdoor | Kind::Furniture => {
                let tiles = self.map.as_ref().ok_or("missing outdoor tiles")?.tiles();
                let (blocks_placement, can_pass_through) = tiles.construction_collision(job.sprite);
                Form::Outdoor {
                    furniture,
                    style: recipe.entity_style.clone().ok_or("missing outdoor style")?,
                    north: job.north,
                    blocks_placement,
                    can_pass_through,
                    hoppable: tiles.is_hoppable(job.sprite, true) || tiles.is_hoppable(job.sprite, false),
                    thumpable: recipe.thumpable,
                    materials,
                }
            }
            // Stock places these props as IsoFireplace, with the tile's campfire container.
            Kind::WindowGlass => Form::Furniture { storage: None },
            Kind::CookingPit => {
                let storage = self.furniture_storage(job.sprite)
                    .filter(|(kind, _)| matches!(kind.as_str(), "campfire" | "woodstove"))
                    .ok_or("missing fireplace storage")?;
                Form::Furniture { storage: Some(storage) }
            }
            Kind::Composter => Form::Furniture {
                storage: Some(("composter".into(),
                    self.stage_new_composter(job.at, index, job.sprite, &mut records)?)),
            },
            Kind::LampPillar => Form::Pillar(self.build_pillar(job, recipe, &edits)?),
            Kind::CraftBench => {
                let bench = recipe.bench.clone().ok_or("missing craft bench definition")?;
                let (blocks_placement, can_pass_through) = self.map.as_ref()
                    .ok_or("missing craft bench tile definitions")?
                    .tiles().construction_collision(job.sprite);
                Form::CraftBench {
                    north: job.north,
                    skin: bench.skin,
                    style: bench.style,
                    recipe_query: bench.recipe_query,
                    footprint: None,
                    thumpable: bench.thumpable,
                    blocks_placement,
                    can_pass_through,
                }
            }
            Kind::RainCollector => {
                let spec = recipe.collector.ok_or("missing rain collector definition")?;
                let mut collector = CollectorState::new(spec);
                if recipe.name == "Amphora" {
                    collector.set_amphora_rain_factor(spec.rain_factor);
                }
                Form::RainCollector(collector)
            }
            kind => Form::Thumpable {
                entity_build: furniture.map(Box::new),
                finish: None,
                materials,
                north: kind == Kind::Pole || job.north,
                frame: kind == Kind::Frame && recipe.name.contains("DoorFrame"),
                door: matches!(kind, Kind::Door | Kind::Gate),
                open: false,
                open_sprite: job.open_sprite,
                lock_key: -1,
                lock_code: 0,
                padlocked: false,
                container: kind == Kind::Container,
            },
        };
        let mut row = Object {
            id: self.next_object_id().ok_or("object IDs exhausted")?,
            name: recipe.name.clone(),
            sprite: job.sprite,
            health: max_health,
            max_health,
            form,
        };
        let mut children = Vec::new();
        let mut landing = None;
        let mut decks = Vec::new();
        if let Some(shape) = footprint.as_ref().filter(|_| matches!(recipe.kind, Kind::Prop | Kind::Furniture)) {
            for (offset, &(other, sprite, index)) in shape.iter().enumerate().skip(1) {
                let mut child = row.clone();
                child.id = row.id.checked_add(offset as i32).ok_or("object IDs exhausted")?;
                child.sprite = sprite;
                if let Form::Outdoor { furniture: Some(build), blocks_placement, can_pass_through, hoppable, .. } = &mut child.form {
                    build.storage = self.furniture_storage(sprite);
                    let tiles = self.map.as_ref().ok_or("missing furniture tiles")?.tiles();
                    (*blocks_placement, *can_pass_through) = tiles.construction_collision(sprite);
                    *hoppable = tiles.is_hoppable(sprite, true) || tiles.is_hoppable(sprite, false);
                } else {
                    child.form = self.furniture_form(sprite);
                }
                child.name.push_str(":panel");
                children.push((other, index, child));
            }
        } else if let Some(shape) = footprint.as_ref().filter(|_| recipe.kind == Kind::Stairs) {
            landing = self.stair_landing(job)?;
            let tiles = self.map.as_ref().ok_or("missing stair tiles")?.tiles();
            for &(at, _, _) in shape {
                if at.2 != 0 { continue; }
                let site = self.site(at).ok_or("missing stair square")?;
                if !site.sprites.iter().copied().any(|id| tiles.is_stair_water(id)) {
                    continue;
                }
                let base = site.sprites.iter().position(|&id| tiles.is_floor(id))
                    .ok_or("missing water floor")?;
                let sprite = tiles.sprite_id(if recipe.name == "Metal_Stairs" {
                    "constructedobjects_01_86"
                } else { "carpentry_02_57" }).ok_or("missing stair deck")?;
                let floor = floors::Floor::deck(sprite);
                records.push(Self::floor_record(at, &floor)?);
                let mut removals = Vec::new();
                for (i, &id) in site.sprites.iter().enumerate().rev() {
                    if i == base || !tiles.is_stair_water(id) { continue; }
                    let mut r = self.stage_authored_removal(at, i as i16,
                        site.legacy_object_index(i), id, &site.sprites).map_err(|_| "shore clearance")?;
                    records.append(&mut r.writes);
                    removals.push((i, r));
                }
                decks.push((at, base, floor, removals));
            }
            if let Some((at, _, floor)) = &landing {
                records.push(Self::floor_record(*at, floor)?);
            }
            for (offset, &(other, sprite, index)) in shape.iter().enumerate().skip(1) {
                let mut child = row.clone();
                child.id = row.id.checked_add(offset as i32).ok_or("object IDs exhausted")?;
                child.sprite = sprite;
                child.name.push_str(":panel");
                children.push((other, index, child));
            }
            self.add_stair_supports(job, &row, &site, &mut children)?;
        } else if let Some(shape) = footprint.as_ref().filter(|_| recipe.kind == Kind::Gate) {
            let tiles = self.map.as_ref().ok_or("missing gate tiles")?.tiles();
            for (offset, &(other, sprite, other_index)) in shape.iter().enumerate() {
                let part = tiles.double_door_part(sprite).ok_or("missing gate panel")?;
                let expected = if job.north { offset + 1 } else { 4 - offset };
                if usize::from(part.number()) != expected {
                    return Err("invalid gate panel order");
                }
                let mut panel = row.clone();
                panel.id = row.id.checked_add(offset as i32).ok_or("object IDs exhausted")?;
                panel.sprite = sprite;
                let Form::Thumpable { open_sprite, .. } = &mut panel.form else {
                    return Err("invalid gate panel");
                };
                *open_sprite = Some(part.open_sprite);
                if offset == 0 {
                    row = panel;
                } else {
                    // Only the first tile owns the entity's UI and recipe components.
                    panel.name.push_str(if shape.len() == 2 { "Leaf" } else { ":panel" });
                    children.push((other, other_index, panel));
                }
            }
        } else if let Some(shape) = footprint {
            let Form::CraftBench { footprint, .. } = &mut row.form else {
                return Err("invalid craft bench footprint");
            };
            if !nec_game::dictionary::SPRITE_CONFIGS.iter().any(|&(key, _, _)| {
                key.strip_prefix("Base.") == Some(row.name.as_str())
            }) {
                return Err("missing workstation sprite registration");
            }
            *footprint = Some(BenchFootprint {
                moved: false, rotated: false, previous_move: false, materials: wheel_materials,
                master: true, master_id: row.id, origin: job.at,
                other: shape.get(1).map_or(job.at, |tile| tile.0),
                extensions: shape.iter().skip(2).map(|tile| tile.0).collect(),
            });
            for (offset, (other, sprite, other_index)) in shape.into_iter().enumerate().skip(1) {
                let mut child = row.clone();
                child.id = child.id.checked_add(offset as i32).ok_or("object IDs exhausted")?;
                child.sprite = sprite;
                let Form::CraftBench { footprint: Some(tile), blocks_placement, can_pass_through, .. } = &mut child.form else {
                    return Err("invalid craft bench extension");
                };
                tile.master = false;
                (*blocks_placement, *can_pass_through) = self.map.as_ref()
                    .ok_or("missing craft bench tile definitions")?.tiles().construction_collision(sprite);
                children.push((other, other_index, child));
            }
        }
        if let Some(replace) = replacement {
            rows[replace] = row.clone();
        } else {
            rows.push(row.clone());
        }
        let uses_recipe_xp = matches!(recipe.kind, Kind::CraftBench | Kind::CookingPit)
            || recipe.uses_trade_skill();
        let xp = if uses_recipe_xp {
            self.stage_recipe_xp(job.actor, recipe, &mut records)?
        } else {
            self.stage_build_xp(job.actor, recipe.experience as f32, &mut records)?
        };
        if recipe.kind == Kind::AnimalFixture {
            self.build_animal_fixture(
                job.actor,
                job.at,
                job.sprite,
                &recipe.name,
                max_health,
                &edits,
                records,
            )?;
        } else {
            let mut squares = vec![(job.at, rows)];
            for (at, _, child) in &children {
                let mut existing = self.objects_on_site(*at);
                existing.push(child.clone());
                squares.push((*at, existing));
            }
            self.commit_topologies(squares, &edits, records)?;
        }
        self.craft_wear_rng = wear_rng;
        if let Some(body) = xp {
            if uses_recipe_xp {
                self.publish_recipe_xp(job.actor, body);
            } else {
                self.publish_build_xp(job.actor, body);
            }
        }
        if recipe.kind == Kind::AnimalFixture {
            // The fixture commit already published its materials and all tiles.
            return Ok(());
        }
        self.publish_build_materials(job.actor, edits);
        if replacement.is_some() {
            self.tell_topology_removed(job.at, index);
        }
        if let Some((at, index, floor)) = landing {
            let payload = floor.body().to_remote(floor.sprite, at, index as i32);
            self.install_floor(at, floor);
            self.announce_m8_square(at, PacketType::AddItemToMap, payload);
        }
        // Stock adds the section first, then replaces water with a plain
        // floor behind it. Keep the same slots when the chunk streams back.
        self.tell_topology_added(job.at, index, &row);
        for (at, index, child) in children {
            self.tell_topology_added(at, index, &child);
        }
        for (at, base, floor, removals) in decks {
            let slot = base - removals.iter().filter(|(i, _)| *i < base).count();
            for (i, r) in removals {
                self.finish_authored_removal(r.object, r.laundry);
                self.tell_topology_removed(at, i);
            }
            self.tell_topology_removed(at, slot);
            let payload = floor.body().to_remote(floor.sprite, at, (slot + 1) as i32);
            self.install_floor(at, floor);
            self.register_topology(at, self.objects_on_site(at));
            self.announce_m8_square(at, PacketType::AddItemToMap, payload);
        }
        Ok(())
    }

    // BuildAction.perform rolls this before the recipe runs, even if the
    // primary hammer isn't one of the selected tools.
    fn held_stone_hammer_wear(
        &mut self,
        actor: i16,
        rng: &mut nec_game::loot::Rng,
    ) -> Result<Option<ItemEdit>, &'static str> {
        let Some(&(id, _)) = self.hands.get(&actor) else { return Ok(None) };
        let root = ContainerId::PlayerInventory { player: actor };
        let Some(mut item) = self.own_inventory_item(actor, &root, id) else { return Ok(None) };
        let Some(info) = self.inventory.catalog().info(item.registry_id()) else { return Ok(None) };
        if info.full_type != "Base.HammerStone" || rng.below(info.script.condition_lower_chance) != 0 {
            return Ok(None);
        }
        let condition = item.condition().unwrap_or(info.script.condition_max);
        item.set_condition(condition.saturating_sub(1)).ok_or("invalid stone hammer")?;
        Ok(Some(ItemEdit { container: root, remove: Some(id), insert: Some(item) }))
    }

    fn stage_build_tool_wear(
        &mut self,
        actor: i16,
        recipe: &BuildRecipe,
        tools: Vec<BuildTool>,
        edits: &mut Vec<ItemEdit>,
        rng: &mut nec_game::loot::Rng,
    ) -> Result<(), &'static str> {
        let mut hammer = self.held_stone_hammer_wear(actor, rng)?;
        if tools.is_empty() {
            edits.extend(hammer);
            return Ok(());
        }
        let root = ContainerId::PlayerInventory { player: actor };
        let held = self
            .hands
            .get(&actor)
            .map(|hands| hands.0)
            .filter(|&id| id >= 0)
            .and_then(|id| self.own_inventory_item(actor, &root, id));
        let condition = &self.bodies.get(&actor).ok_or("missing builder")?.condition;
        let weapon_level = held
            .and_then(|item| self.inventory.catalog().info(item.registry_id()))
            .filter(|info| info.script.kind == "weapon")
            .map_or(0, |info| held_weapon_level(condition, &info.script) / 2);
        let recipe_level = recipe
            .wear_skills
            .iter()
            .map(|skill| self.build_skill_level(actor, skill))
            .max()
            .unwrap_or(0);
        let maintenance =
            i32::from(recipe_level) + i32::from(craft_skill_level(condition, "Maintenance"));
        for BuildTool {
            container,
            item,
            wear_multiplier,
            sharpness_check,
        } in tools
        {
            let script = &self
                .inventory
                .catalog()
                .info(item.registry_id())
                .ok_or("missing construction tool")?
                .script;
            let skill = maintenance
                + if script.kind == "weapon" {
                    weapon_level
                } else {
                    0
                };
            // Both rolls can affect the same tool. Commit one replacement
            // and sync its final fields once.
            let prior = if hammer.as_ref().is_some_and(|e| e.remove == Some(item.id())) {
                hammer.take().and_then(|e| e.insert)
            } else {
                None
            };
            let worn = wear_tool(
                prior.as_ref().unwrap_or(&item),
                script,
                (wear_multiplier, sharpness_check),
                false,
                skill,
                rng,
            )
            .map_err(|_| "invalid construction tool")?;
            if worn != item {
                edits.push(ItemEdit {
                    container,
                    remove: Some(item.id()),
                    insert: Some(worn),
                });
            }
        }
        edits.extend(hammer);
        Ok(())
    }

    pub(super) fn publish_build_materials(&mut self, actor: i16, edits: Vec<ItemEdit>) {
        let (tools, materials): (Vec<_>, Vec<_>) = edits.into_iter().partition(|edit| {
            edit.insert
                .as_ref()
                .is_some_and(|item| Some(item.id()) == edit.remove)
        });
        self.publish_item_edits(actor, materials);
        for edit in tools {
            if let Some(item) = edit.insert {
                self.publish_worn_craft_tool(actor, &edit.container, &item);
            }
        }
    }

    fn build_footprint(
        &self,
        job: &BuildJob,
        recipe: &BuildRecipe,
    ) -> Result<Vec<(At, i32, usize)>, &'static str> {
        self.checked_footprint(job.actor, job.at, job.sprite, recipe)
    }

    fn checked_footprint(&self, actor: i16, origin: At, anchor: i32, recipe: &BuildRecipe)
        -> Result<Vec<(At, i32, usize)>, &'static str>
    {
        self.checked_replacement_footprint(actor, origin, anchor, recipe, None)
    }

    fn checked_replacement_footprint(&self, actor: i16, origin: At, anchor: i32,
        recipe: &BuildRecipe, replacing: Option<i32>,
    ) -> Result<Vec<(At, i32, usize)>, &'static str> {
        let tiles = self
            .map
            .as_ref()
            .ok_or("missing construction tile catalog")?
            .tiles();
        let footprint = recipe
            .footprint
            .iter()
            .find_map(|(name, footprint)| {
                (tiles.sprite_id(name) == Some(anchor)).then_some(footprint)
            })
            .ok_or("missing construction footprint")?;
        let master = footprint.first().ok_or("empty construction footprint")?;
        footprint
            .iter()
            .map(|tile| {
                let at = (origin.0 + tile.dx - master.dx, origin.1 + tile.dy - master.dy, origin.2);
                if !self.house_construction_allowed(actor, at.0, at.1) {
                    return Err("construction footprint is protected");
                }
                let square = self
                    .build_site(at, recipe.kind)
                    .ok_or("construction footprint is missing a square")?;
                let sprite = tiles.sprite_id(&tile.sprite).ok_or("unknown construction footprint tile")?;
                // In 42.23 the final solid / BlocksPlacement test rejects
                // wood and log flights on water. Metal even permits a wet foot.
                let stair = recipe.kind == Kind::Stairs;
                let water = stair && square.sprites.iter().any(|&id| tiles.is_water_tile(id));
                let supported = if water {
                    at.2 == 0
                        && !tiles.construction_collision(sprite).0
                        && !tiles.is_solid_trans(sprite)
                } else {
                    (tiles.is_walkable_floor(&square.sprites)
                        || stair && self.connected_stair_air(at, &square))
                        && !(stair && square.sprites.iter().any(|&id| tiles.is_solid_trans(id)))
                };
                if !supported
                    || self.has_campfire_at(at)
                    || self.vehicle_intersects_square(at)
                    // check_build separately verifies the exact supporting edge for a shelf.
                    || self.object_rows(at).iter().any(|row| {
                        if at != origin { return true; }
                        let [north, west, corner, ..] = tiles.story_edges(row.sprite);
                        Some(row.id) != replacing && !(recipe.against_wall && (north || west || corner))
                    })
                    || square.sprites.iter().any(|&sprite| {
                        let vision = tiles.vision(sprite);
                        tiles.construction_collision(sprite).0
                            || (tile.dy != 0
                                && (vision.collide[0] || vision.cuts[0] || vision.door[0]))
                            || (tile.dx != 0
                                && (vision.collide[1] || vision.cuts[1] || vision.door[1]))
                    })
                {
                    return Err("construction footprint is blocked");
                }
                Ok((at, sprite, square.sprites.len()))
            })
            .collect()
    }

    fn finish_drying_build(
        &mut self,
        job: &BuildJob,
        recipe: &BuildRecipe,
        mut edits: Vec<ItemEdit>,
        material_count: usize,
        mut records: Vec<StoreWrite>,
    ) -> Result<(), &'static str> {
        let footprint = self.build_footprint(job, recipe)?;
        let bench = recipe
            .bench
            .as_ref()
            .ok_or("missing drying rack definition")?;
        let skill = self.build_skill(job.actor).max(recipe.carpentry);
        let health = (recipe.health + i32::from(skill) * recipe.skill_base_health).max(50);
        let (capacity, anim) = match self.craft_catalog.drying_logic.get(&bench.recipe_query) {
            Some(logic) => (
                u16::try_from(logic.capacity).map_err(|_| "invalid rack capacity")?,
                logic.anim.clone(),
            ),
            None => (grain_rack_capacity(), grain_rack_anim()),
        };
        let first_id = self.next_object_id().ok_or("object IDs exhausted")?;
        let tiles = self
            .map
            .as_ref()
            .ok_or("missing construction tile catalog")?
            .tiles();
        let rows = footprint
            .iter()
            .enumerate()
            .map(|(number, &(at, sprite, index))| {
                let id = first_id
                    .checked_add(number as i32)
                    .ok_or("object IDs exhausted")?;
                let (blocks_placement, can_pass_through) = tiles.construction_collision(sprite);
                Ok((
                    at,
                    index,
                    Object {
                        id,
                        sprite,
                        name: recipe.name.clone(),
                        health,
                        max_health: health,
                        form: Form::DryingRack {
                            north: job.north,
                            master: number == 0,
                            master_id: first_id,
                            origin: job.at,
                            skin: bench.skin.clone(),
                            style: bench.style.clone(),
                            recipe_query: bench.recipe_query.clone(),
                            thumpable: recipe.thumpable,
                            blocks_placement,
                            can_pass_through,
                            capacity,
                            anim: anim.clone(),
                            overlay: None,
                        },
                    },
                ))
            })
            .collect::<Result<Vec<_>, &'static str>>()?;
        let xp = self.stage_build_xp(job.actor, recipe.experience as f32, &mut records)?;
        self.commit_topologies(
            rows.iter()
                .map(|(at, _, row)| (*at, vec![row.clone()]))
                .collect(),
            &edits,
            records,
        )?;
        if let Some(body) = xp {
            self.publish_build_xp(job.actor, body);
        }
        let tools = edits.split_off(material_count);
        self.send_medical_edits(job.actor, edits);
        self.publish_build_materials(job.actor, tools);
        self.sync_carry_change(job.actor);
        for (at, index, row) in rows {
            self.tell_topology_added(at, index, &row);
        }
        Ok(())
    }

    fn build_skill_level(&self, actor: i16, skill: &str) -> u8 {
        let xp = self.bodies.get(&actor)
            .and_then(|body| body.condition.other_skill_xp.get(skill))
            .copied().unwrap_or_default();
        nec_proto::health::perk_level(xp, false)
    }

    pub(super) fn dynamic_object(&self, at: At, index: i32) -> Option<(usize, &Object)> {
        let local = self.site(at)?.dynamic_slot(usize::try_from(index).ok()?)?;
        Some((local, self.topology.squares.get(&at)?.get(local)?))
    }

    pub(super) fn apply_built_door_sync(
        &mut self, actor: i16, at: At, index: i16, payload: &[u8],
    ) -> bool {
        let Some((_, row)) = self.dynamic_object(at, i32::from(index)) else { return false };
        if !matches!(row.name.as_str(), "WoodenDoorLvl1" | "WoodenDoorLvl2" | "WoodenDoorLvl3"
            | "MetalDoorLvl1" | "MetalDoorLvl2") {
            return false;
        }
        let durable = row.id;
        // Only the open bit may change. Check the actor, both health copies,
        // lock fields and failure indicators against the authoritative snapshot.
        let Some(mut expected) = self.thumpable_state_payload(at, index, actor) else { return false };
        let open = expected.len() - 16;
        expected[open] ^= 1;
        if payload != expected { return false; }
        self.finish_build_edit(actor, EditJob { at, index, durable, edit: Edit::ToggleDoor, duration: 0 }).is_ok()
    }

    pub(super) fn tell_thumpable_state(&mut self, at: At, index: i16, actor: i16) {
        if let Some(out) = self.thumpable_state_payload(at, index, actor) {
            self.announce_m8_square(at, PacketType::SyncIsoObject, out);
        }
    }

    pub(super) fn thumpable_state_payload(&self, at: At, index: i16, actor: i16) -> Option<Vec<u8>> {
        let (_, row) = self.dynamic_object(at, i32::from(index))?;
        let Form::Thumpable {
            open,
            padlocked,
            lock_key,
            ..
        } = row.form
        else {
            return None;
        };
        let Ok(index) = i8::try_from(index) else {
            return None;
        };
        // IsoObject's reserve, fluid component marker and IHasHealth prefix.
        let mut body = vec![0; 5];
        put_i32(&mut body, row.health);
        body.extend([u8::from(open), 0, 0, u8::from(padlocked)]);
        put_i32(&mut body, lock_key);
        put_i32(&mut body, row.health);
        put_i16(&mut body, actor);
        body.extend([0, 0]); // toggle-failed sound indicators
        Some(SyncIsoObject {
            class_id: nec_proto::map_object::CLASS_THUMPABLE,
            x: at.0,
            y: at.1,
            z: at.2,
            index,
            exist: 1,
            state: 0,
            body,
        }
        .encode())
    }

    pub(super) fn tell_thumpable_lock(&mut self, at: At, index: i16) {
        let Some((_, row)) = self.dynamic_object(at, i32::from(index)) else {
            return;
        };
        let Form::Thumpable {
            lock_key,
            lock_code,
            padlocked,
            ..
        } = row.form
        else {
            return;
        };
        let mut out = vec![1];
        put_i16(&mut out, index);
        put_i32(&mut out, at.0);
        put_i32(&mut out, at.1);
        out.push(at.2 as u8);
        put_i32(&mut out, lock_code);
        out.push(u8::from(padlocked));
        put_i32(&mut out, lock_key);
        self.announce_m8_square(at, PacketType::SyncThumpable, out);
    }

    pub fn on_thumpable_packet(&mut self, actor: i16, kind: PacketType, bytes: &[u8]) {
        if self.dead.contains(&actor) || !self.positions.contains_key(&actor) {
            return;
        }
        let mut r = Reader::new(bytes);
        match kind {
            PacketType::AddObjectToMap => self.brush_tile(actor, bytes),
            PacketType::UpdateItemSprite => { self.edit_fence(actor, bytes); }
            PacketType::SyncThumpable => {
                if r.u8().ok() != Some(1) {
                    return;
                }
                let (Ok(index), Ok(x), Ok(y), Ok(z), Ok(_), Ok(_), Ok(_), Ok(())) = (
                    r.i16(),
                    r.i32(),
                    r.i32(),
                    r.u8(),
                    r.i32(),
                    r.bool(),
                    r.i32(),
                    r.finish(),
                ) else {
                    return;
                };
                let at = (x, y, i32::from(z as i8));
                if self.near_site(actor, at, 2.5) && self.house_interaction_allowed(actor, x, y) {
                    self.tell_thumpable_lock(at, index);
                }
            }
            PacketType::SledgehammerDestroy => {
                if !self.has_capability(actor, "UseDebugContextMenu")
                    || !self.sledgehammer_enabled()
                {
                    return;
                }
                let (Ok(x), Ok(y), Ok(z), Ok(index), Ok(())) =
                    (r.i32(), r.i32(), r.u8(), r.i16(), r.finish())
                else {
                    return;
                };
                let at = (x, y, i32::from(z as i8));
                if !self.near_site(actor, at, 24.0) || !self.house_interaction_allowed(actor, x, y) {
                    return;
                }
                let Some((local, row)) = self.dynamic_object(at, i32::from(index)) else {
                    self.destroy_authored_tile(at, index, bytes);
                    return;
                };
                if matches!(row.form, Form::Fixture { .. }) {
                    return;
                }
                let mut rows = self.objects_on_site(at);
                rows.remove(local);
                if self.commit_topology(at, rows, &[], Vec::new()).is_ok() {
                    self.publish_editor_removal(at, index as usize, bytes);
                }
            }
            PacketType::ZombieHitThumpable => self.zombie_thump(actor, bytes),
            _ => {}
        }
    }

    // Stock resolves square references only in the loaded world. Bound
    // terrain reads to active view ranges before resolving a remote index.
    pub(super) fn contact_site_exists(&self, at: At, index: Option<i32>) -> bool {
        if !self.positions.iter().any(|(&id, &(px, py, _))| {
            let radius = f32::from(self.player_relevant_range(id)) * 8.0;
            (px - at.0 as f32).abs() <= radius && (py - at.1 as f32).abs() <= radius
        }) {
            return false;
        }
        let Some(site) = self.site(at) else { return false };
        let Some(index) = index else { return true };
        let Ok(index) = usize::try_from(index) else { return false };
        index < site.sprites.len() || site.dynamic_slot(index).is_some_and(|slot|
            self.topology.squares.get(&at).is_some_and(|rows| slot < rows.len()))
    }

    fn zombie_thump(&mut self, actor: i16, bytes: &[u8]) {
        let mut r = Reader::new(bytes);
        let Ok(count) = r.i16() else { return };
        if !(0..=128).contains(&count) || r.remaining() != count as usize * 18 {
            return;
        }
        // Stock resolves the entire list before processing any object. A
        // later rejected entry must not leave the first door changed.
        enum Target {
            Dynamic(i32),
            Door(i16, nec_world::DoorTile),
        }
        let mut pending = Vec::with_capacity(count as usize);
        let mut furthest = 0.0_f32;
        for _ in 0..count {
            let start = r.consumed();
            let (Ok(zombie), Ok(x), Ok(y), Ok(z), Ok(index)) =
                (r.i16(), r.f32(), r.f32(), r.f32(), r.i32())
            else {
                return;
            };
            let Some(at) = position_square([x, y, z]) else { continue };
            if index < 0 || self.zombies.owner_of(zombie) != Some(actor) {
                continue;
            }
            let Some(packet) = self.zombies.packet(zombie) else { continue };
            let distance = (packet.x - x).hypot(packet.y - y);
            if distance > 10.0 {
                if !self.contact_site_exists(at, Some(index)) {
                    continue;
                }
                furthest = furthest.max(distance);
            } else if distance <= 2.5 && f32::from(packet.z.unwrap_or(0)) == z {
                if let Some((_, row)) = self.dynamic_object(at, index) {
                    pending.push((zombie, at, index, Target::Dynamic(row.id), &bytes[start..r.consumed()]));
                } else if let Ok(slot) = i16::try_from(index) {
                    if let Some(nec_world::ObjectClass::Door(tile)) =
                        self.inventory.object_class_at(at.0, at.1, at.2, slot)
                    {
                        pending.push((zombie, at, index, Target::Door(slot, tile), &bytes[start..r.consumed()]));
                    }
                }
            }
        }
        if self.reject_distant_contact(actor, "ZombieHitThumpablePacket", furthest) {
            return;
        }
        let now = self.now_ms();
        let mut seen = HashSet::new();
        for (zombie, at, index, target, record) in pending {
            if !seen.insert(zombie)
                || self.topology.last_thumps.get(&zombie).is_some_and(|last| now < *last + 400)
            {
                continue;
            }
            // A previous record can destroy an object and shift the list.
            let mut body = 1_i16.to_be_bytes().to_vec();
            body.extend_from_slice(record);
            let hit = ZombieThump { zombie, at, received_ms: now, body };
            match target {
                Target::Dynamic(id) => {
                    self.finish_exertion();
                    if self.dynamic_object(at, index).is_some_and(|(_, row)| row.id == id)
                        && self.damage_topology_from_zombie(at, index)
                    {
                        self.publish_thump(hit);
                    }
                }
                Target::Door(slot, tile) => {
                    if matches!(self.inventory.object_class_at(at.0, at.1, at.2, slot),
                        Some(nec_world::ObjectClass::Door(current)) if current == tile)
                    {
                        self.zombie_hit_door(actor, hit, slot, &tile, count == 1);
                    }
                }
            }
        }
    }

    // A crawler can send a failed lock attempt in the same datagram as
    // the hit. Only the exact prior state may pass the in-flight write.
    pub(super) fn repeated_saving_door(
        &self, sync: &SyncIsoObject, door: &nec_proto::inventory::DoorSync,
    ) -> Option<(bool, bool, bool, i32)> {
        let saved = self.topology.saving_door.as_ref()?;
        let (open, locked, by_key, _) = saved.state;
        (sync.exist == 1 && (sync.x, sync.y, sync.z) == saved.at
            && i16::from(sync.index) == saved.index && !door.has_parts
            && (door.open, door.locked, door.locked_by_key) == (open, locked, by_key)
            && door.health == saved.previous_health).then_some(saved.state)
    }

    pub(super) fn independent_door_report(&self, player: i16, bytes: &[u8]) -> bool {
        if self.topology.saving_door.is_none() { return false; }
        let Ok(sync) = SyncIsoObject::decode(bytes) else { return false };
        sync.class_id == nec_proto::map_object::CLASS_DOOR
            && nec_proto::inventory::DoorSync::parse(&sync.body)
                .and_then(|door| self.repeated_saving_door(&sync, &door)).is_some()
            && self.house_interaction_allowed(player, sync.x, sync.y)
    }

    fn publish_thump(&mut self, hit: ZombieThump) {
        self.topology.last_thumps.insert(hit.zombie, hit.received_ms);
        self.announce_m8_square(hit.at, PacketType::ZombieHitThumpable, hit.body);
    }

    fn zombie_hit_door(
        &mut self, actor: i16, hit: ZombieThump, index: i16, tile: &nec_world::DoorTile, single: bool,
    ) {
        use nec_game::object_state;
        let (at, zombie) = (hit.at, hit.zombie);
        let state = self.door_state(at, index, tile);
        if state.0 || self.aperture_is_barricaded(at, tile.north) {
            return;
        }
        let Some(loss) = self.zombies.door_thump_damage(zombie, self.sandbox.strength, || {
            1 + self.bite_rng.below(4) as u8
        }) else { return };
        if loss > 0 {
            self.finish_exertion();
            let previous_health = object_state::door_health_of(self.inventory.store(), at, index)
                .unwrap_or(tile.health);
            let health = previous_health.saturating_sub(loss);
            if health <= 0 {
                if !self.destroy_damaged_door(actor, at, index, tile, state.3, |game| {
                    game.sync_damaged_door(-1, at, index, state, health);
                }) {
                    return;
                }
                let name = format!("{}Break", self.authored_door_sound(tile.closed_sprite));
                self.emit_structure_audio(at, &name);
                self.emit_zombie_door_noise(zombie, at);
            } else {
                // A later record in a batch can hit this same door. Keep
                // batches and destruction synchronous, but let movement
                // pass a single health save. Publish nothing on failure.
                let sheet = object_state::door_flags(self.inventory.store(), at, index);
                let write = object_state::door_with_sheet(at, index, state, Some(health), sheet);
                if single {
                    match self.inventory.store_mut().queue_refresh(vec![write.clone()]) {
                        Ok(Some(receipt)) => {
                            self.topology.saving_door = Some(SavingDoor { at, index, state, previous_health });
                            self.after_commit(receipt, move |game, result| {
                                game.topology.saving_door = None;
                                if let Err(error) = result {
                                    eprintln!("saving zombie door damage: {error}");
                                    return;
                                }
                                game.sync_damaged_door(-1, at, index, state, health);
                                game.emit_zombie_door_noise(zombie, at);
                                game.publish_thump(hit);
                            });
                            return;
                        }
                        Ok(None) => {}
                        Err(error) => {
                            eprintln!("queueing zombie door damage: {error}");
                            return;
                        }
                    }
                }
                if self.inventory.store_mut().commit(&[write]).is_err() {
                    return;
                }
                self.sync_damaged_door(-1, at, index, state, health);
            }
        }
        // A lone zombie still produces the door shake and world sound.
        self.emit_zombie_door_noise(zombie, at);
        self.publish_thump(hit);
    }

    fn damage_topology_from_zombie(&mut self, at: At, index: i32) -> bool {
        if self.dynamic_object(at, index).is_some_and(|(_, row)| {
            matches!(row.form, Form::Grave(_) | Form::CraftBench { thumpable: false, .. } | Form::Outdoor { thumpable: false, .. })
                || matches!(&row.form, Form::LandTrap(trap) if !trap.blocks_square())
        }) {
            return false;
        }
        self.apply_topology_damage(at, index, 8, DamageSource::Zombie)
    }

    pub(super) fn animal_topology_allows_standing(&self, at: At) -> bool {
        self.topology.squares.get(&at).is_none_or(|rows| {
            rows.iter().all(|row| {
                matches!(
                    row.form,
                    Form::Grave(_) | Form::Outdoor { can_pass_through: true, blocks_placement: false, .. } | Form::Thumpable {
                        container: false,
                        ..
                    }
                ) || matches!(&row.form, Form::LandTrap(trap) if !trap.blocks_square())
            })
        })
    }

    pub(super) fn animal_topology_obstacle(&self, from: At, to: At) -> Option<(At, i32)> {
        if from.2 != to.2 || from.0.abs_diff(to.0) + from.1.abs_diff(to.1) != 1 {
            return None;
        }
        let at = (from.0.max(to.0), from.1.max(to.1), to.2);
        let north_edge = from.1 != to.1;
        let site = self.site(at)?;
        let index = self.topology.squares.get(&at)?.iter().position(|row| {
            matches!(
                row.form,
                Form::Outdoor { north, hoppable: true, .. } | Form::Thumpable { north, frame: false, open: false, container: false, .. }
                    if north == north_edge
            )
        })?;
        Some((at, site.dynamic_index(index) as i32))
    }

    pub(super) fn animal_thump_topology(
        &mut self,
        animal: i16,
        from: At,
        to: At,
        loss: i32,
    ) -> bool {
        let Some((at, index)) = self.animal_topology_obstacle(from, to) else {
            return false;
        };
        if self.services.protected_container(&ContainerId::Floor {
            x: at.0,
            y: at.1,
            z: at.2 as i8,
            squares: Vec::new(),
        }) {
            return false;
        }
        self.apply_topology_damage(at, index, loss, DamageSource::Animal(animal))
    }

    pub(super) fn damage_topology(&mut self, at: At, index: i32, loss: i32) -> bool {
        self.apply_topology_damage(at, index, loss, DamageSource::Other)
    }

    pub(super) fn hit_built_structure(
        &mut self,
        actor: i16,
        weapon: i32,
        at: At,
        index: i32,
        contacts: usize,
    ) -> bool {
        let Some((_, object)) = self.dynamic_object(at, index) else {
            if let Ok(index) = i16::try_from(index) {
                match self.inventory.object_class_at(at.0, at.1, at.2, index) {
                    Some(nec_world::ObjectClass::Window(tile)) => {
                        self.hit_authored_window(actor, weapon, at, index, tile, contacts);
                        return true;
                    }
                    Some(nec_world::ObjectClass::Door(tile)) => {
                        self.hit_authored_door(actor, weapon, at, index, tile, contacts);
                        return true;
                    }
                    _ => {}
                }
            }
            return false;
        };
        if object.name == "Wooden_Windows" {
            let Ok(index) = i16::try_from(index) else { return false };
            let Some((_, tile)) = self.built_glass(at, index) else { return false };
            self.hit_authored_window(actor, weapon, at, index, tile, contacts);
            return true;
        }
        let direct_barricade = matches!(object.form, Form::Barricade { .. });
        let aperture = match object.form {
            Form::Thumpable { door: true, north, open, .. } => Some((north, open)),
            // Stock thumpable windows route melee to their barricades only.
            Form::Thumpable { north, .. } if object.is_built_window_frame() => {
                Some((north, true))
            }
            Form::Barricade { .. } | Form::Thumpable { container: true, .. } => None,
            _ => return false,
        };
        let id = object.id;
        let Some(site) = self.site(at) else { return true };
        let Some(loss) = self.player_weapon_door_damage(actor, weapon) else { return true };
        for _ in 0..contacts {
            let Some(local) = self.object_rows(at).iter().position(|row| row.id == id) else {
                break;
            };
            let object_index = site.dynamic_index(local) as i32;
            let (square, candidate, barricade_hit) = match aperture {
                Some((north, barricade_only)) => match self.barricade_for_weapon_contact(actor, at, north) {
                    Some((square, barricade)) => (square, barricade, true),
                    None if barricade_only => break,
                    None => (at, object_index, false),
                },
                None => (at, object_index, direct_barricade),
            };
            let damaged = if barricade_hit {
                self.hit_barricade(actor, square, candidate, loss.saturating_mul(5))
            } else {
                loss > 0 && self.house_interaction_allowed(actor, square.0, square.1)
                    && self.damage_topology(square, candidate, loss)
            };
            if !damaged {
                break;
            }
        }
        true
    }

    fn hit_authored_door(
        &mut self,
        actor: i16,
        weapon: i32,
        at: At,
        index: i16,
        tile: nec_world::DoorTile,
        contacts: usize,
    ) {
        use nec_game::object_state;

        let Some(loss) = self.player_weapon_door_damage(actor, weapon) else { return };
        let strength = self.bodies.get(&actor).map_or(5, |body| {
            nec_proto::health::perk_level(body.condition.strength_xp, true)
        });
        let multiplier = [0.5, 0.63, 0.76, 0.89, 1.02, 1.0, 1.15, 1.27, 1.3, 1.45, 1.7][usize::from(strength)];
        let state = self.door_state(at, index, &tile);
        let (open, _, _, key) = state;
        let initial = object_state::door_health_of(self.inventory.store(), at, index).unwrap_or(tile.health);
        let mut health = initial;
        let mut door_hits = 0;
        for _ in 0..contacts {
            if let Some((square, barricade)) = self.barricade_for_weapon_contact(actor, at, tile.north) {
                if !self.hit_barricade(actor, square, barricade, loss.saturating_mul(5)) {
                    break;
                }
            } else if open || loss == 0 {
                break;
            } else {
                door_hits += 1;
                health = health.saturating_sub((loss as f32 * 2.0 * multiplier) as i32);
                if self.bite_rng.below(10) == 0 {
                    health = health.saturating_sub((loss as f32 * 6.0 * multiplier) as i32);
                }
                if health <= 0 {
                    let removed = self.destroy_damaged_door(actor, at, index, &tile, key, |game| {
                        game.sync_damaged_door(actor, at, index, state, health);
                    });
                    if removed {
                        self.spend_authored_door_endurance(actor, door_hits);
                        self.emit_authored_door_impacts(actor, weapon, at, tile.closed_sprite, door_hits);
                        // IsoDoor.destroy(owner) adds its own world sound in
                        // addition to the contact that removed the door.
                        self.emit_structure_impact_noise(actor, at);
                        if !self.player_invisible(actor) {
                            let name = format!("{}Break", self.authored_door_sound(tile.closed_sprite));
                            self.emit_structure_audio(at, &name);
                        }
                    }
                    return;
                }
            }
        }
        if health != initial
            && object_state::set_door_status(self.inventory.store_mut(), at, index, state, Some(health)).is_ok()
        {
            self.spend_authored_door_endurance(actor, door_hits);
            self.emit_authored_door_impacts(actor, weapon, at, tile.closed_sprite, door_hits);
            self.sync_damaged_door(actor, at, index, state, health);
        }
    }

    fn sync_damaged_door(
        &mut self, actor: i16, at: At, index: i16, state: (bool, bool, bool, i32), health: i32,
    ) {
        use nec_proto::inventory::DoorSync;
        let (open, locked, locked_by_key, _) = state;
        let (x, y, z) = at;
        let body = DoorSync {
            open, locked, locked_by_key, health, last_player: actor,
            was_trying_toggle_locked: false, was_trying_toggle_barricaded: false, has_parts: false,
        };
        let packet = SyncIsoObject {
            class_id: nec_proto::map_object::CLASS_DOOR,
            x, y, z, index: index as i8, exist: 1, state: 0, body: body.encode(),
        };
        self.announce_m8_square(at, PacketType::SyncIsoObject, packet.encode());
    }

    fn destroy_damaged_door(
        &mut self, actor: i16, at: At, index: i16, tile: &nec_world::DoorTile, key: i32,
        publish_damage: impl FnOnce(&mut Self),
    ) -> bool {
        if tile.kind == nec_world::DoorKind::Garage {
            let target = timed_action::ObjectRef { x: at.0, y: at.1, z: at.2 as i8, index };
            let parts = self.garage_door_parts(target, tile);
            self.remove_authored_door_panels(actor, parts.into_iter()
                .map(|(part, _)| (part, Vec::new()))
                .chain(std::iter::once((target, Vec::new()))), publish_damage).is_ok()
        } else if tile.kind == nec_world::DoorKind::Double {
            let target = timed_action::ObjectRef { x: at.0, y: at.1, z: at.2 as i8, index };
            let attached = self.attached_double_door_panel(target, tile);
            let mut panels = Vec::new();
            if let Some((panel, door)) = attached {
                let square = (panel.x, panel.y, i32::from(panel.z));
                let key = self.door_state(square, panel.index, &door).3;
                panels.push((panel, self.authored_door_salvage(key, door.closed_sprite)));
            }
            panels.push((target, self.authored_door_salvage(key, tile.closed_sprite)));
            self.remove_authored_door_panels(actor, panels, publish_damage).is_ok()
        } else {
            self.break_authored_door(at, index, key, tile.closed_sprite, publish_damage)
        }
    }

    fn authored_door_sound(&self, sprite: i32) -> &str {
        self.map.as_ref().map_or("WoodDoor", |map| map.tiles().door_sound(sprite))
    }

    fn emit_authored_door_impacts(&mut self, actor: i16, weapon: i32, at: At, sprite: i32, count: usize) {
        let material = door_impact_material(self.authored_door_sound(sprite));
        let sound = self.player_weapon_door_hit_sound(actor, weapon);
        for _ in 0..count {
            if let Some(sound) = sound.as_deref() {
                self.emit_character_melee_audio(actor, sound, material);
            }
            self.emit_structure_impact_noise(actor, at);
        }
    }

    fn break_authored_door(
        &mut self, at: At, index: i16, key: i32, sprite: i32, publish_damage: impl FnOnce(&mut Self),
    ) -> bool {
        let Some(site) = self.site(at) else { return false };
        let authored = site.legacy_object_index(index as usize);
        let mut drops = self.authored_door_salvage(key, sprite);
        if nec_game::object_state::door_sheet(self.inventory.store(), at, index) & 1 != 0 {
            let Some(reg) = self.inventory.catalog().lookup("Base.Sheet") else { return false };
            let id = self.inventory.allocate_container_id();
            let Some(sheet) = self.inventory.build_item(reg, id) else { return false };
            drops.push(sheet);
        }
        if let Ok(first_drop) = self.commit_authored_object_removal(at, index, authored, &drops, Vec::new(), None) {
            // IsoDoor.Damage syncs even the final signed HP before removal.
            // Only publish once the complete removal and drops succeeded.
            publish_damage(self);
            self.tell_topology_removed(at, index as usize);
            self.tell_topology_drops(at, first_drop, drops);
            for (owner, reply) in self.transactions.object_removed(at, index as usize) {
                self.push(Target::Player(owner as i16), PacketType::ItemTransaction, reply.encode());
            }
            return true;
        }
        false
    }

    fn authored_door_salvage(&mut self, key: i32, sprite: i32) -> Vec<ItemRecord> {
        let materials = self.map.as_ref().map_or(&[][..], |map| map.tiles().door_materials(sprite));
        let mut salvage = Vec::new();
        let has_material = |name| materials.iter().any(|material| material == name);
        if materials.is_empty() {
            salvage.push(("Base.Plank", self.bite_rng.below(2) + 1));
        } else {
            if has_material("Wood") {
                salvage.push(("Base.UnusableWood", 1 + u32::from(self.bite_rng.below(5) == 0)));
            }
            for (material, item, chance) in [
                ("MetalBars", "Base.MetalBar", 2),
                ("MetalPlates", "Base.SheetMetal", 2),
                ("MetalPipe", "Base.MetalPipe", 2),
                ("MetalWire", "Base.Wire", 3),
                ("Nails", "Base.Nails", 2),
                ("Screws", "Base.Screws", 2),
            ] {
                if has_material(material) && self.bite_rng.below(chance) == 0 {
                    salvage.push((item, 1));
                }
            }
        }
        let hinges = self.bite_rng.below(3);
        salvage.extend([("Base.Doorknob", 1), ("Base.Hinge", hinges)]);
        let mut drops = Vec::new();
        for (name, count) in salvage {
            let Some(registry) = self.inventory.catalog().lookup(name) else { continue };
            for _ in 0..count {
                let id = self.inventory.allocate_container_id();
                if let Some(item) = self.inventory.build_item(registry, id) {
                    let item = if name == "Base.Doorknob" && key >= 0 {
                        item.with_base_key_id(key).unwrap_or(item)
                    } else {
                        item
                    };
                    drops.push(item);
                }
            }
        }
        drops
    }

    // Built glass moves in the object list when a preceding object is removed.
    // Key it by the durable topology ID, never by its transient packet slot.
    fn glass_key(id: i32) -> Key {
        Key::Meta(format!("built-glass:{id}"))
    }

    pub(super) fn built_glass_state(&self, id: i32) -> WindowSync {
        self.inventory.store().get(&Self::glass_key(id)).and_then(|b| WindowSync::parse(&b))
            .unwrap_or(WindowSync {
                open: false, destroyed: false, locked: false, perma_locked: false,
                glass_removed: false, health: nec_game::map_objects::WINDOW_HEALTH,
            })
    }

    pub(super) fn built_glass(&self, at: At, index: i16) -> Option<(i32, nec_world::WindowTile)> {
        let (_, row) = self.dynamic_object(at, i32::from(index))?;
        if row.name != "Wooden_Windows" { return None; }
        let nec_world::ObjectClass::Window(tile) = self.map.as_ref()?.tiles().class_of(row.sprite)? else { return None };
        Some((row.id, tile.clone()))
    }

    pub(super) fn glass_write(&self, at: At, index: i16, state: &WindowSync) -> StoreWrite {
        if let Some((id, _)) = self.built_glass(at, index) {
            StoreWrite::put(Self::glass_key(id), state.encode())
        } else {
            nec_game::object_state::window_sync_write(at, index, state)
        }
    }

    fn glass_tile(&self, at: At, index: i16) -> Option<nec_world::WindowTile> {
        if let Some(nec_world::ObjectClass::Window(tile)) = self.inventory.object_class_at(at.0, at.1, at.2, index) {
            return Some(tile);
        }
        self.built_glass(at, index).map(|(_, tile)| tile)
    }

    fn hit_authored_window(
        &mut self,
        actor: i16,
        weapon: i32,
        at: At,
        index: i16,
        tile: nec_world::WindowTile,
        contacts: usize,
    ) {
        let Some(loss) = self.player_weapon_door_damage(actor, weapon) else { return };
        let loss = loss.saturating_mul(5);
        let mut window = self.authored_window_state(at, index, tile.perma_locked);
        let original = window.clone();
        let invincible = self.authored_window_invincible(at, index, tile.north);
        let pierces = self.player_weapon_pierces_transparent_wall(actor, weapon);
        for _ in 0..contacts {
            let [near, far] = self.barricades_for_weapon_contact(actor, at, tile.north)
                .map(|barricade| barricade.filter(|&(square, index)| {
                    !pierces || self.barricade_blocks_vision(square, index)
                }));
            let exposed = window.open || window.destroyed;
            if let Some((square, barricade)) = near.or_else(|| exposed.then_some(far).flatten()) {
                if !self.hit_barricade(actor, square, barricade, loss) {
                    break;
                }
            } else if loss == 0 || exposed || invincible || matches!(weapon, -1 | 0) {
                break;
            } else {
                window.health = window.health.saturating_sub(loss).max(0);
                window.destroyed = window.health == 0;
            }
        }
        if window != original && self.commit_window_with_debris(
            actor, at, tile.north, window.destroyed && !original.destroyed,
            vec![self.glass_write(at, index, &window)],
        ).is_ok()
        {
            let (x, y, z) = at;
            let packet = SyncIsoObject {
                class_id: nec_proto::map_object::CLASS_WINDOW,
                x, y, z, index: index as i8, exist: 1, state: 0, body: window.encode(),
            };
            self.announce_m8_square(at, PacketType::SyncIsoObject, packet.encode());
        }
    }

    pub(super) fn authored_window_state(&self, at: At, index: i16, perma_locked: bool) -> WindowSync {
        if let Some((id, _)) = self.built_glass(at, index) {
            return self.built_glass_state(id);
        }
        nec_game::object_state::window_sync_of(self.inventory.store(), at, index)
            .unwrap_or(WindowSync {
                open: false, destroyed: false, locked: false, perma_locked,
                glass_removed: false, health: nec_game::map_objects::WINDOW_HEALTH,
            })
    }

    pub(super) fn authored_window_invincible(&self, at: At, index: i16, north: bool) -> bool {
        self.map.as_ref().zip(self.site(at)).is_some_and(|(map, site)| {
            let tiles = map.tiles();
            site.sprites.iter().enumerate().any(|(i, &sprite)| {
                tiles.makes_window_invincible(sprite) &&
                    (i == index as usize || tiles.vision(sprite).cuts[usize::from(!north)])
            })
        })
    }

    pub fn on_smash_window(&mut self, actor: i16, payload: &[u8]) {
        let [1, i0, i1, x0, x1, x2, x3, y0, y1, y2, y3, z, action] = *payload else { return };
        let index = i16::from_be_bytes([i0, i1]);
        let at = (i32::from_be_bytes([x0, x1, x2, x3]), i32::from_be_bytes([y0, y1, y2, y3]), i32::from(z as i8));
        let action = match action {
            0 => WindowAction::Smash,
            1 => WindowAction::RemoveGlass,
            _ => return,
        };
        let _ = self.apply_window_action(actor, at, index, action, false);
    }

    pub(super) fn prepare_window_action(
        &self,
        actor: i16,
        object: timed_action::ObjectRef,
        action: WindowAction,
    ) -> Result<WindowJob, &'static str> {
        let at = (object.x, object.y, i32::from(object.z));
        let site = self.site(at).ok_or("missing window square")?;
        self.window_action_state(actor, at, object.index, action)?
            .ok_or("window action is already complete")?;
        let built_id = self.built_glass(at, object.index).map(|(id, _)| id);
        Ok(WindowJob { at, authored_index: site.legacy_object_index(object.index as usize), built_id, action })
    }

    pub(super) fn complete_window_action(&mut self, actor: i16, job: WindowJob) -> Result<(), Reject> {
        let index = self.site(job.at)
            .and_then(|site| match job.built_id {
                Some(id) => self.object_rows(job.at).iter().position(|row| row.id == id)
                    .map(|local| site.dynamic_index(local)),
                None => site.live_object_index(job.authored_index),
            })
            .and_then(|index| i16::try_from(index).ok())
            .ok_or(Reject::Unsupported("window is missing"))?;
        self.apply_window_action(actor, job.at, index, job.action, true)
    }

    fn window_action_state(
        &self,
        actor: i16,
        at: At,
        index: i16,
        action: WindowAction,
    ) -> Result<Option<WindowSync>, &'static str> {
        if self.dead.contains(&actor)
            || !self.near_site(actor, at, 2.75)
            || !self.house_interaction_allowed(actor, at.0, at.1)
        {
            return Err("window is out of reach or protected");
        }
        let Some(tile) = self.glass_tile(at, index) else {
            return Err("the object is not a window");
        };
        let [near, _] = self.barricades_for_weapon_contact(actor, at, tile.north);
        if near.is_some() {
            return Err("the window is barricaded");
        }
        let mut window = self.authored_window_state(at, index, tile.perma_locked);
        match action {
            WindowAction::Smash if window.destroyed => return Ok(None),
            WindowAction::Smash if !window.open && !self.authored_window_invincible(at, index, tile.north) => {
                window.health = 0;
                window.destroyed = true;
            }
            WindowAction::RemoveGlass if window.glass_removed => return Ok(None),
            WindowAction::RemoveGlass if window.destroyed => window.glass_removed = true,
            _ => return Err("window state does not allow this action"),
        }
        Ok(Some(window))
    }

    fn apply_window_action(
        &mut self,
        actor: i16,
        at: At,
        index: i16,
        action: WindowAction,
        timed: bool,
    ) -> Result<(), Reject> {
        let Some(window) = self.window_action_state(actor, at, index, action).map_err(Reject::Unsupported)? else {
            return Ok(());
        };
        let mut writes = vec![self.glass_write(at, index, &window)];
        let mut injury = None;
        if timed && action == WindowAction::Smash {
            let (primary, secondary) = self.hands.get(&actor).copied().unwrap_or((-1, -1));
            let armed = [primary, secondary].into_iter()
                .any(|id| id > 0 && self.player_weapon(actor, id).is_some());
            if !armed {
                if let Some(mut body) = self.bodies.get(&actor).cloned() {
                    let mut rng = self.bite_rng.clone();
                    super::health::window_glass_wound(&mut body, self.sandbox.injury_severity, &mut rng);
                    let write = self.profile_write(actor, &body)
                        .ok_or(Reject::Unsupported("missing player profile"))?;
                    writes.push(write);
                    injury = Some((body, rng));
                }
            }
        }
        let Some(tile) = self.glass_tile(at, index) else {
            return Err(Reject::Unsupported("the object is not a window"));
        };
        self.commit_window_with_debris(actor, at, tile.north, action == WindowAction::Smash, writes)?;
        if let Some((body, rng)) = injury {
            let dead = body.overall() <= 0.0;
            self.bodies.insert(actor, body);
            self.bite_rng = rng;
            self.sync_injury(actor);
            if dead {
                self.kill_player_by(actor, (-1, 0), 0.0);
            }
        }
        let mut payload = vec![1];
        put_i16(&mut payload, index);
        put_i32(&mut payload, at.0);
        put_i32(&mut payload, at.1);
        payload.extend([at.2 as i8 as u8, action as u8]);
        self.announce_m8_square(at, PacketType::SmashWindow, payload);
        Ok(())
    }

    fn commit_window_with_debris(
        &mut self,
        actor: i16,
        at: At,
        north: bool,
        shattered: bool,
        mut writes: Vec<StoreWrite>,
    ) -> Result<(), Reject> {
        let alarm = shattered.then(|| self.stage_window_alarm(at, north, &mut writes)).flatten();
        let debris = shattered.then(|| self.window_debris(actor, at, north)).flatten();
        if let Some((square, glass)) = debris {
            let mut rows = self.objects_on_site(square);
            rows.push(glass);
            self.commit_topology(square, rows, &[], writes).map_err(Reject::Unsupported)?;
            self.publish_broken_glass(square);
        } else {
            self.inventory.store_mut().commit(&writes)
                .map_err(|error| Reject::Storage(error.to_string()))?;
        }
        if shattered {
            self.editor_alarm_consumed(at);
            self.editor_alarm_consumed((at.0 - i32::from(!north), at.1 - i32::from(north), at.2));
        }
        if let Some(center) = alarm {
            self.start_armed_building_alarm(center);
        }
        Ok(())
    }

    fn window_debris(&self, actor: i16, at: At, north: bool) -> Option<(At, Object)> {
        let &(px, py, _) = self.positions.get(&actor)?;
        let (x, y, z) = at;
        let square = if north && py >= y as f32 {
            (x, y - 1, z)
        } else if !north && px >= x as f32 {
            (x - 1, y, z)
        } else {
            at
        };
        Some((square, self.broken_glass_at(square)?))
    }

    // Both stock cleanup actions change attachments without removing the host.
    pub(super) fn stage_surface_cleanup(
        &self,
        at: At,
        mark: SurfaceMark,
        writes: &mut Vec<StoreWrite>,
    ) -> Result<Vec<Vec<u8>>, Reject> {
        let map = self.map.as_ref().ok_or(Reject::NotInSource)?;
        let sq = self.site(at).ok_or(Reject::NotInSource)?;
        let tiles = map.tiles();
        let layers = || sq.floor_overlays.iter().chain(&sq.object_attachments);
        let changed: BTreeSet<_> = layers()
            .filter(|(_, ids)| ids.iter().any(|&id| mark.matches(tiles, id)))
            .map(|(index, _)| *index)
            .collect();
        if changed.is_empty() {
            return Ok(Vec::new());
        }
        let overlays = self.tile_overlays.for_square(tiles, &sq, at.0, at.1);
        let mut packets = Vec::new();
        for index in changed {
            let sprite = *sq.sprites.get(index).ok_or(Reject::NotInSource)?;
            let mut ids: Vec<_> = overlays.iter().filter(|(i, _)| *i == index)
                .map(|(_, id)| *id).collect();
            for (_, list) in layers().filter(|(i, _)| *i == index) {
                ids.extend(list.iter().copied().filter(|&id| !mark.matches(tiles, id)));
            }
            let mut body = Vec::new();
            put_i32(&mut body, sprite);
            put_utf(&mut body, ""); // Map-authored sprites resolve by ID on the client.
            for v in [at.0, at.1, at.2, index as i32] {
                put_i32(&mut body, v);
            }
            body.push(u8::try_from(ids.len()).map_err(|_| Reject::Unsupported("too many attachments"))?);
            for id in ids {
                put_i32(&mut body, id);
            }
            packets.push(body);
        }
        let prefix = match mark {
            SurfaceMark::Grime => CLEANED_GRIME,
            SurfaceMark::Graffiti => CLEANED_GRAFFITI,
        };
        let key = Key::Meta(format!("{prefix}{},{},{}", at.0, at.1, at.2));
        writes.push(StoreWrite::put(key, serde_json::to_vec(&at).expect("integer coordinates")));
        Ok(packets)
    }

    pub(super) fn publish_surface_cleanup(&mut self, at: At, mark: SurfaceMark, packets: Vec<Vec<u8>>) {
        if packets.is_empty() {
            return;
        }
        if let Some(map) = &self.map {
            map.clean_surface(at, mark);
        }
        for body in packets {
            self.announce_m8_square(at, PacketType::UpdateItemSprite, body);
        }
    }

    pub(crate) fn on_add_broken_glass(&mut self, actor: i16, payload: &[u8]) {
        let mut r = nec_proto::Reader::new(payload);
        let (Ok(x), Ok(y), Ok(z)) = (r.i32(), r.i32(), r.u8()) else { return };
        let square = (x, y, i32::from(z as i8));
        if r.finish().is_err() || self.dead.contains(&actor) || !self.near_site(actor, square, 4.0) {
            return;
        }
        // A receiving client may echo AddBrokenGlass. Only publish a new fixture.
        let Some(glass) = self.broken_glass_at(square) else { return };
        let mut rows = self.objects_on_site(square);
        rows.push(glass);
        if self.commit_topology(square, rows, &[], Vec::new()).is_ok() {
            self.publish_broken_glass(square);
        }
    }

    pub(super) fn publish_broken_glass(&mut self, square: At) {
        let mut body = Vec::new();
        put_i32(&mut body, square.0);
        put_i32(&mut body, square.1);
        body.push(square.2 as i8 as u8);
        self.announce_m8_square(square, PacketType::AddBrokenGlass, body);
    }

    pub(super) fn broken_glass_at(&self, square: At) -> Option<Object> {
        self.broken_glass_with_id(square, self.next_object_id()?)
    }

    fn broken_glass_with_id(&self, square: At, id: i32) -> Option<Object> {
        let site = self.site(square)?;
        let tiles = self.map.as_ref()?.tiles();
        let rows = self.object_rows(square);
        if !tiles.supports_standing(&site.sprites)
            || site.sprites.iter().any(|&sprite| tiles.blocks_foot_traffic(sprite))
            || rows.len() >= MAX_DYNAMIC_OBJECTS
            || rows.iter().any(|row| matches!(row.form, Form::Fixture { class: CLASS_BROKEN_GLASS, .. }))
        {
            return None;
        }
        let sprite = tiles.sprite_id(&format!("brokenglass_1_{}", id.rem_euclid(4)))?;
        Some(Object {
            id, name: "IsoBrokenGlass".into(), sprite, health: 1, max_health: 1,
            form: Form::Fixture { class: CLASS_BROKEN_GLASS, special: true, header: 0, body: Vec::new() },
        })
    }

    fn apply_topology_damage(
        &mut self,
        at: At,
        index: i32,
        loss: i32,
        source: DamageSource,
    ) -> bool {
        let Some((local, row)) = self.dynamic_object(at, index) else {
            return false;
        };
        if matches!(row.form, Form::Fixture { .. }) {
            return false;
        }
        if let Form::DryingRack { origin, master_id, .. } = row.form {
            if row.health.saturating_sub(loss) <= 0 {
                return self.destroy_drying_footprint(origin, master_id).is_ok();
            }
        }
        if let Form::CraftBench { footprint: Some(group), .. } = &row.form {
            if row.health.saturating_sub(loss) <= 0 {
                let group = group.clone();
                return self.remove_bench_footprint(&group, Vec::new()).is_ok();
            }
        }
        let mut rows = self.objects_on_site(at);
        let row = &mut rows[local];
        let mut refresh_sprite = false;
        let destroyed = if let Form::Barricade { planks, metal_health, metal_bar_health, .. } = &mut row.form {
            let sheet = *metal_health;
            let count = planks.iter().filter(|&&hp| hp > 0).count();
            let part = if *metal_health > 0 {
                Some(&mut *metal_health)
            } else if *metal_bar_health > 0 {
                Some(metal_bar_health)
            } else {
                planks.iter_mut().rfind(|hp| **hp > 0)
            };
            if let Some(hp) = part {
                *hp = i32::from(*hp).saturating_sub(loss.max(0)).max(0) as i16;
            }
            // IsoBarricade.Thump sends STATE only for these surviving visual changes.
            refresh_sprite = matches!(source, DamageSource::Zombie)
                && (count != planks.iter().filter(|&&hp| hp > 0).count()
                    || (sheet > 2500 && *metal_health < 2500));
            self.refresh_barricade(row);
            row.health <= 0
        } else {
            row.health = row.health.saturating_sub(loss);
            row.health <= 0
        };
        let barricade_sync = barricades::damage_sync(at, index, &row.form);
        let sprite_update = (refresh_sprite && !destroyed).then(|| row.clone());
        let drops = if destroyed {
            let removed = rows.remove(local);
            let Ok(drops) = self.destruction_drops(&removed) else {
                return false;
            };
            drops
        } else {
            Vec::new()
        };
        let Ok(first_drop) = self.commit_topology_with_drops(at, rows, &drops, Vec::new(), Vec::new()) else {
            return false;
        };
        if let DamageSource::Animal(animal) = source {
            let mut body = animal.to_be_bytes().to_vec();
            for coordinate in [at.0, at.1, at.2] {
                body.extend((coordinate as f32).to_be_bytes());
            }
            put_i32(&mut body, index);
            self.announce_m8_square(at, PacketType::AnimalHitThumpable, body);
        }
        let is_barricade = barricade_sync.is_some();
        if let Some(payload) = barricade_sync {
            self.announce_m8_square(at, PacketType::SyncIsoObject, payload);
        }
        if destroyed {
            self.tell_topology_removed(at, index as usize);
            self.tell_topology_drops(at, first_drop, drops);
        } else if let Some(row) = sprite_update {
            self.tell_barricade_state(at, index as usize, &row);
        } else if !is_barricade {
            self.tell_thumpable_state(at, index as i16, -1);
        }
        true
    }
}

pub(super) fn position_square([x, y, z]: [f32; 3]) -> Option<At> {
    if ![x, y, z]
        .iter()
        .all(|number| number.is_finite() && number.abs() < 100_000.0)
        || !(-32.0..32.0).contains(&z)
    {
        return None;
    }
    Some((x.floor() as i32, y.floor() as i32, z.floor() as i32))
}

#[derive(Clone, Debug, PartialEq)]
enum Edit {
    ToggleDoor,
    Repair,
    Dismantle,
    ScrapWoodenCrate,
    ScrapWoodenStructure,
    ScrapWoodenDoor,
    ScrapFloor,
    PickupGlass,
    Sledgehammer,
    Unbarricade { aperture: nec_proto::timed_action::ObjectRef },
    Padlock {
        keyless: bool,
        lock: bool,
        code: i32,
        item: Option<(ContainerId, i32)>,
    },
}

#[derive(Clone, Debug, PartialEq)]
pub(super) struct EditJob {
    at: At,
    index: i16,
    durable: i32,
    edit: Edit,
    pub duration: i64,
}

impl Topology {
    pub(super) fn container_allowed(
        &self,
        container: &ContainerId,
        map: Option<&nec_world::WorldMap>,
    ) -> bool {
        let ContainerId::ObjectContainer { x, y, z, index, .. } = container else {
            return true;
        };
        let Some(rows) = self.squares.get(&(*x, *y, i32::from(*z))) else {
            return true;
        };
        let offset = (|| {
            let terrain = map?.chunk(x.div_euclid(8), y.div_euclid(8))?;
            let square = terrain.squares.iter().find(|square| {
                (i32::from(square.x), i32::from(square.y), square.z)
                    == (x.rem_euclid(8), y.rem_euclid(8), i32::from(*z))
            })?;
            square.dynamic_slot(usize::try_from(*index).ok()?)
        })();
        offset
            .and_then(|offset| rows.get(offset))
            .is_none_or(|row| {
                !matches!(
                    row.form,
                    Form::Thumpable {
                        container: true,
                        padlocked: true,
                        ..
                    } | Form::Thumpable {
                        container: true,
                        lock_code: 1..,
                        ..
                    }
                )
            })
    }
}

impl Game {
    pub(super) fn is_build_edit(&self, request: &TimedRequest) -> bool {
        matches!(request.kind.as_str(), "ISDestroyStuffAction" | "ISUnbarricadeAction" | "ISPickupBrokenGlass")
            || matches!(
                request.kind.as_str(),
                "ISOpenCloseDoor"
                    | "ISDismantleAction"
                    | "ISPadlockAction"
                    | "ISPadlockByCodeAction"
            ) && self.targets_built_object(request)
            || request.kind == "ISMoveablesAction" && (self.targets_built_object(request) || self.scrap_floor_target(request).is_some())
                && timed_action::arguments(&request.arguments).is_ok_and(|args| {
                    matches!(Argument::named(&args, "mode"), Some(Argument::Text(mode))
                        if mode == "scrap" || (mode == "repair" && self.targets_built_object(request)))
                })
    }

    fn targets_built_object(&self, request: &TimedRequest) -> bool {
        request.object.is_some_and(|object| {
            self.dynamic_object(
                (object.x, object.y, i32::from(object.z)),
                i32::from(object.index),
            )
            .is_some()
        })
    }

    pub(super) fn prepare_build_edit(
        &mut self,
        actor: i16,
        request: &TimedRequest,
    ) -> Result<EditJob, &'static str> {
        if request.kind == "ISDestroyStuffAction" {
            return self.prepare_sledgehammer(actor, request);
        }
        if request.kind == "ISUnbarricadeAction" {
            return self.prepare_unbarricade(actor, request);
        }
        if let Some(job) = self.scrap_floor_target(request) {
            let job = EditJob { duration: (1000 - 30 * i64::from(self.build_skill(actor))) * timed_action::DURATION_UNIT_MS, ..job };
            self.check_build_edit(actor, &job)?;
            return Ok(job);
        }
        let object = request.object.ok_or("construction object missing")?;
        let at = (object.x, object.y, i32::from(object.z));
        let (_, row) = self
            .dynamic_object(at, i32::from(object.index))
            .ok_or("construction object missing")?;
        let durable = row.id;
        let (edit, duration) = match request.kind.as_str() {
            "ISMoveablesAction" if timed_action::arguments(&request.arguments).is_ok_and(|args| {
                matches!(Argument::named(&args, "mode"), Some(Argument::Text(mode)) if mode == "repair")
            }) => (Edit::Repair, timed_action::DURATION_UNIT_MS),
            "ISMoveablesAction" if row.name == "Pottery_Wheel" => {
                let tiles = self.map.as_ref().ok_or("missing wheel tiles")?.tiles();
                // CustomTileProps.lua adds Wood + Nails to the east
                // extension only, after reading the binary tile definitions.
                if tiles.sprite_id("crafted_01_67") != Some(row.sprite) {
                    return Err("this wheel tile cannot be scrapped");
                }
                (Edit::ScrapWoodenStructure,
                    (1000 - 30 * i64::from(self.build_skill(actor))) * timed_action::DURATION_UNIT_MS)
            }
            "ISOpenCloseDoor" => (Edit::ToggleDoor, 0),
            "ISMoveablesAction"
                if matches!(row.name.as_str(), "Wood_Crate_Lvl1" | "Wood_Crate_Lvl2" | "WoodenDoorLvl1" | "WoodenDoorLvl2" | "WoodenDoorLvl3")
                    || (self.topology.recipes.get(&row.name).is_some_and(|recipe| {
                        matches!(recipe.kind, Kind::Frame | Kind::Wall | Kind::Window)
                    }) && self.map.as_ref().is_some_and(|map| map.tiles().uses_wood_scrap(row.sprite))) =>
            {
                let units = 1000 - 30 * i64::from(self.build_skill(actor));
                let edit = match row.name.as_str() {
                    "Wood_Crate_Lvl1" | "Wood_Crate_Lvl2" => Edit::ScrapWoodenCrate,
                    "WoodenDoorLvl1" | "WoodenDoorLvl2" | "WoodenDoorLvl3" => Edit::ScrapWoodenDoor,
                    _ => Edit::ScrapWoodenStructure,
                };
                (edit, units * timed_action::DURATION_UNIT_MS)
            }
            "ISDismantleAction" | "ISMoveablesAction" => {
                let strength = self.bodies.get(&actor).map_or(5, |body| {
                    nec_proto::health::perk_level(body.condition.strength_xp, true)
                });
                (Edit::Dismantle, (200 - i64::from(strength) * 10) * timed_action::DURATION_UNIT_MS)
            }
            "ISPickupBrokenGlass" => (Edit::PickupGlass, 100 * timed_action::DURATION_UNIT_MS),
            "ISPadlockAction" | "ISPadlockByCodeAction" => {
                let args = nec_proto::timed_action::arguments(&request.arguments)
                    .map_err(|_| "invalid lock action")?;
                let named = |key| Argument::named(&args, key);
                let lock = named("lock")
                    .and_then(Argument::boolean)
                    .ok_or("lock direction missing")?;
                let keyless = request.kind == "ISPadlockByCodeAction";
                let code = if keyless {
                    named("code")
                        .and_then(Argument::number)
                        .filter(|code| code.fract() == 0.0 && (1.0..=9999.0).contains(code))
                        .ok_or("invalid lock code")? as i32
                } else {
                    0
                };
                let item = if let Some(Argument::Item(container, item)) = named("padlock") {
                    let mut container = container.clone();
                    self.resolve_container_player(actor, &mut container);
                    Some((container, *item))
                } else {
                    None
                };
                (
                    Edit::Padlock {
                        keyless,
                        lock,
                        code,
                        item,
                    },
                    400,
                )
            }
            _ => return Err("unsupported object edit"),
        };
        let job = EditJob {
            at,
            index: object.index,
            durable,
            edit,
            duration,
        };
        self.check_build_edit(actor, &job)?;
        Ok(job)
    }

    fn check_build_edit(&mut self, actor: i16, job: &EditJob) -> Result<(), &'static str> {
        let (at, index) = (job.at, job.index);
        if job.edit == Edit::Repair {
            return self.check_moveable_repair(actor, job);
        }
        // Only native scrap jobs use the moveable cursor. Recheck the
        // toggle and permission at completion, including after a role edit.
        let cursor = matches!(job.edit, Edit::ScrapFloor | Edit::ScrapWoodenCrate
            | Edit::ScrapWoodenStructure | Edit::ScrapWoodenDoor)
            && self.player_movables_cheat(actor);
        let reachable = if cursor {
            self.within_fixture_reach(actor, at, self.moveable_cursor_reach(actor))
        } else {
            self.near_site(actor, at, 2.1)
        };
        if self.dead.contains(&actor)
            || !reachable
            || !self.house_interaction_allowed(actor, at.0, at.1)
        {
            return Err("construction object is out of reach");
        }
        if job.edit == Edit::ScrapFloor {
            self.check_floor_scrap(job)?;
            return if cursor { Ok(()) } else { self.check_wood_tools(actor, false) };
        }
        let (_, row) = self
            .dynamic_object(at, i32::from(index))
            .filter(|(_, row)| row.id == job.durable)
            .ok_or("construction object changed")?;
        let form = row.form.clone();
        match &job.edit {
            Edit::ScrapWoodenCrate | Edit::ScrapWoodenStructure | Edit::ScrapWoodenDoor => {
                if matches!(form, Form::Thumpable { padlocked: true, .. } | Form::Thumpable { lock_code: 1.., .. }) {
                    return Err("construction object is locked");
                }
                // ISMoveableSpriteProps.canScrapObjectInternal checks the door
                // on this edge. Repeat at completion in case another builder
                // installed a door while the frame was being dismantled.
                if let Form::Thumpable { north, frame: true, .. } = form {
                    if self.object_rows(at).iter().any(|other| {
                        matches!(other.form, Form::Thumpable { north: edge, door: true, .. } if edge == north)
                    }) {
                        return Err("remove the door before disassembling its frame");
                    }
                }
                let crate_scrap = job.edit == Edit::ScrapWoodenCrate;
                if crate_scrap && !self.inventory.built_contents(job.durable).is_some_and(|contents| contents.items.is_empty()) {
                    return Err("empty the crate before disassembling it");
                }
                if job.edit == Edit::ScrapWoodenDoor && (!matches!(form, Form::Thumpable { door: true, .. })
                    || matches!(form, Form::Thumpable { north, .. } if self.aperture_is_barricaded(at, north))) {
                    return Err("door is unavailable or barricaded");
                }
                if !cursor {
                    self.check_wood_tools(actor, job.edit == Edit::ScrapWoodenDoor)?;
                }
            }
            Edit::PickupGlass if matches!(form, Form::Fixture { class: CLASS_BROKEN_GLASS, .. }) => {}
            Edit::ToggleDoor
                if matches!(
                    form,
                    Form::Thumpable {
                        door: true,
                        padlocked: false,
                        lock_code: 0,
                        ..
                    }
                ) =>
            {
                if matches!(form, Form::Thumpable { north, .. } if self.aperture_is_barricaded(at, north)) {
                    return Err("door is barricaded");
                }
            }
            Edit::Dismantle
                if !matches!(
                    form,
                    Form::Fixture { .. }
                        | Form::Campfire { .. }
                        | Form::DryingRack { .. }
                        | Form::Sheet { .. }
                        | Form::Generator(_)
                        | Form::Thumpable {
                            padlocked: true,
                            ..
                        }
                        | Form::Thumpable { lock_code: 1.., .. }
                ) =>
            {
                let container = ContainerId::PlayerInventory { player: actor };
                let items = self
                    .inventory
                    .items_in(&container)
                    .map_err(|_| "builder inventory unavailable")?;
                if !self.has_capability(actor, "UseBuildCheat")
                    && ["base:saw", "base:screwdriver"].iter().any(|tag| {
                        !items.iter().any(|item| {
                            item.condition().unwrap_or(1) > 0
                                && self
                                    .inventory
                                    .catalog()
                                    .info(item.registry_id())
                                    .is_some_and(|info| {
                                        info.script.tags.iter().any(|item_tag| item_tag == tag)
                                    })
                        })
                    })
                {
                    return Err("dismantling requires a saw and screwdriver");
                }
            }
            Edit::Padlock {
                keyless,
                lock,
                code,
                item,
            } => {
                let Form::Thumpable {
                    door,
                    container,
                    open,
                    lock_key,
                    padlocked,
                    lock_code,
                    ..
                } = form
                else {
                    return Err("object cannot be locked");
                };
                if !(door || container) || open {
                    return Err("close the object before changing its lock");
                }
                if *lock {
                    if padlocked || lock_code != 0 {
                        return Err("object already locked");
                    }
                    let (container, id) = item.as_ref().ok_or("padlock missing")?;
                    let owned = self
                        .own_inventory_item(actor, container, *id)
                        .ok_or("padlock is not owned")?;
                    let info = self
                        .inventory
                        .catalog()
                        .info(owned.registry_id())
                        .ok_or("padlock item missing")?;
                    if (*keyless && !info.script.digital_padlock)
                        || (!*keyless
                            && (!info.script.padlock
                                || owned.key().is_none_or(|key| key.key_id == -1)))
                    {
                        return Err("wrong padlock item");
                    }
                } else if (*keyless && (lock_code == 0 || *code != lock_code))
                    || (!*keyless
                        && (!padlocked || self.owned_padlock_key(actor, lock_key).is_none()))
                {
                    return Err("wrong lock code or missing key");
                }
            }
            _ => return Err("unsupported edit for this object"),
        }
        Ok(())
    }

    fn owned_padlock_key(&mut self, actor: i16, key_id: i32) -> Option<(ContainerId, ItemRecord)> {
        let registry = self.inventory.catalog().lookup("Base.KeyPadlock")?;
        let mut containers = vec![ContainerId::PlayerInventory { player: actor }];
        let mut visited = HashSet::new();
        while let Some(container) = containers.pop() {
            for item in self.inventory.items_in(&container).ok()? {
                if item.registry_id() == registry
                    && item.key().is_some_and(|key| key.key_id == key_id)
                {
                    return Some((container, item));
                }
                if item.bag().is_some() && visited.insert(item.id()) {
                    containers.push(ContainerId::InventoryContainer {
                        player: actor,
                        world_item_id: item.id(),
                    });
                }
            }
        }
        None
    }

    fn lock_item(&mut self, kind: &str, lock: i32, count: i8) -> Result<ItemRecord, &'static str> {
        let registry = self
            .inventory
            .catalog()
            .lookup(kind)
            .ok_or("lock item registry missing")?;
        let id = self.inventory.allocate_container_id();
        Ok(ItemRecord::fresh_key(
            registry,
            id,
            nec_proto::tails::KeyTail {
                key_id: lock,
                number_of_key: count,
            },
        ))
    }

    #[cfg(test)]
    pub(super) fn toggle_built_test_door(&mut self, at: At) -> Result<(), &'static str> {
        self.positions.insert(0, (at.0 as f32 + 0.5, at.1 as f32 + 0.5, 0.0));
        let local = self.object_rows(at).iter()
            .position(|row| matches!(row.form, Form::Thumpable { door: true, .. }))
            .ok_or("missing test door")?;
        let index = self.site(at).unwrap().dynamic_index(local) as i16;
        let durable = self.object_rows(at)[local].id;
        self.finish_build_edit(0, EditJob { at, index, durable, edit: Edit::ToggleDoor, duration: 0 })
    }

    // IsoDoor.toggleDoubleDoor uses the stock panel number, whereas the
    // build recipe orders tiles west-to-east or north-to-south.
    fn toggle_four_panel_gate(&mut self, actor: i16, at: At, selected: &Object) -> Result<(), &'static str> {
        let Form::Thumpable { north, open, .. } = selected.form else {
            return Err("invalid gate");
        };
        let tiles = self.map.as_ref().ok_or("missing gate map")?.tiles();
        let part = tiles.double_door_part(selected.sprite).ok_or("unknown gate panel")?;
        let (dx, dy) = part.offset(open);
        let origin = (at.0 - dx, at.1 - dy, at.2);
        let ordinal = |number: u8| i32::from(if north { number - 1 } else { 4 - number });
        let first = selected.id.checked_sub(ordinal(part.number())).ok_or("invalid gate id")?;
        let ids = [first, first + 1, first + 2, first + 3];
        let name = selected.name.strip_suffix(":panel").unwrap_or(&selected.name);
        let child = format!("{name}:panel");
        let mut updates = Vec::with_capacity(6);
        let mut anchor = None;
        for number in 1..=4 {
            let square = |phase| {
                let (x, y) = part.offset_for(number, phase);
                (origin.0 + x, origin.1 + y, origin.2)
            };
            let source = square(open);
            let dest = square(!open);
            let offset = ordinal(number);
            let expected = if offset == 0 { name } else { child.as_str() };
            let mut rows = self.objects_on_site(source);
            let i = rows.iter().position(|row| row.id == first + offset && row.name == expected
                && tiles.double_door_part(row.sprite).is_some_and(|p| p.number() == number)
                && matches!(row.form, Form::Thumpable { north: n, open: o, lock_code: 0,
                    padlocked: false, .. } if n == north && o == open))
                .ok_or("gate panel missing or locked")?;
            if !self.house_interaction_allowed(actor, source.0, source.1)
                || !self.house_interaction_allowed(actor, dest.0, dest.1) {
                return Err("gate is protected");
            }
            if number == 1 {
                let index = self.site(source).ok_or("gate square missing")?.dynamic_index(i);
                anchor = Some((source, i16::try_from(index).map_err(|_| "invalid gate slot")?));
            }
            if let Form::Thumpable { open, .. } = &mut rows[i].form {
                *open = !*open;
            }
            if source != dest {
                let mut leaf = rows.remove(i);
                leaf.health = 500;
                leaf.max_health = 500;
                if let Form::Thumpable { materials, .. } = &mut leaf.form {
                    materials.clear();
                }
                let mut target = self.objects_on_site(dest);
                target.push(leaf);
                updates.push((dest, target));
            }
            updates.push((source, rows));
        }
        let (x, y, z) = origin;
        let sections = if north { [(x, y, z), (x + 2, y, z)] }
            else { [(x, y - 1, z), (x, y - 3, z)] };
        for area in sections {
            if !self.gate_swing_clear(area, open, &[], &ids).map_err(|_| "gate swing obstructed")? {
                return Ok(());
            }
        }
        let (hinge, index) = anchor.ok_or("gate hinge missing")?;
        self.commit_topologies(updates, &[], Vec::new())?;
        self.tell_thumpable_state(hinge, index, actor);
        Ok(())
    }

    // A built LogGate has one fixed hinge and one leaf. Stock moves the
    // leaf to the other square and syncs only the hinge to nearby clients.
    fn toggle_log_gate(&mut self, actor: i16, at: At, selected: &Object) -> Result<(), &'static str> {
        let Form::Thumpable { north, open, .. } = selected.form else {
            return Err("invalid log gate");
        };
        let offset = |opened: bool| if north != opened { (1, 0) } else { (0, 1) };
        let (dx, dy) = offset(open);
        let (hinge, id) = if selected.name == "LogGateLeaf" {
            ((at.0 - dx, at.1 - dy, at.2), selected.id - 1)
        } else {
            (at, selected.id)
        };
        let source = (hinge.0 + dx, hinge.1 + dy, hinge.2);
        let (tx, ty) = offset(!open);
        let dest = (hinge.0 + tx, hinge.1 + ty, hinge.2);
        let mut fixed = self.objects_on_site(hinge);
        let mut moving = self.objects_on_site(source);
        let mut target = self.objects_on_site(dest);
        let panel = |row: &Object, name: &str, panel_id| {
            row.name == name && row.id == panel_id &&
                matches!(row.form, Form::Thumpable { north: n, open: o, lock_code: 0,
                    padlocked: false, .. } if n == north && o == open)
        };
        let i = fixed.iter().position(|row| panel(row, "LogGate", id)).ok_or("gate hinge missing or locked")?;
        let j = moving.iter().position(|row| panel(row, "LogGateLeaf", id + 1)).ok_or("gate leaf missing or locked")?;
        let index = self.site(hinge).ok_or("gate square missing")?.dynamic_index(i);
        let index = i16::try_from(index).map_err(|_| "invalid gate slot")?;
        if [hinge, source, dest].iter().any(|at| !self.house_interaction_allowed(actor, at.0, at.1)) {
            return Err("gate is protected");
        }
        if !self.gate_swing_clear(hinge, open, &[], &[id, id + 1])
            .map_err(|_| "gate swing obstructed")? {
            return Ok(());
        }
        let mut leaf = moving.remove(j);
        for row in [&mut fixed[i], &mut leaf] {
            if let Form::Thumpable { open, .. } = &mut row.form {
                *open = !*open;
            }
        }
        // IsoDoor.toggleDoubleDoorObject recreates the moving IsoThumpable.
        leaf.max_health = 500;
        leaf.health = 500;
        if let Form::Thumpable { materials, .. } = &mut leaf.form {
            materials.clear();
        }
        target.push(leaf);
        self.commit_topologies(vec![(hinge, fixed), (source, moving), (dest, target)], &[], Vec::new())?;
        self.tell_thumpable_state(hinge, index, actor);
        Ok(())
    }

    pub(super) fn finish_build_edit(
        &mut self,
        actor: i16,
        job: EditJob,
    ) -> Result<(), &'static str> {
        if job.edit == Edit::Sledgehammer {
            return self.finish_sledgehammer(actor, job);
        }
        if let Edit::Unbarricade { aperture } = job.edit {
            return self.finish_unbarricade(actor, &job, aperture);
        }
        self.check_build_edit(actor, &job)?;
        if job.edit == Edit::ScrapFloor {
            return self.finish_floor_scrap(actor, &job);
        }
        let (at, index) = (job.at, job.index);
        let (local, _) = self
            .dynamic_object(at, i32::from(index))
            .ok_or("construction object missing")?;
        let mut rows = self.objects_on_site(at);
        if job.edit == Edit::Repair {
            return self.finish_moveable_repair(actor, &job, rows, local);
        }
        if job.edit == Edit::ToggleDoor && matches!(rows[local].name.split(':').next(),
            Some("DoubleDoor" | "DoubleWireGate" | "DoubleFenceGate")) {
            return self.toggle_four_panel_gate(actor, at, &rows[local]);
        }
        if job.edit == Edit::ToggleDoor && matches!(rows[local].name.as_str(), "LogGate" | "LogGateLeaf") {
            return self.toggle_log_gate(actor, at, &rows[local]);
        }
        if job.edit == Edit::PickupGlass {
            let glass = rows.remove(local);
            let item_name = self.map.as_ref()
                .and_then(|map| map.tiles().moveable_by_id(glass.sprite))
                .and_then(|tile| tile.custom_item())
                .ok_or("broken glass item definition missing")?;
            let registry = self.inventory.catalog().lookup(item_name).ok_or("broken glass item missing")?;
            let id = self.inventory.allocate_container_id();
            let item = self.inventory.build_item(registry, id).ok_or("cannot create broken glass item")?;
            let edits = vec![ItemEdit {
                container: ContainerId::PlayerInventory { player: actor },
                remove: None,
                insert: Some(item),
            }];
            let hands_covered = self.worn_garments.get(&actor).is_some_and(|garments| {
                garments.iter().any(|garment| {
                    garment.location.rsplit(':').next().is_some_and(|slot| slot.eq_ignore_ascii_case("hands"))
                })
            });
            let mut rng = self.bite_rng.clone();
            let mut writes = Vec::new();
            let mut injury = None;
            if !hands_covered && rng.below(3) == 0 {
                if let Some(mut body) = self.bodies.get(&actor).cloned() {
                    super::health::glass_pickup_wound(&mut body, self.sandbox.injury_severity, &mut rng);
                    writes.push(self.profile_write(actor, &body).ok_or("missing player profile")?);
                    injury = Some(body);
                }
            }
            self.commit_topology(at, rows, &edits, writes)?;
            self.bite_rng = rng;
            if let Some(body) = injury {
                self.bodies.insert(actor, body);
                self.sync_injury(actor);
            }
            self.tell_topology_removed(at, index as usize);
            self.publish_item_edits(actor, edits);
            self.sync_carry_change(actor);
            return Ok(());
        }
        if matches!(job.edit, Edit::Dismantle | Edit::ScrapWoodenCrate | Edit::ScrapWoodenStructure | Edit::ScrapWoodenDoor) {
            if let Form::CraftBench { footprint: Some(group), .. } = &rows[local].form {
                if job.edit == Edit::ScrapWoodenStructure {
                    return self.scrap_wheel(actor, group);
                }
                let drops = self.dismantle_drops(&rows[local])?;
                return self.remove_bench_footprint(group, drops);
            }
            let row = rows.remove(local);
            let mut writes = Vec::new();
            let mut xp = None;
            let drops = if matches!(job.edit, Edit::ScrapWoodenCrate | Edit::ScrapWoodenStructure | Edit::ScrapWoodenDoor) {
                let tiles = self.map.as_ref().map(|map| map.tiles());
                let moveable = tiles.and_then(|tiles| {
                    let (name, _) = tiles.name_of(row.sprite)?;
                    tiles.moveable_by_name(&name)
                });
                let size = moveable.and_then(|tile| tile.get("ScrapSize"));
                let multiplier: u8 = match size {
                    Some("Small") => 1,
                    Some("Large") => 3,
                    // ISMoveableSpriteProps.new defaults CanScrap tiles to Medium.
                    _ => 2,
                };
                let door_key = match row.form {
                    Form::Thumpable { door: true, lock_key, .. } => Some(lock_key),
                    _ => None,
                };
                let nails = tiles.is_some_and(|t| {
                    t.uses_wood_scrap(row.sprite)
                        && t.scrap_materials(row.sprite).iter().any(|m| m == "Nails")
                });
                if self.build_skill(actor) < self.sandbox.dismantle_xp_cutoff {
                    xp = self.stage_build_xp(actor, 5.0 * f32::from(multiplier), &mut writes)?;
                }
                match &row.form {
                    Form::Thumpable { materials, .. } if !materials.is_empty() => {
                        self.scrap_build_materials(actor, row.id, materials, door_key, false)?
                    }
                    // Free builds and legacy saves have no recorded inputs.
                    _ => self.scrap_wooden_fixture(actor, row.id, multiplier, door_key, nails)?,
                }
            } else {
                self.dismantle_drops(&row)?
            };
            self.dismantle_build(at, index, rows, drops, writes)?;
            if let Some(body) = xp { self.publish_build_xp(actor, body); }
            return Ok(());
        }
        let Form::Thumpable {
            open,
            lock_key,
            lock_code,
            padlocked,
            ..
        } = &mut rows[local].form
        else {
            return Err("construction object is not a thumpable");
        };
        let mut edits = Vec::new();
        let inventory = ContainerId::PlayerInventory { player: actor };
        let changes_lock = matches!(job.edit, Edit::Padlock { .. });
        match job.edit {
            Edit::ToggleDoor => *open = !*open,
            Edit::Padlock {
                keyless,
                lock,
                code,
                item,
            } => {
                if lock {
                    let (held, id) = item.ok_or("padlock missing")?;
                    let item = self
                        .own_inventory_item(actor, &held, id)
                        .ok_or("padlock is not owned")?;
                    edits.push(ItemEdit {
                        container: held,
                        remove: Some(id),
                        insert: None,
                    });
                    if keyless {
                        *lock_code = code;
                    } else {
                        let key = item.key().ok_or("invalid padlock item")?;
                        *lock_key = key.key_id;
                        *padlocked = true;
                        for _ in 0..key.number_of_key.clamp(1, 4) {
                            edits.push(ItemEdit {
                                container: inventory.clone(),
                                remove: None,
                                insert: Some(self.lock_item("Base.KeyPadlock", *lock_key, 0)?),
                            });
                        }
                    }
                } else {
                    let item = if keyless {
                        *lock_code = 0;
                        self.lock_item("Base.CombinationPadlock", -1, 0)?
                    } else {
                        let (held, key) = self
                            .owned_padlock_key(actor, *lock_key)
                            .ok_or("key no longer owned")?;
                        edits.push(ItemEdit {
                            container: held,
                            remove: Some(key.id()),
                            insert: None,
                        });
                        let item = self.lock_item("Base.Padlock", *lock_key, 1)?;
                        *lock_key = -1;
                        *padlocked = false;
                        item
                    };
                    edits.push(ItemEdit {
                        container: inventory,
                        remove: None,
                        insert: Some(item),
                    });
                }
            }
            Edit::Repair | Edit::Dismantle | Edit::ScrapWoodenCrate | Edit::ScrapWoodenStructure | Edit::ScrapWoodenDoor | Edit::ScrapFloor | Edit::PickupGlass | Edit::Sledgehammer | Edit::Unbarricade { .. } => unreachable!(),
        }
        self.commit_topology(at, rows, &edits, Vec::new())?;
        self.publish_item_edits(actor, edits);
        if changes_lock {
            self.tell_thumpable_lock(at, index);
        } else {
            self.tell_thumpable_state(at, index, actor);
        }
        Ok(())
    }

    fn dismantle_build(
        &mut self,
        at: At,
        index: i16,
        rows: Vec<Object>,
        drops: Vec<ItemRecord>,
        writes: Vec<StoreWrite>,
    ) -> Result<(), &'static str> {
        let first_drop = self.commit_topology_with_drops(at, rows, &drops, Vec::new(), writes)?;
        self.tell_topology_removed(at, index as usize);
        self.tell_topology_drops(at, first_drop, drops);
        Ok(())
    }

    fn check_wood_tools(&mut self, actor: i16, door: bool) -> Result<(), &'static str> {
        let root = ContainerId::PlayerInventory { player: actor };
        let mut pending = self.inventory.items_in(&root).map_err(|_| "builder inventory unavailable")?;
        let hammer = self.inventory.catalog().lookup("Base.Hammer");
        let second = self.inventory.catalog().lookup(if door { "Base.Screwdriver" } else { "Base.Saw" });
        let (mut has_hammer, mut has_second_tool) = (false, false);
        while let Some(item) = pending.pop() {
            has_hammer |= Some(item.registry_id()) == hammer;
            has_second_tool |= Some(item.registry_id()) == second;
            if has_hammer && has_second_tool { break; }
            if self.inventory.catalog().info(item.registry_id()).is_some_and(|info| info.script.kind == "container") {
                if let Some(bag) = item.bag() { pending.extend(bag.contents.items); }
            }
        }
        if !(has_hammer && has_second_tool) {
            return Err("missing wooden disassembly tools");
        }
        Ok(())
    }

    // getChanceByDef overrides the skill modifier only. Per-material
    // multipliers and roll counts still apply; actual Woodwork is unchanged.
    fn wood_scrap_chance(&self, actor: i16, base: f32) -> f32 {
        if self.player_movables_cheat(actor) {
            100.0
        } else {
            (base + f32::from(self.build_skill(actor)) * 10.0).min(100.0)
        }
    }

    fn scrap_build_materials(
        &mut self, actor: i16, durable: i32, materials: &BuildMaterials,
        door_key: Option<i32>, floor: bool,
    ) -> Result<Vec<ItemRecord>, &'static str> {
        // ISMoveableSpriteProps.getScrapItemsList uses the recorded inputs
        // in place of tile defaults, without the scrap size multiplier.
        let mut rng = nec_game::loot::Rng::new(self.zombie_seed ^ (durable as u64).rotate_left(32));
        let base = if door_key.is_some() { 20.0 } else { 17.0 };
        let chance = self.wood_scrap_chance(actor, base) * 0.8;
        let mut drops = Vec::new();
        for (name, &count) in materials {
            let amount = if floor && name == "Base.Nails" { count.min(1) } else { count };
            let registry = self.inventory.catalog().lookup(name).ok_or("missing build return")?;
            for _ in 0..amount {
                if nec_game::condition::random_unit(&mut rng) * 101.0 >= chance { continue; }
                let id = self.inventory.allocate_container_id();
                let mut item = self.inventory.build_item(registry, id).ok_or("invalid build return")?;
                if let Some(key) = door_key.filter(|&k| k != -1 && name == "Base.Doorknob") {
                    item = item.with_base_key_id(key).ok_or("cannot key salvaged doorknob")?;
                }
                drops.push(item);
            }
        }
        if drops.is_empty() && door_key.is_none() {
            let wood = self.inventory.catalog().lookup("Base.UnusableWood").ok_or("missing wood")?;
            for _ in 0..1 + rng.below(2) {
                let id = self.inventory.allocate_container_id();
                drops.push(self.inventory.build_item(wood, id).ok_or("invalid unusable wood")?);
            }
        }
        Ok(drops)
    }

    fn scrap_wooden_fixture(&mut self, actor: i16, durable: i32, size: u8, door_key: Option<i32>, nails: bool) -> Result<Vec<ItemRecord>, &'static str> {
        let mut rng = nec_game::loot::Rng::new(self.zombie_seed ^ (durable as u64).rotate_left(32));
        let roll = |rng: &mut nec_game::loot::Rng, attempts, chance| {
            (0..attempts)
                .filter(|_| nec_game::condition::random_unit(rng) * 101.0 < chance)
                .count() as u32
        };
        // Stock clears the secondary materials when the object has build materials.
        let salvage = if door_key.is_some() {
            let chance = self.wood_scrap_chance(actor, 20.0) * 0.8;
            [
                Some(("Base.Doorknob", roll(&mut rng, 1, chance))),
                Some(("Base.Hinge", roll(&mut rng, 2, chance))),
            ]
        } else {
            let planks = roll(&mut rng, 1 + u32::from(size == 3), self.wood_scrap_chance(actor, 17.0) * 0.9);
            let wood = if planks > 0 {
                ("Base.Plank", planks)
            } else {
                ("Base.UnusableWood", 1 + rng.below(2))
            };
            // Secondary tile materials are rolled only without build returns.
            let secondary = nails.then(|| {
                let count = match size { 1 => 1, 3 => 4, _ => 2 };
                ("Base.Nails", roll(&mut rng, count, self.wood_scrap_chance(actor, 15.0) * 0.8))
            });
            [Some(wood), secondary]
        };
        let mut drops = Vec::new();
        for (kind, count) in salvage.into_iter().flatten() {
            if count == 0 { continue; }
            let registry = self.inventory.catalog().lookup(kind).ok_or("missing wooden salvage item")?;
            for _ in 0..count {
                let id = self.inventory.allocate_container_id();
                let item = self.inventory.build_item(registry, id).ok_or("cannot create wooden salvage item")?;
                drops.push(if let Some(key) = door_key.filter(|&key| key != -1 && kind == "Base.Doorknob") {
                    item.with_base_key_id(key).ok_or("cannot key salvaged doorknob")?
                } else { item });
            }
        }
        Ok(drops)
    }

    fn destruction_drops(&mut self, row: &Object) -> Result<Vec<ItemRecord>, &'static str> {
        let mut drops = self.topology_contents(row)?;
        // IsoThumpable triggers ISBuildingObject.onDestroy with no player.
        // Each consumed unit gets an independent half chance on the ground.
        if let Form::Thumpable { materials, .. } = &row.form {
            for (name, &count) in materials {
                let registry = self.inventory.catalog().lookup(name).ok_or("missing destruction material")?;
                for _ in 0..count {
                    if self.bite_rng.below(2) == 0 { continue; }
                    let id = self.inventory.allocate_container_id();
                    drops.push(self.inventory.build_item(registry, id).ok_or("invalid destruction material")?);
                }
            }
        }
        Ok(drops)
    }

    fn dismantle_drops(&mut self, row: &Object) -> Result<Vec<ItemRecord>, &'static str> {
        let mut drops = self.topology_contents(row)?;
        let materials: Vec<_> = self
            .topology
            .recipes
            .get(&row.name)
            .into_iter()
            .flat_map(|recipe| &recipe.materials)
            .filter(|material| !material.keep && material.count > 0)
            .filter_map(|material| {
                Some((
                    self.inventory
                        .catalog()
                        .lookup(material.alternatives.first()?)?,
                    material.count,
                ))
            })
            .collect();
        let mut rng = nec_game::loot::Rng::new(self.zombie_seed ^ (row.id as u64).rotate_left(32));
        for (registry, count) in materials {
            // The stock thumpable path rolls one through the recorded count.
            let count = u32::try_from(count).map_err(|_| "invalid salvage material count")?;
            for _ in 0..1 + rng.below(count) {
                let id = self.inventory.allocate_container_id();
                if let Some(item) = self.inventory.build_item(registry, id) {
                    drops.push(item);
                }
            }
        }
        Ok(drops)
    }

    fn topology_contents(&mut self, row: &Object) -> Result<Vec<ItemRecord>, &'static str> {
        if let Form::LandTrap(trap) = &row.form {
            let mut rng = nec_game::loot::Rng::new(self.zombie_seed ^ row.id as u64 ^ self.world_age.to_bits());
            return self.land_trap_debris(&trap.trap_type, &mut rng);
        }
        if row.container().is_none() {
            return Ok(Vec::new());
        }
        self.inventory
            .built_contents(row.id)
            .map(|contents| contents.items)
            .ok_or("cannot read built container")
    }

    fn remove_bench_footprint(
        &mut self,
        group: &BenchFootprint,
        drops: Vec<ItemRecord>,
    ) -> Result<(), &'static str> {
        self.take_bench_footprint(group, [drops, Vec::new()], Vec::new(), Vec::new())
    }

    fn scrap_wheel(&mut self, actor: i16, group: &BenchFootprint) -> Result<(), &'static str> {
        // ISMoveableSpriteProps.scrapObjectInternal rolls each member
        // separately. Rotation and relocation clear the construction list.
        let mut drops = [Vec::new(), Vec::new()];
        for (at, slot) in [group.origin, group.other].into_iter().zip(&mut drops) {
            if !self.house_interaction_allowed(actor, at.0, at.1) {
                return Err("workstation is protected");
            }
            let id = self.object_rows(at).iter().find(|row| matches!(&row.form,
                Form::CraftBench { footprint: Some(tile), .. } if tile.master_id == group.master_id
                    && tile.origin == group.origin && tile.other == group.other))
                .ok_or("incomplete wheel")?.id;
            *slot = if group.materials.is_empty() {
                self.scrap_wooden_fixture(actor, id, 2, None, true)?
            } else {
                self.scrap_build_materials(actor, id, &group.materials, None, false)?
            };
        }
        let mut records = Vec::new();
        let xp = if self.build_skill(actor) < self.sandbox.dismantle_xp_cutoff {
            self.stage_build_xp(actor, 20.0, &mut records)?
        } else { None };
        self.take_bench_footprint(group, drops, Vec::new(), records)?;
        if let Some(body) = xp { self.publish_build_xp(actor, body); }
        Ok(())
    }

    fn take_bench_footprint(&mut self, group: &BenchFootprint, drops: [Vec<ItemRecord>; 2],
                            mut edits: Vec<ItemEdit>, records: Vec<StoreWrite>) -> Result<(), &'static str> {
        let mut squares = Vec::new();
        let mut removals = Vec::new();
        let second = (group.other != group.origin).then_some(group.other);
        for at in std::iter::once(group.origin).chain(second).chain(group.extensions.iter().copied()) {
            let base = self.site(at).ok_or("workstation footprint square unavailable")?.sprites.len();
            let mut rows = self.objects_on_site(at);
            let local = rows.iter().position(|row| {
                matches!(&row.form, Form::CraftBench { footprint: Some(tile), .. }
                    if tile.master_id == group.master_id && tile.origin == group.origin)
            }).ok_or("workstation footprint is incomplete")?;
            rows.remove(local);
            removals.push((at, base + local));
            squares.push((at, rows));
        }
        let mut staged = Vec::new();
        for ((at, remaining), items) in squares.iter().zip(drops) {
            let count = self.site(*at).ok_or("workstation floor unavailable")?.sprites.len()
                + remaining.len();
            let first = self.append_topology_drops(*at, count, &items, &mut edits)?;
            staged.push((*at, first, items));
        }
        self.commit_topologies(squares, &edits, records)?;
        for (at, index) in removals {
            self.tell_topology_removed(at, index);
            for (owner, reply) in self.transactions.object_removed(at, index) {
                self.push(super::Target::Player(owner as i16), PacketType::ItemTransaction, reply.encode());
            }
        }
        for (at, first, items) in staged {
            self.tell_topology_drops(at, first, items);
        }
        Ok(())
    }

    /// Tile offsets of the placed rack whose master row is `master_id` at `origin`, taken from the
    /// authored face the master sprite belongs to. Unknown racks keep the original 2x2 shape.
    fn drying_footprint_offsets(&self, origin: At, master_id: i32) -> Vec<(i32, i32)> {
        let square = [(0, 0), (0, 1), (1, 0), (1, 1)].to_vec();
        let Some(master) = self.objects_on_site(origin).into_iter().find(|row| {
            matches!(row.form, Form::DryingRack { master_id: id, master: true, .. } if id == master_id)
        }) else {
            return square;
        };
        let Some(tiles) = self.map.as_ref().map(|map| map.tiles()) else { return square };
        self.topology
            .recipes
            .get(&master.name)
            .and_then(|recipe| {
                recipe.footprint.iter().find_map(|(name, shape)| {
                    (tiles.sprite_id(name) == Some(master.sprite))
                        .then(|| shape.iter().map(|tile| (tile.dx, tile.dy)).collect())
                })
            })
            .unwrap_or(square)
    }

    fn destroy_drying_footprint(&mut self, origin: At, master_id: i32) -> Result<(), &'static str> {
        let (drops, delete) = self.take_destroyed_rack_contents(master_id)?;
        let mut squares = Vec::new();
        let mut removals = Vec::new();
        for (dx, dy) in self.drying_footprint_offsets(origin, master_id) {
            let at = (origin.0 + dx, origin.1 + dy, origin.2);
            let base = self
                .site(at)
                .ok_or("rack footprint square unavailable")?
                .sprites
                .len();
            let mut rows = self.objects_on_site(at);
            let local = rows.iter().position(|row|
                matches!(row.form, Form::DryingRack { master_id: group, origin: at, .. } if group == master_id && at == origin)
            ).ok_or("rack footprint is incomplete")?;
            rows.remove(local);
            removals.push((at, base + local));
            squares.push((at, rows));
        }
        let mut edits = Vec::new();
        let objects_left = self
            .site(origin)
            .ok_or("rack floor unavailable")?
            .sprites
            .len()
            + squares[0].1.len();
        let first_drop = self.append_topology_drops(origin, objects_left, &drops, &mut edits)?;
        self.commit_topologies(squares, &edits, vec![delete])?;
        for (at, index) in removals {
            self.tell_topology_removed(at, index);
        }
        self.tell_topology_drops(origin, first_drop, drops);
        Ok(())
    }

    fn commit_topology_with_drops(
        &mut self,
        at: At,
        rows: Vec<Object>,
        drops: &[ItemRecord],
        mut edits: Vec<ItemEdit>,
        writes: Vec<StoreWrite>,
    ) -> Result<usize, &'static str> {
        if drops.is_empty() {
            self.commit_topology(at, rows, &edits, writes)?;
            return Ok(0);
        }
        let base = self
            .site(at)
            .ok_or("object floor unavailable")?
            .sprites
            .len();
        let first_drop = self.append_topology_drops(at, base + rows.len(), drops, &mut edits)?;
        self.commit_topology(at, rows, &edits, writes)?;
        Ok(first_drop)
    }

    pub(super) fn append_topology_drops(
        &mut self,
        at: At,
        object_count: usize,
        drops: &[ItemRecord],
        edits: &mut Vec<ItemEdit>,
    ) -> Result<usize, &'static str> {
        if drops.is_empty() {
            return Ok(0);
        }
        let floor = ContainerId::Floor {
            x: at.0,
            y: at.1,
            z: at.2 as i8,
            squares: Vec::new(),
        };
        let existing = self
            .inventory
            .items_in(&floor)
            .map_err(|_| "cannot read floor contents")?
            .len();
        edits.extend(drops.iter().cloned().map(|item| ItemEdit {
            container: floor.clone(),
            remove: None,
            insert: Some(item),
        }));
        Ok(object_count + existing)
    }

    pub(super) fn tell_topology_drops(&mut self, at: At, first_drop: usize, drops: Vec<ItemRecord>) {
        for (offset, item) in drops.into_iter().enumerate() {
            let body = super::ground_add_packet(
                self.inventory.world_hours(),
                at.0,
                at.1,
                at.2,
                (first_drop + offset) as i32,
                (0.5, 0.5, 0.0),
                item,
            );
            self.announce_m8_square(at, PacketType::AddItemToMap, body);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn client_broken_glass_commits_once_and_survives_reload() {
        let assets = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
        let data = nec_game::GameData::load(&assets, "Muldraugh, KY").unwrap();
        let mut game = Game::new(data.inventory(Box::new(nec_persist::MemoryStore::new()), 1));
        game.set_world(data.world.clone());
        game.load_topology(Some(&assets)).unwrap();
        let at = (10920, 10037, 0);
        let mut body = Vec::new();
        put_i32(&mut body, at.0);
        put_i32(&mut body, at.1);
        body.push(0);
        game.positions.insert(1, (11000.5, 10037.5, 0.0));
        game.on_add_broken_glass(1, &body);
        assert!(game.broken_glass_at(at).is_some());
        game.positions.insert(1, (10921.5, 10037.5, 0.0));
        game.on_add_broken_glass(1, &body);
        game.on_add_broken_glass(1, &body);
        game.load_topology(Some(&assets)).unwrap();
        assert_eq!(game.objects_on_site(at).iter().filter(|o| o.name == "IsoBrokenGlass").count(), 1);

        // A stationary barefoot player receives injuries without any packet 175.
        game.prepare_character(2, "standing", 0, &[], &[], &[]).unwrap();
        game.player_ready(2, (10920.5, 10037.5, 0.0));
        game.outbox.clear();
        for time in 0..64 {
            game.tick_condition_sync(time);
        }
        let parts = &game.bodies[&2].condition.body.parts;
        assert_eq!(parts.iter().filter(|p| p.glass && p.deep_wounded).count(), 2);
        let voices = game.outbox.iter().filter(|m| m.kind == PacketType::PlaySound
            && m.target == Target::Player(2) && m.payload.ends_with(b"PainFromGlassCut\x02"));
        assert_eq!(voices.count(), 2);
    }

    #[test]
    fn load_restores_authored_removals_before_dynamic_fixture_indices() {
        let assets = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
        let data = nec_game::GameData::load(&assets, "Muldraugh, KY").unwrap();
        let mut game = Game::new(data.inventory(Box::new(nec_persist::MemoryStore::new()), 1));
        game.set_world(data.world.clone());
        let at = (10_720, 9_453, 0);
        let sink = data.world.tiles().sprite_id("fixtures_sinks_01_5").unwrap();
        let original = game.site(at).unwrap();
        let index = original.sprites.iter().position(|&sprite| sprite == sink).unwrap();
        let saved = serde_json::to_vec(&(at, original.legacy_object_index(index), sink)).unwrap();
        game.inventory.store_mut().commit(&[StoreWrite::put(
            Key::Meta(format!("{REMOVED_MAP_OBJECTS}fixture")), saved,
        )]).unwrap();
        game.load_topology(None).unwrap();
        let after = game.site(at).unwrap();
        assert_eq!(after.sprites.len() + 1, original.sprites.len());
        assert_eq!(after.sprites[index], original.sprites[index + 1]);
        game.load_topology(None).unwrap();
        assert_eq!(game.site(at).unwrap(), after);
    }

    #[test]
    fn legacy_woodwork_moves_to_one_living_slot_and_survives_profile_resume() {
        let (store, fail_next) = nec_game::fixtures::store_with_failure_injection(Box::new(
            nec_persist::MemoryStore::new(),
        ));
        let mut game = Game::new(nec_game::inventory::Inventory::new(
            Box::new(nec_game::fixtures::FakeMap),
            store,
            nec_game::fixtures::catalog(),
            nec_game::loot::LootTables::default(),
            11,
        ));
        let name = "migrant";
        let old_key = format!("{LEGACY_WOODWORK}{name}");
        let mut descriptor = nec_proto::player::default_survivor_desc("Old", "Builder");
        let field = descriptor
            .windows(10)
            .position(|bytes| bytes == b"unemployed")
            .unwrap();
        let mut profession = Vec::new();
        put_utf(&mut profession, "base:carpenter");
        descriptor.splice(field - 2..field + 10, profession);
        let profile = nec_proto::health::SavedProfile {
            self_cheats: Default::default(),
            admin_overrides: [false; 3],
            position: (1.5, 0.5, 0.0),
            hands: (-1, -1),
            on_fire: false,
            descriptor: descriptor.clone(),
            visual: nec_proto::player::default_human_visual(),
            condition: nec_proto::health::Condition {
                doctor_xp: 7.0,
                ..Default::default()
            },
        };
        let profile_key = nec_game::inventory::Inventory::player_profile_key(name, 0);
        game.inventory
            .store_mut()
            .commit(&[
                StoreWrite::put(profile_key.clone(), profile.encode()),
                StoreWrite::put(Key::Meta(old_key.clone()), 200_i32.to_be_bytes().to_vec()),
            ])
            .unwrap();
        game.load_topology(None).unwrap();
        game.resume_profile(1, name, 0).unwrap();
        game.positions.insert(1, profile.position);
        fail_next();
        game.migrate_build_xp(1);
        assert!(game.inventory.store().meta(&old_key).is_some());
        assert_eq!(
            game.inventory.store().get(&profile_key),
            Some(profile.encode())
        );
        assert!(!game.bodies[&1]
            .condition
            .other_skill_xp
            .contains_key("Woodwork"));
        game.player_ready(1, profile.position);
        let migrated = nec_proto::health::SavedProfile::decode(
            &game.inventory.store().get(&profile_key).unwrap(),
        )
        .unwrap();
        assert_eq!(migrated.condition.other_skill_xp["Woodwork"], 1_475.0);
        assert_eq!(migrated.condition.doctor_xp, 7.0);
        assert!(game.inventory.store().meta(&old_key).is_none());
        game.load_topology(None).unwrap();
        assert_eq!(
            game.resume_profile(1, name, 0)
                .unwrap()
                .condition
                .other_skill_xp["Woodwork"],
            1_475.0
        );
        game.prepare_character(2, name, 1, &[], &descriptor, &[])
            .unwrap();
        game.player_ready(2, profile.position);
        assert_eq!(
            game.bodies[&2].condition.other_skill_xp["Woodwork"],
            1_275.0
        );
    }

    #[test]
    fn installed_door_materials_only_drop_stock_salvage() {
        use std::collections::BTreeSet;

        let media = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
        let data = nec_game::GameData::load(&media, "Muldraugh, KY").unwrap();
        let mut game = Game::new(data.inventory(Box::new(nec_persist::MemoryStore::new()), 81));
        game.set_world(data.world.clone());
        // IsoObject.addItemsFromProperties checks all three material fields.
        // An unrecognized material suppresses the no-properties plank fallback.
        let cases: &[(&str, &[&str])] = &[
            ("carpentry_01_48", &["UnusableWood", "Nails"]),
            ("fixtures_bathroom_01_48", &["UnusableWood"]),
            ("fixtures_bathroom_01_64", &[]),
            ("fixtures_bathroom_02_16", &[]),
            ("fixtures_bathroom_02_26", &["UnusableWood"]),
            ("fixtures_doors_01_16", &["UnusableWood"]),
            ("fixtures_doors_01_24", &["SheetMetal"]),
            ("fixtures_doors_01_32", &[]),
            ("fixtures_doors_fences_01_0", &["MetalBar"]),
            ("fixtures_doors_fences_01_16", &["MetalBar", "MetalPipe"]),
            ("fixtures_doors_fences_01_32", &["MetalBar", "MetalPipe"]),
            ("fixtures_doors_fences_01_48", &["UnusableWood", "Nails"]),
            ("fixtures_doors_fences_01_64", &["MetalPipe", "Wire"]),
            ("location_community_police_01_4", &["MetalBar"]),
            ("location_shop_fossoil_01_60", &["UnusableWood"]),
            ("walls_logs_40", &[]),
            ("walls_logs_80", &[]),
        ];
        for &(name, materials) in cases {
            let sprite = data.world.tiles().sprite_id(name).unwrap();
            let registry = |item: &str| game.inventory.catalog().lookup(&format!("Base.{item}")).unwrap();
            let knob = registry("Doorknob");
            let hinge = registry("Hinge");
            let wood = registry("UnusableWood");
            let allowed: BTreeSet<_> = materials.iter().map(|item| registry(item)).collect();
            let mut observed = BTreeSet::new();
            let mut absent = BTreeSet::new();
            let mut hinge_counts = BTreeSet::new();
            let mut wood_counts = BTreeSet::new();
            for seed in 0..64 {
                game.bite_rng = nec_game::loot::Rng::new(seed);
                let items = game.authored_door_salvage(45, sprite);
                let count = |id| items.iter().filter(|item| item.registry_id() == id).count();
                assert_eq!(count(knob), 1, "{name}");
                hinge_counts.insert(count(hinge));
                wood_counts.insert(count(wood));
                absent.extend(allowed.iter().copied().filter(|&id| count(id) == 0));
                for id in items.iter().map(ItemRecord::registry_id) {
                    if id != knob && id != hinge {
                        assert!(allowed.contains(&id), "{name}: unexpected drop {id}");
                        assert!(id == wood || count(id) == 1, "{name}");
                        observed.insert(id);
                    }
                }
            }
            assert_eq!(observed, allowed, "{name}");
            assert_eq!(hinge_counts, BTreeSet::from([0, 1, 2]), "{name}");
            let expected = if allowed.contains(&wood) { BTreeSet::from([1, 2]) } else { BTreeSet::from([0]) };
            assert_eq!(wood_counts, expected, "{name}");
            observed.remove(&wood);
            assert_eq!(absent, observed, "{name}: optional materials must sometimes be absent");
        }
    }

    #[test]
    fn stock_door_impact_materials_follow_patched_sound_prefixes() {
        let media = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
        let data = nec_game::GameData::load(&media, "Muldraugh, KY").unwrap();
        let tiles = data.world.tiles();
        for (sprite, prefix, material) in [
            ("fixtures_doors_01_28", "WoodShackDoor", 14),
            ("fixtures_doors_fences_01_5", "WoodGateSmall", 14),
            ("fixtures_doors_fences_01_48", "WoodGate", 15),
            ("walls_logs_80", "WoodLogGate", 15),
            ("fixtures_doors_fences_01_112", "FarmGate", 10),
            ("fixtures_doors_fences_01_0", "MetalPoleGateSmall", 11),
            ("fixtures_doors_fences_01_32", "MetalPoleGateDouble", 11),
        ] {
            let sound = tiles.door_sound(tiles.sprite_id(sprite).unwrap());
            assert_eq!(sound, prefix, "{sprite}");
            assert_eq!(door_impact_material(sound), material, "{sprite}");
        }
        assert_eq!(door_impact_material("woodloggate"), 15);
        assert_eq!(door_impact_material("woodgate"), 0);
        assert_eq!(door_impact_material("MetalPoleGate"), 0);
    }

    #[test]
    fn authored_plain_door_damage_survives_toggles_and_breaks_with_its_keyed_knob() {
        use nec_game::object_state;
        use nec_proto::health::ENDURANCE;

        let media = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
        let data = nec_game::GameData::load(&media, "Muldraugh, KY").unwrap();
        let mut game = Game::new(data.inventory(Box::new(nec_persist::MemoryStore::new()), 81));
        game.set_world(data.world.clone());
        game.load_topology(Some(&media)).unwrap();
        game.prepare_character(1, "builder", 0, &[], &[], &[]).unwrap();
        game.bodies.get_mut(&1).unwrap().condition.set_skill_level("Strength", 5);
        game.bodies.get_mut(&1).unwrap().condition.set_skill_level("Fitness", 5);
        game.health_sync.insert(1, [0; 3]);
        let starting_endurance = game.bodies[&1].condition.stats[ENDURANCE];
        let at = (10637, 10264, 0);
        let (index, door) = game.site(at).unwrap().sprites.into_iter().enumerate()
            .find_map(|(index, sprite)| match data.world.tiles().class_of(sprite) {
                Some(nec_world::ObjectClass::Door(door)) => Some((index as i16, door)),
                _ => None,
            }).unwrap();
        assert!(data.world.tiles().door_materials(door.closed_sprite)
            .iter().any(|material| material == "Wood"));
        game.positions.insert(1, (at.0 as f32 + 0.5, at.1 as f32 + 0.5, 0.0));
        let bat = game.inventory.catalog().lookup("Base.BaseballBat").unwrap();
        let item = game.inventory.build_item(bat, 123).unwrap();
        game.inventory.insert_item(&ContainerId::PlayerInventory { player: 1 }, item).unwrap();
        let key = 123456;
        object_state::set_door_status(game.inventory.store_mut(), at, index, (false, false, false, key), None).unwrap();
        let before = game.site(at).unwrap().sprites.len();
        assert!(game.hit_built_structure(1, 123, at, i32::from(index), 1));
        let health = object_state::door_health_of(game.inventory.store(), at, index).unwrap();
        assert!([10, 40].contains(&(door.health - health)));
        let endurance_after_hit = game.bodies[&1].condition.stats[ENDURANCE];
        assert!((starting_endurance - endurance_after_hit - 0.012).abs() < 1e-6);
        let profile_key = game.inventory.loaded_player_profile_key(1).unwrap();
        let profile = nec_proto::health::SavedProfile::decode(&game.inventory.store().get(&profile_key).unwrap()).unwrap();
        assert_eq!(profile.condition.stats[ENDURANCE], endurance_after_hit);
        assert_eq!(data.world.tiles().door_sound(door.closed_sprite), "WoodDoor");
        let mut sound = vec![2, 0, 1];
        put_utf(&mut sound, "BaseballBatHit");
        sound.extend([8, 14]); // MeleeHitSurface flag and WoodDoor ordinal.
        assert!(game.outbox.iter().any(|entry| {
            entry.kind == PacketType::PlaySound && entry.target == Target::Player(1)
                && entry.payload == sound
        }));
        assert!(!game.outbox.iter().any(|entry| entry.kind == PacketType::PlayWorldSound));

        let door_ref = timed_action::ObjectRef { x: at.0, y: at.1, z: 0, index };
        game.toggle_door(1, 1, door_ref).unwrap();
        game.outbox.clear();
        assert!(game.hit_built_structure(1, 123, at, i32::from(index), 1));
        assert_eq!(object_state::door_health_of(game.inventory.store(), at, index), Some(health));
        assert_eq!(game.bodies[&1].condition.stats[ENDURANCE], endurance_after_hit);
        assert!(!game.outbox.iter().any(|entry| entry.kind == PacketType::PlaySound));
        game.toggle_door(1, 1, door_ref).unwrap();
        assert!(game.hit_built_structure(1, 123, at, i32::from(index), 250));
        assert_eq!(game.site(at).unwrap().sprites.len(), before - 1);
        let mut break_sound = Vec::new();
        put_i32(&mut break_sound, at.0);
        put_i32(&mut break_sound, at.1);
        break_sound.push(at.2 as u8);
        put_utf(&mut break_sound, "WoodDoorBreak");
        put_i32(&mut break_sound, -1);
        assert_eq!(game.outbox.iter().filter(|entry| {
            entry.kind == PacketType::PlayWorldSound && entry.target == Target::Player(1)
                && entry.payload == break_sound
        }).count(), 1);
        // The earlier single contact and the final batch each emit a
        // pulse per contact. Only the successful removal adds another.
        let contacts = game.outbox.iter().filter(|entry| {
            entry.kind == PacketType::PlaySound && entry.target == Target::Player(1)
                && entry.payload == sound
        }).count();
        game.tick_sounds(game.now_ms());
        let pulses = game.outbox.iter().filter(|entry| {
            entry.kind == PacketType::WorldSoundPacket && entry.target == Target::Player(1)
        }).count();
        assert_eq!(pulses, 1 + contacts + 1);
        assert_eq!(object_state::door_health_of(game.inventory.store(), at, index), None);
        assert_eq!(game.inventory.store().meta_entries(REMOVED_MAP_OBJECTS).unwrap().len(), 1);
        let floor = ContainerId::Floor { x: at.0, y: at.1, z: 0, squares: Vec::new() };
        let knob = game.inventory.catalog().lookup("Base.Doorknob").unwrap();
        let items = game.inventory.items_in(&floor).unwrap();
        assert!(items.iter().any(|item| {
            item.registry_id() == knob && item.base_fields().and_then(|base| base.key_id) == Some(key)
        }));
        let plank = game.inventory.catalog().lookup("Base.Plank").unwrap();
        let unusable = game.inventory.catalog().lookup("Base.UnusableWood").unwrap();
        assert!(items.iter().all(|item| item.registry_id() != plank));
        assert!((1..=2).contains(&items.iter().filter(|item| item.registry_id() == unusable).count()));
    }

    #[test]
    fn zombie_thump_map_door_counts_idle_neighbors_and_syncs_only_real_damage() {
        use nec_game::object_state::{door_health_of, set_door_status};
        let media = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
        let data = nec_game::GameData::load(&media, "Muldraugh, KY").unwrap();
        let save = std::env::temp_dir().join(format!("necrod-door-thump-{}.db", std::process::id()));
        let _ = std::fs::remove_file(&save);
        let open = || {
            let store = nec_persist::SqliteStore::open_writer_fixture(&save).unwrap();
            let mut game = Game::new(data.inventory(Box::new(store), 81));
            game.set_world(data.world.clone());
            game.load_topology(Some(&media)).unwrap();
            game
        };
        let mut game = open();
        let at = (10604, 10380, 0);
        let index = 3;
        let Some(nec_world::ObjectClass::Door(tile)) =
            game.inventory.object_class_at(at.0, at.1, at.2, index) else { panic!("missing map door") };
        let desc = nec_proto::default_survivor_desc("runner", "");
        game.prepare_character(1, "runner", 0, &[], &desc, &[]).unwrap();
        game.player_ready(1, (10601.0, 10380.0, 0.0));
        game.zombies.insert(nec_proto::zombie::ZombiePacket::new(7, 10603.5, 10380.5));
        game.zombies.zombie_mut(7).unwrap().owner = Some(1);
        let mut bytes = vec![0, 1, 0, 7];
        for n in [at.0, at.1, at.2] { bytes.extend((n as f32).to_be_bytes()); }
        bytes.extend(i32::from(index).to_be_bytes());
        let hit = |game: &mut Game| {
            game.outbox.clear();
            game.topology.last_thumps.clear();
            game.before_game_packet(1, PacketType::ZombieHitThumpable, &bytes);
            game.on_thumpable_packet(1, PacketType::ZombieHitThumpable, &bytes);
            game.outbox.iter().any(|m| m.kind == PacketType::ZombieHitThumpable)
        };
        // A pending swing save must not hold up a repeated lock report
        // or a lone zombie's shake. Replay the captured map-door body.
        use nec_proto::inventory::SyncIsoObject;
        let state = (false, true, true, 375);
        set_door_status(game.inventory.store_mut(), at, index, state, None).unwrap();
        let report = SyncIsoObject {
            x: at.0, y: at.1, z: at.2, index: index as i8, exist: 1, state: 0,
            class_id: nec_proto::map_object::CLASS_DOOR,
            body: vec![0, 1, 1, 1, 0, 0, 0, 1, 244, 0, 0, 0],
        }.encode();
        let mut writer = rusqlite::Connection::open(&save).unwrap();
        let lock = writer.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate).unwrap();
        let mut swing = [0; 12];
        swing[11] = 2;
        game.on_attack_collision(1, &swing);
        assert!(game.exertion_pending());
        game.outbox.clear();
        let peer = "127.0.0.1:23456".parse().unwrap();
        game.before_game_packet(1, PacketType::SyncIsoObject, &report);
        game.on_sync_iso_object(peer, Some(1), &report);
        assert!(game.exertion_pending());
        assert_eq!(game.outbox.len(), 1);
        assert_eq!(game.outbox[0].kind, PacketType::SyncIsoObject);
        assert_eq!(game.outbox[0].target, Target::Others(peer));
        let relay = SyncIsoObject::decode(&game.outbox[0].payload).unwrap();
        assert_eq!(relay.body, [0, 1, 1, 0, 0, 0, 0, 1, 244, 0, 0, 0]);
        assert!(hit(&mut game));
        assert!(game.exertion_pending());
        assert!(!game.outbox.iter().any(|m| m.kind == PacketType::SyncIsoObject));
        assert_eq!(door_health_of(game.inventory.store(), at, index), None);
        lock.rollback().unwrap();
        drop(writer);
        game.zombies.insert(nec_proto::zombie::ZombiePacket::new(8, 10605.0, 10380.5));
        assert_eq!(game.zombies.door_thump_damage(7, 1, || unreachable!()), Some(0));
        game.zombies.insert(nec_proto::zombie::ZombiePacket::new(9, 10604.99, 10380.5));
        assert_eq!(game.zombies.door_thump_damage(7, 1, || unreachable!()), Some(9));
        assert_eq!(game.zombies.door_thump_damage(7, 3, || unreachable!()), Some(1));
        assert_eq!(game.zombies.door_thump_damage(7, 4, || 4), Some(4));
        assert_eq!(game.zombies.door_thump_damage(7, 4, || unreachable!()), Some(4));
        game.sandbox.strength = 2;
        // A failed save must leave no damage, feedback or new cooldown.
        let mut writer = rusqlite::Connection::open(&save).unwrap();
        writer.execute_batch("CREATE TRIGGER reject_door BEFORE UPDATE ON object_states
            BEGIN SELECT RAISE(ABORT, 'door save failed'); END;").unwrap();
        assert!(!hit(&mut game));
        assert!(game.pending_exertion.is_none());
        assert!(game.pending_publication.is_some());
        assert!(!game.resolve_world_writes(true));
        assert!(!game.topology.last_thumps.contains_key(&7));
        assert!(game.outbox.is_empty());
        assert_eq!(door_health_of(game.inventory.store(), at, index), None);
        writer.execute_batch("DROP TRIGGER reject_door").unwrap();
        let lock = writer.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate).unwrap();
        assert!(!hit(&mut game));
        game.before_game_packet(1, PacketType::ZombieSimulationUnreliable, &[]);
        let probe = [0, 3, 0, 3, 64, 0, 0, 2, 64, 0, 0, 1, 64, 0];
        game.before_game_packet(1, PacketType::VehicleRequest, &probe);
        game.on_vehicle_packet(1, PacketType::VehicleRequest, &probe, 100);
        assert!(game.write_pending());
        assert!(game.outbox.is_empty());
        assert!(!game.topology.last_thumps.contains_key(&7));
        game.before_game_packet(1, PacketType::SyncIsoObject, &report);
        game.on_sync_iso_object(peer, Some(1), &report);
        assert!(game.write_pending());
        assert_eq!(game.outbox.len(), 1);
        assert_eq!(game.outbox[0].target, Target::Others(peer));
        assert_eq!(SyncIsoObject::decode(&game.outbox[0].payload).unwrap().body, relay.body);
        game.outbox.clear();
        // Another slot, a stale HP or a changed lock cannot bypass the save.
        let mut changed = SyncIsoObject::decode(&report).unwrap();
        changed.index += 1;
        assert!(!game.independent_door_report(1, &changed.encode()));
        changed.index -= 1;
        changed.body[8] -= 1;
        assert!(!game.independent_door_report(1, &changed.encode()));
        changed.body[8] += 1;
        changed.body[1] = 0;
        assert!(!game.independent_door_report(1, &changed.encode()));
        lock.rollback().unwrap();
        drop(writer);
        game.before_game_packet(1, PacketType::SyncIsoObject, &changed.encode());
        assert!(!game.independent_door_report(1, &report));
        assert!(game.pending_publication.is_none());
        assert!(game.topology.last_thumps.contains_key(&7));
        assert_eq!(door_health_of(game.inventory.store(), at, index), Some(tile.health - 3));
        let events: Vec<_> = game.outbox.iter().map(|m| m.kind).filter(|k|
            matches!(k, PacketType::SyncIsoObject | PacketType::ZombieHitThumpable)).collect();
        assert_eq!(events, [PacketType::SyncIsoObject, PacketType::ZombieHitThumpable]);
        drop(game);
        let mut game = open();
        assert_eq!(door_health_of(game.inventory.store(), at, index), Some(tile.health - 3));
        assert_eq!(game.door_state(at, index, &tile), state);
        game.positions.insert(1, (10601.0, 10380.0, 0.0));
        for id in [7, 8] {
            game.zombies.insert(nec_proto::zombie::ZombiePacket::new(id, 10603.5, 10380.5));
        }
        game.zombies.zombie_mut(7).unwrap().owner = Some(1);
        let mut state = game.door_state(at, index, &tile);
        state.0 = true;
        set_door_status(game.inventory.store_mut(), at, index, state, Some(3)).unwrap();
        assert!(!hit(&mut game));
        state.0 = false;
        set_door_status(game.inventory.store_mut(), at, index, state, None).unwrap();
        assert!(hit(&mut game));
        let terminal = game.outbox.iter().position(|m| m.kind == PacketType::SyncIsoObject
            && m.payload.get(21..25) == Some(&0_i32.to_be_bytes()[..])).expect("terminal door health");
        let removal = game.outbox.iter().position(|m| m.kind == PacketType::RemoveItemFromSquare)
            .expect("broken door removed");
        assert!(terminal < removal);
        assert!(!hit(&mut game));
        drop(game);
        let game = open();
        assert!(game.inventory.object_class_at(at.0, at.1, at.2, index).is_none_or(|class|
            !matches!(class, nec_world::ObjectClass::Door(_))));
        drop(game);
        std::fs::remove_file(save).unwrap();
    }

    #[test]
    fn zombie_thump_validates_the_whole_object_list_before_mutation() {
        let media = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
        let data = nec_game::GameData::load(&media, "Muldraugh, KY").unwrap();
        let mut game = Game::new(data.inventory(Box::new(nec_persist::MemoryStore::new()), 81));
        game.set_world(data.world.clone());
        game.load_topology(Some(&media)).unwrap();
        game.setup_m7_options("AntiCheatHit=3", None, None).unwrap();
        let login = nec_proto::Login {
            username: "tester".into(),
            password: crate::game::services::FIXTURE_VERIFIER.into(),
            client_version: "42.23.0".into(),
            auth_type: 1,
        };
        game.login_account(1, std::net::Ipv4Addr::LOCALHOST.into(), &login).unwrap();
        game.mark_services_joined(1);
        let at = (10_745, 9_412, 0);
        game.positions.insert(1, (10745.0, 9412.0, 0.0));
        let site = game.site(at).unwrap();
        let index = site.dynamic_index(0) as i32;
        let door = Object {
            id: 1, name: "Test Door".into(), sprite: site.sprites[0], health: 100, max_health: 100,
            form: Form::Thumpable {
                materials: Default::default(),
                north: false, frame: false, door: true, open: false, open_sprite: None,
                lock_key: -1, lock_code: 0, padlocked: false, entity_build: None, finish: None, container: false,
            },
        };
        game.commit_topology(at, vec![door], &[], Vec::new()).unwrap();
        for (id, x) in [(7, 10746.0), (8, 10760.0)] {
            game.zombies.insert(nec_proto::zombie::ZombiePacket::new(id, x, 9412.0));
            game.zombies.zombie_mut(id).unwrap().owner = Some(1);
        }
        let batch = |second: i32| {
            let mut out = 2_i16.to_be_bytes().to_vec();
            for (id, slot) in [(7_i16, index), (8, second)] {
                out.extend(id.to_be_bytes());
                for n in [at.0, at.1, at.2] { out.extend((n as f32).to_be_bytes()); }
                out.extend(slot.to_be_bytes());
            }
            out
        };
        game.outbox.clear();
        game.zombie_thump(1, &batch(index));
        assert_eq!(game.objects_on_site(at)[0].health, 100);
        assert!(game.topology.last_thumps.is_empty());
        assert!(!game.outbox.iter().any(|m| m.kind == PacketType::ZombieHitThumpable));
        let saved = game.inventory.store().meta("m7:accounts:v1").unwrap();
        assert!(String::from_utf8(saved).unwrap().contains("ZombieHitThumpablePacket: distance="));
        game.zombie_thump(1, &batch(index + 1));
        assert_eq!(game.objects_on_site(at)[0].health, 92);
        assert!(game.topology.last_thumps.contains_key(&7));
        assert!(game.outbox.iter().any(|m| m.kind == PacketType::ZombieHitThumpable));
    }

    #[test]
    fn bat_contacts_use_stock_door_damage_and_break_barricade_layers_separately() {
        let media = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
        let data = nec_game::GameData::load(&media, "Muldraugh, KY").unwrap();
        let mut game = Game::new(data.inventory(Box::new(nec_persist::MemoryStore::new()), 81));
        game.set_world(data.world.clone());
        game.load_topology(Some(&media)).unwrap();
        game.prepare_character(1, "builder", 0, &[], &[], &[]).unwrap();
        let at = (10_745, 9_412, 0);
        let site = game.site(at).unwrap();
        let index = site.sprites.len() as i32;
        let bat = game.inventory.catalog().lookup("Base.BaseballBat").unwrap();
        let item = game.inventory.build_item(bat, 123).unwrap();
        game.inventory.insert_item(&ContainerId::PlayerInventory { player: 1 }, item).unwrap();

        let door = Object {
            id: 1,
            name: "Test Door".into(),
            sprite: site.sprites[0],
            health: 100,
            max_health: 100,
            form: Form::Thumpable {
                materials: Default::default(),
                north: false, frame: false, door: true, open: false, open_sprite: None,
                lock_key: -1, lock_code: 0, padlocked: false, entity_build: None, finish: None, container: false,
            },
        };
        let barricade = Object {
            id: 2,
            name: "Test Barricade".into(),
            health: 40,
            max_health: 40,
            form: Form::Barricade {
                direction: 0, planks: [20, 20, 0, 0], metal_health: 0, metal_bar_health: 0,
            },
            ..door.clone()
        };
        game.commit_topology(at, vec![barricade.clone(), door.clone()], &[], Vec::new()).unwrap();

        assert!(game.hit_built_structure(1, 123, at, index + 1, 2));
        assert_eq!(game.objects_on_site(at)[1].health, 90);
        assert!(game.hit_built_structure(1, 123, at, index, 3));
        let rows = game.objects_on_site(at);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].id, 1);
        assert_eq!(rows[0].health, 90);

        let opposite = (at.0 - 1, at.1, at.2);
        for (square, id, direction) in [(at, 3, 6), (opposite, 4, 2)] {
            let mut rows = game.objects_on_site(square);
            rows.push(Object {
                id,
                health: 20,
                max_health: 20,
                form: Form::Barricade {
                    direction, planks: [20, 0, 0, 0], metal_health: 0, metal_bar_health: 0,
                },
                ..barricade.clone()
            });
            game.commit_topology(square, rows, &[], Vec::new()).unwrap();
        }
        game.positions.insert(1, (opposite.0 as f32 + 0.5, at.1 as f32 + 0.5, 0.0));
        game.outbox.clear();
        assert!(game.hit_built_structure(1, 123, at, index, 1));
        assert!(game.objects_on_site(opposite).is_empty());
        assert_eq!(game.objects_on_site(at)[1].health, 20);
        for sound in ["HitBarricadePlank", "BreakBarricadePlank"] {
            assert!(game.outbox.iter().any(|message| {
                message.target == Target::Player(1)
                    && message.kind == PacketType::PlayWorldSound
                    && message.payload.windows(sound.len()).any(|window| window == sound.as_bytes())
            }), "{sound}");
        }
        game.tick_sounds(game.now_ms());
        assert!(game.outbox.iter().any(|message| {
            message.kind == PacketType::WorldSoundPacket
                && message.payload[0..4] == opposite.0.to_be_bytes()
                && message.payload[12..16] == 20_i32.to_be_bytes()
                && message.payload[16..20] == 20_i32.to_be_bytes()
                && message.payload[25..29] == 15.0_f32.to_be_bytes()
        }));
        assert!(game.hit_built_structure(1, 123, at, index, 2));
        assert_eq!(game.objects_on_site(at).len(), 1);
        assert_eq!(game.objects_on_site(at)[0].health, 85);
    }

    #[test]
    fn lethal_crate_damage_moves_existing_items_to_the_floor_across_reload() {
        let media = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
        let data = nec_game::GameData::load(&media, "Muldraugh, KY").unwrap();
        let save =
            std::env::temp_dir().join(format!("necrod-crate-damage-{}.db", std::process::id()));
        let open = || {
            let store = nec_persist::SqliteStore::open(&save).unwrap();
            let mut game = Game::new(data.inventory(Box::new(store), 81));
            game.set_world(data.world.clone());
            game.load_topology(Some(&media)).unwrap();
            game
        };
        let mut game = open();
        game.prepare_character(1, "builder", 0, &[], &[], &[]).unwrap();
        let at = (10_745, 9_412, 0);
        let site = game.site(at).unwrap();
        let index = site.sprites.len();
        for actor in [1, 2] {
            game.positions.insert(actor, (10_745.5, 9_412.5, 0.0));
        }
        let row = Object {
            id: 1,
            name: "Test Crate".into(),
            sprite: site.sprites[0],
            health: 100,
            max_health: 100,
            form: Form::Thumpable {
                materials: Default::default(),
                north: false,
                frame: false,
                door: false,
                open: false,
                open_sprite: None,
                lock_key: -1,
                lock_code: 0,
                padlocked: false, entity_build: None, finish: None,
                container: true,
            },
        };
        let mut second = Object {
            id: 2,
            ..row.clone()
        };
        let Form::Thumpable { materials, .. } = &mut second.form else { unreachable!() };
        materials.insert("Base.Plank".into(), 4);
        materials.insert("Base.Nails".into(), 4);
        game.commit_topology(at, vec![row, second], &[], Vec::new())
            .unwrap();
        let container = ContainerId::ObjectContainer {
            x: at.0,
            y: at.1,
            z: 0,
            index: index as i16,
            container_index: 0,
        };
        let floor = ContainerId::Floor {
            x: at.0,
            y: at.1,
            z: 0,
            squares: Vec::new(),
        };
        let make = |name, id| {
            let registry = game.inventory.catalog().lookup(name).unwrap();
            game.inventory.build_item(registry, id).unwrap()
        };
        let existing = make("Base.Saw", 410_001);
        let plank = make("Base.Plank", 410_002);
        let bag = make("Base.Bag_Schoolbag", 410_003);
        let mut tail = bag.bag().unwrap();
        tail.contents.items.push(make("Base.Nails", 410_004));
        let bag = bag.with_bag(&tail).unwrap();
        game.inventory
            .insert_item(&floor, existing.clone())
            .unwrap();
        for item in [&plank, &bag] {
            game.inventory
                .insert_item(&container, item.clone())
                .unwrap();
        }

        let axe = game.inventory.catalog().lookup("Base.Axe").unwrap();
        let item = game.inventory.build_item(axe, 123).unwrap();
        game.inventory.insert_item(&ContainerId::PlayerInventory { player: 1 }, item).unwrap();
        assert!(game.hit_built_structure(1, 123, at, index as i32, 1));
        assert_eq!(game.objects_on_site(at)[0].health, 65);
        assert!(game.damage_topology(at, index as i32, 4));
        assert_eq!(game.objects_on_site(at)[0].health, 61);
        assert_eq!(game.inventory.items_in(&floor).unwrap(), [existing.clone()]);
        game.outbox.clear();
        assert!(game.damage_topology(at, index as i32, 61));
        let expected = [existing, plank.clone(), bag.clone()];
        assert_eq!(game.inventory.items_in(&floor).unwrap(), expected);
        assert_eq!(game.objects_on_site(at)[0].id, 2);
        assert!(game
            .inventory
            .store()
            .meta("m8:built-container:1")
            .is_none());
        for actor in [1, 2] {
            let events: Vec<_> = game
                .outbox
                .iter()
                .filter(|event| {
                    event.target == Target::Player(actor)
                        && matches!(
                            event.kind,
                            PacketType::RemoveItemFromSquare | PacketType::AddItemToMap
                        )
                })
                .collect();
            assert_eq!(events.len(), 3);
            assert_eq!(events[0].kind, PacketType::RemoveItemFromSquare);
            for (offset, (event, item)) in events[1..].iter().zip([&plank, &bag]).enumerate() {
                let packet = nec_proto::world_item::AddItemToMap::decode(&event.payload).unwrap();
                assert_eq!(packet.object_index as usize, index + 2 + offset);
                assert_eq!(&packet.object.item, item);
            }
        }
        drop(game);
        let mut reloaded = open();
        assert_eq!(reloaded.inventory.items_in(&floor).unwrap(), expected);
        assert_eq!(reloaded.objects_on_site(at)[0].id, 2);
        // Repeated damage on the saved second crate must award each
        // surviving construction input once, alongside the first contents.
        reloaded.bite_rng = nec_game::loot::Rng::new(73);
        let mut rolls = nec_game::loot::Rng::new(73);
        let mut salvage = Vec::new();
        for name in ["Base.Nails", "Base.Plank"] {
            let registry = reloaded.inventory.catalog().lookup(name).unwrap();
            salvage.extend((0..4).filter(|_| rolls.below(2) != 0).map(|_| registry));
        }
        assert!(!salvage.is_empty() && salvage.len() < 8);
        assert!(reloaded.damage_topology(at, index as i32, 100));
        assert!(!reloaded.damage_topology(at, index as i32, 100));
        let items = reloaded.inventory.items_in(&floor).unwrap();
        assert_eq!(&items[..3], &expected);
        assert_eq!(items[3..].iter().map(ItemRecord::registry_id).collect::<Vec<_>>(), salvage);
        drop(reloaded);
        let mut saved = open();
        assert_eq!(saved.inventory.items_in(&floor).unwrap(), items);
        assert!(saved.objects_on_site(at).is_empty());
        drop(saved);
        std::fs::remove_file(save).unwrap();
    }

    #[test]
    fn leather_racks_build_at_authored_sizes_with_native_anchor_processor_and_footprint_removal() {
        use nec_persist::Store;
        let assets = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
        let data = nec_game::GameData::load(&assets, "Muldraugh, KY").unwrap();
        // (entity, tag, anim, [(face master sprite, tile count, size w x h)])
        let racks = [
            ("DryingRackLarge", "DryLeatherLarge", "Untie_High",
                [("crafted_05_81", 4), ("crafted_05_86", 4)]),
            ("DryingRackMedium", "DryLeatherMedium", "Untie_Mid",
                [("crafted_05_108", 2), ("crafted_05_111", 2)]),
            ("DryingRackSmall", "DryLeatherSmall", "Untie_Low",
                [("crafted_05_74", 1), ("crafted_05_75", 1)]),
        ];
        let sprite_config = |name: &str| {
            nec_game::dictionary::SPRITE_CONFIGS.iter().find(|entry| entry.0 == name).unwrap().1
        };
        let overlay = |name: &str| {
            nec_game::dictionary::RACK_OVERLAYS.iter().find(|entry| entry.0 == name).unwrap().1
        };
        for (number, (name, tag, anim, faces)) in racks.into_iter().enumerate() {
            for (face, count) in faces {
                let mut game = Game::new(data.inventory(Box::new(nec_persist::MemoryStore::new()), 90 + number as u64));
                game.set_world(data.world.clone());
                game.load_topology(Some(&assets)).unwrap();
                game.prepare_character(1, "builder", 0, &[], &[], &[]).unwrap();
                game.slots.insert(1, 0);
                game.bodies.get_mut(&1).unwrap().condition.add_skill_xp("Woodwork", 5000.0);
                let at = (10_759, 9_426, 0);
                game.positions.insert(1, (10_759.5, 9_426.5, 0.0));
                let bag = ContainerId::PlayerInventory { player: 1 };
                let recipe = game.topology.recipes[name].clone();
                assert_eq!(recipe.kind, Kind::DryingRack, "{name}");
                assert_eq!(recipe.footprint.len(), 2, "{name} has both authored faces");
                let mut id = 1;
                for material in &recipe.materials {
                    let item = match (&material.tag, material.alternatives.first()) {
                        (_, Some(item)) => item.as_str(),
                        (Some(tag), None) if tag.contains("hammer") => "Base.Hammer",
                        _ => "Base.Saw",
                    };
                    let registry = game.inventory.catalog().lookup(item).unwrap();
                    for _ in 0..material.count {
                        let built = game.inventory.build_item(registry, id).unwrap();
                        game.inventory.insert_item(&bag, built).unwrap();
                        id += 1;
                    }
                }
                let sprite = game.map.as_ref().unwrap().tiles().sprite_id(face).unwrap();
                let job = BuildJob {
                    actor: 1,
                    id: 1,
                    at,
                    recipe: name.into(),
                    north: false,
                    sprite,
                    open_sprite: None,
                    due: 0,
                    material_sources: vec![bag.clone()],
                    entity_recipe: false,
                    special: None,
                };
                game.check_build(&job).unwrap_or_else(|error| panic!("{name} {face}: {error}"));
                game.finish_build(&job).unwrap_or_else(|error| panic!("{name} {face}: {error}"));
                let shape = &recipe.footprint[face];
                assert_eq!(shape.len(), count, "{name} {face}");
                for (index, tile) in shape.iter().enumerate() {
                    let square = (at.0 + tile.dx, at.1 + tile.dy, 0);
                    let [row]: [Object; 1] = game.objects_on_site(square).try_into().unwrap();
                    assert_eq!(Some(row.sprite), game.map.as_ref().unwrap().tiles().sprite_id(&tile.sprite));
                    assert!(matches!(&row.form, Form::DryingRack { master, origin, .. } if *master == (index == 0) && *origin == at));
                    let site = timed_action::ObjectRef {
                        x: square.0,
                        y: square.1,
                        z: 0,
                        index: game.site(square).unwrap().sprites.len() as i16,
                    };
                    // Only the master tile anchors the resource and the loaded processor.
                    assert_eq!(game.drying_tag(site), (index == 0).then_some(tag), "{name} {face} {index}");
                    if index == 0 {
                        assert_eq!(game.drying_capacity(site), 1);
                    }
                    let ObjectBody::Custom { class: 18, special: true, header: 0x44, body } = row.body(None) else {
                        panic!("expected native rack tile");
                    };
                    let mut reader = Reader::new(&body);
                    assert_eq!(reader.u8().unwrap(), 8);
                    assert_eq!(reader.utf().unwrap(), name);
                    assert_eq!(reader.i16().unwrap(), 4096);
                    let mut components = vec![];
                    for _ in 0..reader.u8().unwrap() {
                        let len = reader.i32().unwrap() as usize;
                        let component = reader.take(len).unwrap();
                        let kind = i16::from_be_bytes(component[..2].try_into().unwrap());
                        let contains = |text: &str| component.windows(text.len()).any(|part| part == text.as_bytes());
                        match kind {
                            3 => {
                                assert_eq!(i16::from_be_bytes(component[4..6].try_into().unwrap()), sprite_config(&format!("Base.{name}")));
                                assert_eq!(component[14], u8::from(index == 0));
                            }
                            22 => {
                                assert!(contains(&tag.to_ascii_lowercase()), "{name} processor tag");
                                assert!(contains(anim), "{name} processor animation");
                            }
                            24 => assert_eq!(i16::from_be_bytes(component[4..6].try_into().unwrap()), overlay(&format!("Base.{name}"))),
                            _ => {}
                        }
                        components.push(kind);
                    }
                    assert_eq!(
                        components,
                        if index == 0 { vec![3, 11, 18, 22, 24, 20, 25, 9] } else { vec![3, 9] }
                    );
                }
                // The rack and its processor reload from the saved squares.
                let mut store = nec_persist::MemoryStore::new();
                for tile in shape {
                    let key = square_key((at.0 + tile.dx, at.1 + tile.dy, 0));
                    store.commit(&[StoreWrite::put(key.clone(), game.inventory.store().get(&key).unwrap())]).unwrap();
                }
                let mut reopened = Game::new(data.inventory(Box::new(store), 95));
                reopened.set_world(data.world.clone());
                reopened.load_topology(Some(&assets)).unwrap();
                for tile in shape {
                    let square = (at.0 + tile.dx, at.1 + tile.dy, 0);
                    assert_eq!(reopened.objects_on_site(square)[0].body(None), game.objects_on_site(square)[0].body(None));
                }
                // Destroying any tile removes exactly the authored footprint.
                let last = shape.last().unwrap();
                let target = (at.0 + last.dx, at.1 + last.dy, 0);
                let index = game.site(target).unwrap().sprites.len() as i32;
                assert!(game.damage_topology(target, index, 1000), "{name} {face}");
                for tile in shape {
                    assert!(game.objects_on_site((at.0 + tile.dx, at.1 + tile.dy, 0)).is_empty());
                }
            }
        }
    }

    #[test]
    fn full_grain_rack_combines_primary_stone_hammer_and_recipe_wear_once() {
        let assets = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
        let data = nec_game::GameData::load(&assets, "Muldraugh, KY").unwrap();
        let (store, fail_next) = nec_game::fixtures::store_with_failure_injection(Box::new(
            nec_persist::MemoryStore::new(),
        ));
        let mut game = Game::new(data.inventory(store, 81));
        game.set_world(data.world.clone());
        game.load_topology(Some(&assets)).unwrap();
        game.prepare_character(1, "builder", 0, &[], &[], &[]).unwrap();
        game.slots.insert(1, 0);
        game.bodies.get_mut(&1).unwrap().condition.set_skill_level("Woodwork", 1);
        game.positions.insert(1, (10759.5, 9426.5, 0.0));
        let bag = ContainerId::PlayerInventory { player: 1 };
        for (name, ids) in [
            ("Base.HammerStone", 1..=1), ("Base.Saw", 2..=2), ("Base.LongStick", 3..=8),
            ("Base.Nails", 9..=10), ("Base.Twine", 11..=12),
        ] {
            let reg = game.inventory.catalog().lookup(name).unwrap();
            for id in ids {
                let mut item = game.inventory.build_item(reg, id).unwrap();
                if name == "Base.Twine" {
                    item = item.with_uses(5).unwrap();
                }
                game.inventory.insert_item(&bag, item).unwrap();
            }
        }
        let job = BuildJob {
            actor: 1, id: 1, at: (10759, 9426, 0), recipe: "Drying_Rack".into(), north: false,
            sprite: game.map.as_ref().unwrap().tiles().sprite_id("vegetation_drying_01_17").unwrap(),
            open_sprite: None, due: 0, material_sources: vec![bag.clone()], entity_recipe: false, special: None,
        };
        let selected = game.check_build(&job).unwrap();
        assert_eq!(selected.tools.iter().map(|t| t.wear_multiplier).collect::<Vec<_>>(), [Some(6), Some(3)]);
        // One in five before the recipe, then head, handle and saw at skill 1.
        let seed = (0..1_000_000).find(|&seed| {
            let mut rng = nec_game::loot::Rng::new(seed);
            rng.below(5) == 0 && rng.below(31) != 0 && rng.below(31) == 0 && rng.below(31) == 0
        }).unwrap();
        let mut rng = nec_game::loot::Rng::new(seed);
        game.hands.insert(1, (-1, 1));
        assert!(game.held_stone_hammer_wear(1, &mut rng).unwrap().is_none());
        game.hands.insert(1, (1, -1));
        let mut precheck = Vec::new();
        let recipe = game.topology.recipes["Drying_Rack"].clone();
        game.stage_build_tool_wear(1, &recipe, vec![], &mut precheck, &mut rng).unwrap();
        assert_eq!(precheck[0].insert.as_ref().unwrap().condition(), Some(4));
        let before = game.inventory.items_in(&bag).unwrap();
        game.craft_wear_rng = nec_game::loot::Rng::new(seed);
        game.outbox.clear();
        fail_next();
        assert!(game.finish_build(&job).is_err());
        assert_eq!(game.inventory.items_in(&bag).unwrap(), before);
        assert!(game.objects_on_site(job.at).is_empty());
        assert!(!game.outbox.iter().any(|p| p.kind == PacketType::SyncItemFields));
        game.finish_build(&job).unwrap();
        let left = game.inventory.items_in(&bag).unwrap();
        assert_eq!(left.len(), 3);
        let hammer = left.iter().find(|i| i.id() == 1).unwrap();
        assert_eq!(hammer.condition(), Some(3));
        assert_eq!(left.iter().find(|i| i.id() == 2).unwrap().condition(), Some(9));
        assert_eq!(left.iter().find(|i| i.id() > 2).unwrap().base_fields().unwrap().uses, Some(2));
        let sync = hammer.weapon_field_sync(1, &bag, 5, 2.0, 8, None).unwrap();
        assert_eq!(game.outbox.iter().filter(|p| p.kind == PacketType::SyncItemFields && p.payload == sync).count(), 1);
    }

    #[test]
    fn captured_grain_rack_build_commits_four_tiles_and_materials_together() {
        use nec_persist::Store;
        let assets = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
        let data = nec_game::GameData::load(&assets, "Muldraugh, KY").unwrap();
        let (store, fail_next) = nec_game::fixtures::store_with_failure_injection(Box::new(
            nec_persist::MemoryStore::new(),
        ));
        let mut game = Game::new(data.inventory(store, 81));
        game.set_world(data.world.clone());
        game.load_topology(Some(&assets)).unwrap();
        game.prepare_character(1, "builder", 0, &[], &[], &[])
            .unwrap();
        game.slots.insert(1, 0);
        let at = (10_759, 9_426, 0);
        game.positions.insert(1, (10_759.5, 9_426.5, 0.0));
        let bag = ContainerId::PlayerInventory { player: 1 };
        let sticks = game.inventory.catalog().lookup("Base.LongStick").unwrap();
        let twine = game.inventory.catalog().lookup("Base.Twine").unwrap();
        for id in 1..=6 {
            let item = game.inventory.build_item(sticks, id).unwrap();
            game.inventory.insert_item(&bag, item).unwrap();
        }
        for id in [12, 13] {
            let item = game
                .inventory
                .build_item(twine, id)
                .unwrap()
                .with_uses(5)
                .unwrap();
            game.inventory.insert_item(&bag, item).unwrap();
        }
        let hex = concat!(
            "0101000046281c004613480000000000000000000000030100045479706501001049534275696c6449736f456e74697479",
            "0100044e616d6501001253696d706c655f447279696e675f5261636b010009417267756d656e74730400000004010009",
            "6368617261637465720800000001000a6f626a656374496e666f12001253696d706c655f447279696e675f5261636b",
            "0100076e53707269746502400800000000000001000a636f6e7461696e6572731a00000003090700000908000048bd550b0900"
        );
        let request: Vec<_> = (0..hex.len())
            .step_by(2)
            .map(|i| u8::from_str_radix(&hex[i..i + 2], 16).unwrap())
            .collect();
        let coords = [
            (at.0, at.1, 0),
            (at.0, at.1 + 1, 0),
            (at.0 + 1, at.1, 0),
            (at.0 + 1, at.1 + 1, 0),
        ];
        assert!(game.topology.recipes.contains_key("Simple_Drying_Rack"));
        let large = &game.topology.recipes["Drying_Rack"];
        assert_eq!(large.footprint.len(), 2);
        assert_eq!(large.carpentry, 1);
        assert_eq!(large.materials.len(), 5);
        assert!(
            timed_action::arguments(&request[19..]).is_ok(),
            "{:?}",
            timed_action::arguments(&request[19..])
        );
        let parsed = game
            .build_request(1, 1, &mut Reader::new(&request[4..]))
            .expect("captured rack request");
        game.check_build(&parsed)
            .expect("stock rack build conditions");
        let blocker = Object {
            id: 30,
            name: "Footprint blocker".into(),
            sprite: 298222,
            health: 100,
            max_health: 100,
            form: Form::Fixture {
                class: 18,
                special: true,
                header: 0,
                body: Vec::new(),
            },
        };
        game.commit_topology(coords[3], vec![blocker], &[], vec![])
            .unwrap();
        game.on_build_action(1, &request);
        assert_eq!(game.outbox.last().unwrap().payload[..2], [1, 0]);
        assert!(game.objects_on_site(at).is_empty());
        assert_eq!(game.inventory.items_in(&bag).unwrap().len(), 8);
        game.commit_topology(coords[3], vec![], &[], vec![])
            .unwrap();
        game.on_build_action(1, &request);
        assert_eq!(game.outbox.last().unwrap().payload[..2], [1, 2]);
        fail_next();
        game.tick_topology(u64::MAX);
        assert_eq!(game.outbox.last().unwrap().payload[..2], [1, 0]);
        assert!(coords.iter().all(|&at| game.objects_on_site(at).is_empty()));
        assert_eq!(game.inventory.items_in(&bag).unwrap().len(), 8);
        game.on_build_action(1, &request);
        assert_eq!(game.outbox.last().unwrap().payload[..2], [1, 2]);
        game.tick_topology(u64::MAX);
        assert_eq!(game.outbox.last().unwrap().payload[..2], [1, 3]);
        let left = game.inventory.items_in(&bag).unwrap();
        assert_eq!(left.len(), 1);
        assert_eq!(left[0].registry_id(), twine);
        assert_eq!(left[0].base_fields().unwrap().uses, Some(2));

        let mut store = nec_persist::MemoryStore::new();
        let tile_ids = [298222, 298220, 298223, 298221];
        for (i, (&at, sprite)) in coords.iter().zip(tile_ids).enumerate() {
            let [row]: [Object; 1] = game.objects_on_site(at).try_into().unwrap();
            assert_eq!(row.sprite, sprite);
            assert!(matches!(row.form, Form::DryingRack { master, .. } if master == (i == 0)));
            let site = timed_action::ObjectRef {
                x: at.0,
                y: at.1,
                z: 0,
                index: game.site(at).unwrap().sprites.len() as i16,
            };
            assert_eq!(game.drying_tag(site), (i == 0).then_some("DryingRackGrain"));
            let ObjectBody::Custom {
                class: 18,
                special: true,
                header: 0x44,
                body,
            } = row.body(None)
            else {
                panic!("expected native rack tile");
            };
            let mut reader = Reader::new(&body);
            assert_eq!(reader.u8().unwrap(), 8);
            assert_eq!(reader.utf().unwrap(), "Simple_Drying_Rack");
            assert_eq!(reader.i16().unwrap(), 4096);
            let count = reader.u8().unwrap();
            let mut components = vec![];
            for _ in 0..count {
                let len = reader.i32().unwrap() as usize;
                let component = reader.take(len).unwrap();
                components.push(i16::from_be_bytes(component[..2].try_into().unwrap()));
                if components.last() == Some(&3) {
                    assert_eq!(component[2..6], [1, 1, 0, 198]);
                    assert_eq!(component[14], u8::from(i == 0));
                }
            }
            assert_eq!(
                components,
                if i == 0 {
                    vec![3, 11, 18, 22, 24, 20, 25, 9]
                } else {
                    vec![3, 9]
                }
            );
            let key = square_key(at);
            store
                .commit(&[StoreWrite::put(
                    key.clone(),
                    game.inventory.store().get(&key).unwrap(),
                )])
                .unwrap();
        }
        let mut reopened = Game::new(data.inventory(Box::new(store), 82));
        reopened.set_world(data.world.clone());
        reopened.load_topology(Some(&assets)).unwrap();
        for (&at, sprite) in coords.iter().zip(tile_ids) {
            assert_eq!(reopened.objects_on_site(at)[0].sprite, sprite);
        }
        let master = game.objects_on_site(at)[0].id;
        let target = coords[3];
        let target_index = game.site(target).unwrap().sprites.len() as i32;
        let corn = game.inventory.catalog().lookup("Base.Corn").unwrap();
        let seed = game.inventory.catalog().lookup("Base.CornSeed").unwrap();
        let input = game.inventory.build_item(corn, 9100).unwrap();
        let output = game.inventory.build_item(seed, 9101).unwrap();
        let in_progress = game.inventory.build_item(corn, 9102).unwrap();
        let rack = game.save_test_rack_contents(master, input, output, in_progress);
        fail_next();
        assert!(!game.damage_topology(target, target_index, 1000));
        assert!(coords.iter().all(|&at| game.objects_on_site(at).len() == 1));
        assert!(game.inventory.store().get(&rack).is_some());
        let floor = ContainerId::Floor {
            x: at.0,
            y: at.1,
            z: 0,
            squares: Vec::new(),
        };
        let before = game.inventory.items_in(&floor).unwrap();
        assert!(game.damage_topology(target, target_index, 1000));
        assert!(coords.iter().all(|&at| game.objects_on_site(at).is_empty()));
        assert!(game.inventory.store().get(&rack).is_none());
        let after = game.inventory.items_in(&floor).unwrap();
        assert_eq!(after.len(), before.len() + 3);
        for id in 9100..=9102 {
            assert_eq!(after.iter().filter(|item| item.id() == id).count(), 1);
        }

        use nec_game::vehicle_content::{Script, Spawn, VehicleContent};
        let mut content = VehicleContent::default();
        let script = "Base.CarNormal".to_owned();
        content.scripts.insert(
            script.clone(),
            Script {
                name: script.clone(),
                extents: [0.8, 1.0, 0.8],
                ..Default::default()
            },
        );
        let chunk = (target.0.div_euclid(8), target.1.div_euclid(8));
        content.spawns.insert(
            chunk,
            vec![Spawn {
                key: "rack-vehicle".into(),
                script,
                position: [target.0 as f32 + 0.5, target.1 as f32 + 0.5, 0.0],
                facing_east: false,
            }],
        );
        game.set_vehicle_content(
            std::sync::Arc::new(content),
            crate::game::VehicleRules::default().overlay("VehicleEasyUse=true\nCarSpawnRate=5"),
        )
        .unwrap();
        game.vehicle_chunk(1, chunk.0, chunk.1);
        assert!(!game.vehicle_intersects_square(at));
        assert!(game.vehicle_intersects_square(target));
        assert!(matches!(
            game.build_footprint(&parsed, &game.topology.recipes["Simple_Drying_Rack"]),
            Err("construction footprint is blocked")
        ));
    }

    #[test]
    fn stock_herb_racks_load_and_simple_herb_rack_builds_natively() {
        let assets = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
        let data = nec_game::GameData::load(&assets, "Muldraugh, KY").unwrap();
        let mut game = Game::new(data.inventory(Box::new(nec_persist::MemoryStore::new()), 81));
        game.set_world(data.world.clone());
        game.load_topology(Some(&assets)).unwrap();
        // Authored footprints (S 1x2, E 2x1), materials, skill and overlay styles.
        let herb = &game.topology.recipes["Herb_Drying_Rack"];
        assert_eq!(herb.footprint.len(), 2);
        assert_eq!((herb.carpentry, herb.materials.len()), (1, 6));
        assert!(herb.overlay_variant("Rose", 100).is_some());
        let simple = &game.topology.recipes["Simple_Herb_Drying_Rack"];
        assert_eq!((simple.carpentry, simple.materials.len()), (0, 2));
        assert_eq!(simple.footprint["vegetation_drying_01_224"].len(), 2);
        assert!(simple.overlay_variant("Habanero", 50).is_some());

        game.prepare_character(1, "builder", 0, &[], &[], &[]).unwrap();
        game.slots.insert(1, 0);
        let at = (10_759, 9_426, 0);
        game.positions.insert(1, (10_759.5, 9_426.5, 0.0));
        let bag = ContainerId::PlayerInventory { player: 1 };
        let sticks = game.inventory.catalog().lookup("Base.LongStick").unwrap();
        let twine = game.inventory.catalog().lookup("Base.Twine").unwrap();
        for id in 1..=4 {
            let item = game.inventory.build_item(sticks, id).unwrap();
            game.inventory.insert_item(&bag, item).unwrap();
        }
        let item = game.inventory.build_item(twine, 12).unwrap().with_uses(5).unwrap();
        game.inventory.insert_item(&bag, item).unwrap();
        let mut request = vec![3, 1, 0, 0];
        for coord in [at.0, at.1, at.2] {
            request.extend_from_slice(&(coord as f32).to_be_bytes());
        }
        request.extend([0, 0, 0]);
        put_i32(&mut request, 3);
        for (key, value) in [("Type", "ISBuildIsoEntity"), ("Name", "Simple_Herb_Drying_Rack")] {
            request.push(1);
            put_utf(&mut request, key);
            request.push(1);
            put_utf(&mut request, value);
        }
        request.push(1);
        put_utf(&mut request, "Arguments");
        request.push(4);
        put_i32(&mut request, 2);
        request.push(1);
        put_utf(&mut request, "objectInfo");
        request.push(18);
        put_utf(&mut request, "Simple_Herb_Drying_Rack");
        request.push(1);
        put_utf(&mut request, "nSprite");
        request.push(2);
        request.extend_from_slice(&3.0f64.to_be_bytes());
        game.on_build_action(1, &request);
        assert_eq!(game.outbox.last().unwrap().payload[..2], [3, 2]);
        game.tick_topology(u64::MAX);
        assert_eq!(game.outbox.last().unwrap().payload[..2], [3, 3]);
        for (number, sprite) in ["vegetation_drying_01_224", "vegetation_drying_01_225"].into_iter().enumerate() {
            let tile = (at.0 + number as i32, at.1, 0);
            let [row]: [Object; 1] = game.objects_on_site(tile).try_into().unwrap();
            assert_eq!(row.name, "Simple_Herb_Drying_Rack");
            assert_eq!(Some(row.sprite), data.world.tiles().sprite_id(sprite));
            assert!(matches!(row.form, Form::DryingRack { master, .. } if master == (number == 0)));
        }
        let site = timed_action::ObjectRef {
            x: at.0,
            y: at.1,
            z: 0,
            index: game.site(at).unwrap().sprites.len() as i16,
        };
        assert_eq!(game.drying_tag(site), Some("DryingRackHerb"));
        assert_eq!(game.drying_capacity(site), 20);
        let left = game.inventory.items_in(&bag).unwrap();
        assert_eq!(left.len(), 1);
        // Four of five uses spent; a single remaining use is the unserialised default.
        assert!(matches!(left[0].base_fields().unwrap().uses, None | Some(1)));
        assert_eq!(left[0].registry_id(), twine);

        // Removing the original floor must be the last index change.
        // The client refreshes entity IDs on removal, not on remote insert.
        game.topology.legacy_woodwork.insert("builder".into(), 10000);
        for name in ["Base.Hammer", "Base.Plank", "Base.Nails"] {
            let registry = game.inventory.catalog().lookup(name).unwrap();
            let id = game.inventory.allocate_container_id();
            let item = game.inventory.build_item(registry, id).unwrap();
            game.inventory.insert_item(&bag, item).unwrap();
        }
        let job = BuildJob {
            actor: 1, id: 4, at,
            recipe: "WoodFloorLvl1".into(),
            sprite: data.world.tiles().sprite_id("carpentry_02_58").unwrap(),
            north: false, open_sprite: None, due: 0,
            material_sources: vec![bag.clone()], entity_recipe: false, special: None,
        };
        game.outbox.clear();
        game.finish_build(&job).unwrap();
        let updates: Vec<_> = game.outbox.iter()
            .filter(|m| m.target == Target::Player(1))
            .map(|m| m.kind)
            .filter(|k| matches!(k, PacketType::AddItemToMap | PacketType::RemoveItemFromSquare))
            .collect();
        assert!(updates.ends_with(&[PacketType::AddItemToMap, PacketType::RemoveItemFromSquare]));
        let index = game.site(at).unwrap().sprites.len() as i16;
        assert_eq!(game.drying_tag(timed_action::ObjectRef { index, ..site }), Some("DryingRackHerb"));
    }

    #[test]
    fn workstation_build_actions_place_registered_hand_press_and_quern() {
        use nec_game::fixtures::store_with_failure_injection;

        let media = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
        let data = nec_game::GameData::load(&media, "Muldraugh, KY").unwrap();
        let (store, fail_next) =
            store_with_failure_injection(Box::new(nec_persist::MemoryStore::new()));
        let mut game = Game::new(data.inventory(store, 81));
        game.set_world(data.world.clone());
        game.load_topology(Some(&media)).unwrap();
        game.prepare_character(1, "builder", 0, &[], &[], &[]).unwrap();
        game.slots.insert(1, 0);
        let at = (10_760, 9_426, 0);
        let quern_at = (at.0 + 1, at.1, at.2);
        game.positions.insert(1, (10_760.5, 9_426.5, 0.0));
        let bag = ContainerId::PlayerInventory { player: 1 };
        for (name, count) in [
            ("Base.Hammer", 1), ("Base.Plank", 4), ("Base.Nails", 4),
            ("Base.StoneWheel", 1), ("Base.StoneWheelSmall", 2), ("Base.Handle", 1),
        ] {
            let registry = game.inventory.catalog().lookup(name).unwrap();
            for _ in 0..count {
                let id = game.inventory.allocate_container_id();
                let item = game.inventory.build_item(registry, id).unwrap();
                game.inventory.insert_item(&bag, item).unwrap();
            }
        }
        let request = |name: &str, (x, y, z): At, rotation: f64| {
            let mut bytes = vec![3, 1, 0, 0];
            for coord in [x, y, z] {
                bytes.extend_from_slice(&(coord as f32).to_be_bytes());
            }
            bytes.extend([0, 0, 0]); // Legacy north and empty sprite.
            put_i32(&mut bytes, 3);
            bytes.push(1);
            put_utf(&mut bytes, "Type");
            bytes.push(1);
            put_utf(&mut bytes, "ISBuildIsoEntity");
            bytes.push(1);
            put_utf(&mut bytes, "Name");
            bytes.push(1);
            put_utf(&mut bytes, name);
            bytes.push(1);
            put_utf(&mut bytes, "Arguments");
            bytes.push(4);
            put_i32(&mut bytes, 2);
            bytes.push(1);
            put_utf(&mut bytes, "objectInfo");
            bytes.push(18);
            put_utf(&mut bytes, name);
            bytes.push(1);
            put_utf(&mut bytes, "nSprite");
            bytes.push(2);
            bytes.extend_from_slice(&rotation.to_be_bytes());
            bytes
        };
        let press = request("Hand_Press", at, 3.0);
        let recipe = &game.topology.recipes["Hand_Press"];
        assert_eq!(recipe.materials[0].wear_multiplier, Some(6));
        let hammer_registry = game.inventory.catalog().lookup("Base.Hammer").unwrap();
        let hammer = game
            .inventory
            .items_in(&bag)
            .unwrap()
            .into_iter()
            .find(|item| item.registry_id() == hammer_registry)
            .unwrap();
        game.hands.insert(1, (hammer.id(), -1));
        game.bodies
            .get_mut(&1)
            .unwrap()
            .condition
            .set_skill_level("Maintenance", 2);
        let seed = (0..1_000_000)
            .find(|&seed| {
                let mut rng = nec_game::loot::Rng::new(seed);
                rng.below(362) == 0 && rng.below(182) == 0
            })
            .unwrap();
        game.craft_wear_rng = nec_game::loot::Rng::new(seed);
        let before = game.inventory.items_in(&bag).unwrap();
        game.on_build_action(1, &press);
        assert_eq!(game.outbox.last().unwrap().payload[..2], [3, 2]);
        game.outbox.clear();
        fail_next();
        game.tick_topology(u64::MAX);
        assert_eq!(game.outbox.last().unwrap().payload[..2], [3, 0]);
        assert!(game.objects_on_site(at).is_empty());
        assert_eq!(game.inventory.items_in(&bag).unwrap(), before);
        assert_eq!(game.craft_wear_rng.clone().below(362), 0);
        assert!(!game
            .outbox
            .iter()
            .any(|packet| packet.kind == PacketType::SyncItemFields));

        game.on_build_action(1, &press);
        assert_eq!(game.outbox.last().unwrap().payload[..2], [3, 2]);
        game.tick_topology(u64::MAX);
        assert_eq!(game.outbox.last().unwrap().payload[..2], [3, 3]);
        let worn = game
            .inventory
            .items_in(&bag)
            .unwrap()
            .into_iter()
            .find(|item| item.id() == hammer.id())
            .unwrap();
        assert_eq!(worn.condition(), Some(9));
        assert!(worn
            .weapon_attributes()
            .unwrap()
            .contains(&(1, 9i32.to_be_bytes())));
        assert_eq!(game.hands.get(&1), Some(&(hammer.id(), -1)));
        let sync = worn.weapon_field_sync(1, &bag, 10, 1.5, 9, None).unwrap();
        assert!(game
            .outbox
            .iter()
            .any(|packet| packet.kind == PacketType::SyncItemFields && packet.payload == sync));
        let mut expected = nec_game::loot::Rng::new(seed);
        expected.below(362);
        expected.below(182);
        assert_eq!(
            game.craft_wear_rng.clone().below(u32::MAX),
            expected.below(u32::MAX)
        );

        let quern = request("Stone_Quern", quern_at, 2.0);
        game.on_build_action(1, &quern);
        assert_eq!(game.outbox.last().unwrap().payload[..2], [3, 0]);
        game.bodies.get_mut(&1).unwrap().condition.set_skill_level("Masonry", 1);
        game.on_build_action(1, &quern);
        assert_eq!(game.outbox.last().unwrap().payload[..2], [3, 2]);
        fail_next();
        game.tick_topology(u64::MAX);
        assert_eq!(game.outbox.last().unwrap().payload[..2], [3, 0]);
        assert!(game.objects_on_site(quern_at).is_empty());
        assert_eq!(game.inventory.items_in(&bag).unwrap().len(), 5);
        game.on_build_action(1, &quern);
        game.tick_topology(u64::MAX);
        assert_eq!(game.outbox.last().unwrap().payload[..2], [3, 3]);
        assert_eq!(game.inventory.items_in(&bag).unwrap().len(), 1);
        assert!(game.bodies[&1].condition.other_skill_xp["Masonry"] > 75.0);

        let mut restart = nec_persist::MemoryStore::new();
        for (at, name, sprite, style, query) in [
            (at, "Hand_Press", "crafted_01_73", "ES_Hand_Press", "HandPress"),
            (quern_at, "Stone_Quern", "crafted_02_40", "ES_Stone_Quern", "Stone_Quern"),
        ] {
            let row = &game.topology.squares[&at][0];
            assert_eq!(data.world.tiles().sprite_id(sprite), Some(row.sprite));
            let body = row.body(None);
            let index = game.site(at).unwrap().sprites.len() as i32;
            let remote = body.to_remote(row.sprite, at, index);
            assert!(game.outbox.iter().any(|event| {
                event.kind == PacketType::AddItemToMap && event.payload == remote
            }));
            let ObjectBody::Custom { class: 18, special: true, header: 0x44, body } = body else {
                panic!("expected stock workstation object");
            };
            let mut r = Reader::new(&body);
            assert_eq!(r.u8().unwrap(), 8);
            assert_eq!(r.utf().unwrap(), name);
            assert_eq!(r.i16().unwrap(), 4096);
            assert_eq!(r.u8().unwrap(), 3);
            let count = r.i32().unwrap();
            let mut ui = Reader::new(r.take(count as usize).unwrap());
            assert_eq!(ui.i16().unwrap(), 11);
            assert!(ui.bool().unwrap());
            assert_eq!(ui.utf().unwrap(), "default");
            assert!(ui.bool().unwrap());
            assert_eq!(ui.utf().unwrap(), style);
            assert!(ui.bool().unwrap());
            ui.finish().unwrap();
            let count = r.i32().unwrap();
            let mut bench = Reader::new(r.take(count as usize).unwrap());
            assert_eq!(bench.i16().unwrap(), 19);
            assert_eq!(bench.utf().unwrap(), query.to_ascii_lowercase());
            assert_eq!(bench.i64().unwrap(), 0);
            bench.finish().unwrap();
            let count = r.i32().unwrap();
            let mut script = Reader::new(r.take(count as usize).unwrap());
            assert_eq!(script.i16().unwrap(), 9);
            assert!(!script.bool().unwrap());
            assert!(script.bool().unwrap());
            assert_eq!(script.utf().unwrap(), format!("Base.{name}"));
            script.finish().unwrap();
            let flags = r.i64().unwrap();
            let (blocks_placement, can_pass_through) = data.world.tiles().construction_collision(row.sprite);
            assert_eq!(flags & 8_388_608 != 0, blocks_placement);
            assert_eq!(flags & 65_536 != 0, can_pass_through);
            assert_eq!(flags & 16_777_216 != 0, name == "Hand_Press");
            let key = format!("m8:square:{}:{}:{}", at.0, at.1, at.2);
            let bytes = game.inventory.store().meta(&key).unwrap();
            nec_persist::Store::commit(&mut restart, &[StoreWrite::put(Key::Meta(key), bytes)]).unwrap();
        }
        let mut reopened = Game::new(data.inventory(Box::new(restart), 81));
        reopened.set_world(data.world.clone());
        reopened.load_topology(Some(&media)).unwrap();
        for at in [at, quern_at] {
            let original = &game.topology.squares[&at][0];
            let reopened = &reopened.topology.squares[&at][0];
            assert_eq!(original.id, reopened.id);
            assert_eq!(original.body(None), reopened.body(None));
        }

        let index = game.site(quern_at).unwrap().sprites.len() as i16;
        let press_index = game.site(at).unwrap().sprites.len() as i32;
        let press_health = game.object_rows(at)[0].health;
        let quern_health = game.object_rows(quern_at)[0].health;
        assert!(game.damage_topology_from_zombie(at, press_index));
        assert_eq!(game.object_rows(at)[0].health, press_health - 8);
        assert!(!game.damage_topology_from_zombie(quern_at, i32::from(index)));
        assert_eq!(game.object_rows(quern_at)[0].health, quern_health);
        assert!(game.damage_topology(quern_at, i32::from(index), 8));
        assert_eq!(game.object_rows(quern_at)[0].health, quern_health - 8);

        let entity = i64::from(quern_at.0) + (i64::from(quern_at.1) << 16)
            + (i64::from(quern_at.2) << 32) + (i64::from(index) << 40);
        let mut claim = entity.to_be_bytes().to_vec();
        put_i16(&mut claim, -1);
        put_i16(&mut claim, -1);
        put_i16(&mut claim, 1000);
        claim.push(1);
        put_utf(&mut claim, "builder");
        put_i16(&mut claim, 1);
        game.on_craft_bench_claim(1, "builder", &claim);
        assert!(game.outbox.iter().any(|event| event.kind == PacketType::GameEntity));

        let wheat = game.inventory.catalog().lookup("Base.WheatSeed").unwrap();
        let mut items = Vec::new();
        for _ in 0..12 {
            let id = game.inventory.allocate_container_id();
            let item = game.inventory.build_item(wheat, id).unwrap();
            game.inventory.insert_item(&bag, item).unwrap();
            items.push(id);
        }
        let mut craft = vec![4, 1, 0, 0];
        put_utf(&mut craft, "ISHandcraftAction");
        put_utf(&mut craft, "");
        put_i32(&mut craft, 5);
        craft.push(1);
        put_utf(&mut craft, "character");
        craft.extend([8, 0, 1, 0]);
        craft.push(1);
        put_utf(&mut craft, "craftRecipe");
        craft.push(25);
        put_utf(&mut craft, "Base.GrindFlour");
        craft.push(1);
        put_utf(&mut craft, "isoObject");
        craft.extend([7, 1]);
        put_i16(&mut craft, index);
        put_i32(&mut craft, quern_at.0);
        put_i32(&mut craft, quern_at.1);
        craft.push(quern_at.2 as u8);
        craft.push(1);
        put_utf(&mut craft, "craftBench");
        craft.push(36);
        craft.extend(entity.to_be_bytes());
        put_i16(&mut craft, 19);
        craft.push(1);
        put_utf(&mut craft, "items");
        craft.push(26);
        put_i32(&mut craft, items.len() as i32);
        for id in items {
            craft.push(6);
            bag.write(&mut craft);
            put_i32(&mut craft, id);
        }
        game.on_net_timed_action("127.0.0.1:1234".parse().unwrap(), 1, &craft);
        assert_eq!(game.outbox.last().unwrap().payload[..2], [4, 2]);
        let mut replacement = game.object_rows(quern_at).to_vec();
        replacement[0].id = game.next_object_id().unwrap();
        fail_next();
        assert!(game.commit_topology(quern_at, replacement.clone(), &[], Vec::new()).is_err());
        assert!(game.craft_bench_claims.contains_key(&entity));
        game.commit_topology(quern_at, replacement, &[], Vec::new()).unwrap();
        assert!(!game.craft_bench_claims.contains_key(&entity));
        game.skew_ms = 100_000;
        game.tick();
        assert_eq!(game.inventory.items_in(&bag).unwrap().len(), 13);
        assert!(game.outbox.iter().any(|event| {
            event.kind == PacketType::NetTimedAction && event.payload[..2] == [4, 0]
        }));

        craft[0] = 5;
        game.on_craft_bench_claim(1, "builder", &claim);
        assert!(game.craft_bench_claims.contains_key(&entity));
        game.on_net_timed_action("127.0.0.1:1234".parse().unwrap(), 1, &craft);
        assert_eq!(game.outbox.last().unwrap().payload[..2], [5, 2]);
        game.skew_ms = 200_000;
        game.tick();
        let contents = game.inventory.items_in(&bag).unwrap();
        let flour = game.inventory.catalog().lookup("Base.Flour2").unwrap();
        assert_eq!(contents.len(), 2);
        assert!(contents.iter().any(|item| item.registry_id() == flour));
    }

    #[test]
    fn wheel_scrap_rolls_each_square_and_keeps_moved_returns_separate() {
        let media = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
        let data = nec_game::GameData::load(&media, "Muldraugh, KY").unwrap();
        let mut game = Game::new(data.inventory(Box::new(nec_persist::MemoryStore::new()), 81));
        game.load_topology(Some(&media)).unwrap();
        game.set_world(data.world.clone());
        game.prepare_character(1, "builder", 0, &[], &[], &[]).unwrap();
        let materials = BuildMaterials::from([
            ("Base.Plank".into(), 4), ("Base.Nails".into(), 4),
            ("Base.StoneWheel".into(), 1), ("Base.StoneWheelSmall".into(), 1),
        ]);
        let mut stone = false;
        let mut nails = false;
        let mut fallback = false;
        for id in 1..=128 {
            let built = game.scrap_build_materials(1, id, &materials, None, false).unwrap();
            let moved = game.scrap_wooden_fixture(1, id, 2, None, true).unwrap();
            for (items, fresh) in [(built, true), (moved, false)] {
                assert!(!items.is_empty());
                let mut counts = BuildMaterials::new();
                for item in items {
                    let name = &game.inventory.catalog().info(item.registry_id()).unwrap().full_type;
                    *counts.entry(name.clone()).or_default() += 1;
                }
                for (name, count) in &counts {
                    let cap = match name.as_str() {
                        "Base.UnusableWood" => {
                            fallback = true;
                            if fresh { assert_eq!(counts.len(), 1); }
                            assert!(!counts.contains_key("Base.Plank"));
                            2
                        }
                        "Base.Nails" if !fresh => { nails = true; 2 }
                        "Base.Plank" if !fresh => 1,
                        _ if fresh => {
                            stone |= name.starts_with("Base.StoneWheel");
                            materials[name]
                        }
                        _ => panic!("unexpected moved return {name}"),
                    };
                    assert!(*count <= cap);
                }
            }
        }
        assert!(stone && nails && fallback);
    }

    fn moveable_test_frame() -> (Game, EditJob, impl Fn()) {
        let media = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
        let data = nec_game::GameData::load(&media, "Muldraugh, KY").unwrap();
        let (store, fail) = nec_game::fixtures::store_with_failure_injection(Box::new(nec_persist::MemoryStore::new()));
        let mut game = Game::new(data.inventory(store, 81));
        game.load_topology(Some(&media)).unwrap();
        game.set_world(data.world.clone());
        game.console_command("adduser builder necrod-fixture");
        let login = nec_proto::Login {
            username: "builder".into(),
            password: crate::game::services::FIXTURE_VERIFIER.into(),
            client_version: "42.23.0".into(),
            auth_type: 1,
        };
        game.login_account(1, "127.0.0.1".parse().unwrap(), &login).unwrap();
        game.prepare_character(1, "builder", 0, &[], &[], &[]).unwrap();
        game.player_ready(1, (10765.5, 9426.5, 0.));
        game.mark_services_joined(1);
        let at = (10761, 9426, 0);
        let index = game.site(at).unwrap().sprites.len() as i16;
        let row = Object {
            id: 16, name: "WoodenWallFrame".into(),
            sprite: data.world.tiles().sprite_id("carpentry_02_100").unwrap(),
            health: 50, max_health: 50,
            form: Form::Thumpable {
                materials: Default::default(), north: false, frame: false, door: false,
                open: false, open_sprite: None, lock_key: -1, lock_code: 0,
                padlocked: false, entity_build: None, finish: None, container: false,
            },
        };
        game.commit_topology(at, vec![row], &[], Vec::new()).unwrap();
        let job = EditJob { at, index, durable: 16, edit: Edit::ScrapWoodenStructure, duration: 20 };
        (game, job, fail)
    }

    #[test]
    fn moveable_cheat_repair_commits_damage_parts_and_hands_together() {
        let (mut game, frame, fail) = moveable_test_frame();
        let at = frame.at;
        let root = ContainerId::PlayerInventory { player: 1 };
        let request = TimedRequest {
            kind: "ISMoveablesAction".into(), name: String::new(),
            object: Some(timed_action::ObjectRef { x: at.0, y: at.1, z: 0, index: frame.index }),
            equip: None, wear_item: None, lock: None, health: None,
            arguments: b"\x00\x00\x00\x01\x01\x00\x04mode\x01\x00\x06repair".to_vec(),
        };
        assert!(game.is_build_edit(&request));
        assert!(game.prepare_build_edit(1, &request).is_err());
        game.console_command("setrole builder admin");
        let enable = |g: &mut Game| {
            g.on_role_packet(1, PacketType::Cheats, &[0, 0, 0, 0, 0, 1, 12]);
        };
        enable(&mut game);
        assert!(game.damage_topology(at, i32::from(frame.index), 10));
        let job = game.prepare_build_edit(1, &request).unwrap();
        assert_eq!((job.edit.clone(), job.duration), (Edit::Repair, 20));
        let give = |g: &mut Game, name: &str, id| {
            let registry = g.inventory.catalog().lookup(name).unwrap();
            let item = g.inventory.build_item(registry, id).unwrap();
            g.inventory.insert_item(&root, item).unwrap();
        };
        give(&mut game, "Base.Plank", 92);
        give(&mut game, "Base.Nails", 93);
        give(&mut game, "Base.Nails", 94);
        give(&mut game, "Base.Screws", 95);
        give(&mut game, "Base.Screws", 96);
        game.hands.insert(1, (92, -1));
        let original = game.inventory.items_in(&root).unwrap();
        game.console_command("setrole builder user");
        assert!(game.finish_build_edit(1, job.clone()).is_err());
        game.console_command("setrole builder admin");
        enable(&mut game);
        game.outbox.clear();
        fail();
        assert!(game.finish_build_edit(1, job.clone()).is_err());
        assert_eq!(game.object_rows(at)[0].health, 40);
        assert_eq!(game.inventory.items_in(&root).unwrap(), original);
        assert_eq!(game.hands[&1], (92, -1));
        assert!(game.outbox.is_empty());
        game.finish_build_edit(1, job.clone()).unwrap();
        assert_eq!(game.object_rows(at)[0].health, 50);
        assert_eq!(game.hands[&1], (-1, -1));
        assert_eq!(game.inventory.items_in(&root).unwrap().len(), original.len() - 3);
        assert!(game.inventory.items_in(&root).unwrap().iter().all(|i| !(92..=94).contains(&i.id())));
        assert!(game.outbox.iter().any(|m| m.kind == PacketType::SyncIsoObject));
        // Severe damage requires more screws than are available. No partial debit.
        assert!(game.damage_topology(at, i32::from(frame.index), 40));
        game.finish_build_edit(1, job).unwrap();
        assert_eq!(game.object_rows(at)[0].health, 50);
        assert_eq!(game.inventory.items_in(&root).unwrap().len(), original.len() - 3);
    }

    #[test]
    fn moveable_cheat_scrap_revalidates_reach_tools_and_target_at_completion() {
        let (mut game, job, _) = moveable_test_frame();
        let enable = |g: &mut Game| {
            g.on_role_packet(1, PacketType::Cheats, &[0, 0, 0, 0, 0, 1, 12]);
        };
        enable(&mut game);
        assert!(game.check_build_edit(1, &job).is_err());
        game.console_command("setrole builder admin");
        assert!(game.check_build_edit(1, &job).is_err());
        assert_eq!(game.wood_scrap_chance(1, 17.), 17.);
        enable(&mut game);
        game.check_build_edit(1, &job).unwrap();
        assert_eq!(game.wood_scrap_chance(1, 17.), 100.);
        assert_eq!(game.build_skill(1), 0);
        assert!(game.check_build_edit(1, &EditJob { edit: Edit::Dismantle, ..job.clone() }).is_err());
        assert!(game.finish_build_edit(1, EditJob { durable: 17, ..job.clone() }).is_err());
        game.console_command("setrole builder user");
        assert!(game.finish_build_edit(1, job.clone()).is_err());
        game.positions.insert(1, (10760.5, 9426.5, 0.));
        assert_eq!(game.check_build_edit(1, &job), Err("missing wooden disassembly tools"));
        game.console_command("setrole builder admin");
        enable(&mut game);
        game.finish_build_edit(1, job.clone()).unwrap();
        assert!(game.finish_build_edit(1, job).is_err());
    }

    #[test]
    fn wall_frame_native_scrap_uses_wood_salvage_and_legacy_dismantle_rolls_materials() {
        let media = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
        let data = nec_game::GameData::load(&media, "Muldraugh, KY").unwrap();
        let mut game = Game::new(data.inventory(Box::new(nec_persist::MemoryStore::new()), 81));
        game.load_topology(Some(&media)).unwrap();
        game.set_world(data.world.clone());
        game.prepare_character(1, "builder", 0, &[], &[], &[]).unwrap();
        game.topology.legacy_woodwork.insert("builder".into(), 10_000);
        let at = (10761, 9426, 0);
        game.positions.insert(1, (10760.5, 9426.5, 0.0));
        let index = game.site(at).unwrap().sprites.len() as i16;
        let plank = game.inventory.catalog().lookup("Base.Plank").unwrap();
        let nail = game.inventory.catalog().lookup("Base.Nails").unwrap();
        let mut rolls = std::collections::BTreeSet::new();
        for id in 1..=16 {
            let row = Object {
                id,
                name: "WoodenWallFrame".into(),
                sprite: data.world.tiles().sprite_id("carpentry_02_100").unwrap(),
                health: 50,
                max_health: 50,
                form: Form::Thumpable {
                    materials: Default::default(),
                    north: false,
                    frame: false,
                    door: false,
                    open: false,
                    open_sprite: None,
                    lock_key: -1,
                    lock_code: 0,
                    padlocked: false, entity_build: None, finish: None,
                    container: false,
                },
            };
            let drops = game.dismantle_drops(&row).unwrap();
            let planks = drops.iter().filter(|item| item.registry_id() == plank).count();
            let nails = drops.iter().filter(|item| item.registry_id() == nail).count();
            assert!((1..=2).contains(&planks) && (1..=2).contains(&nails));
            assert_eq!(drops.len(), planks + nails);
            rolls.insert((planks, nails));
            if id == 16 {
                game.commit_topology(at, vec![row], &[], Vec::new()).unwrap();
            }
        }
        assert!(rolls.contains(&(1, 1)) && rolls.contains(&(2, 2)));

        let request = TimedRequest {
            kind: "ISMoveablesAction".into(),
            name: String::new(),
            object: Some(timed_action::ObjectRef { x: at.0, y: at.1, z: 0, index }),
            equip: None,
            wear_item: None,
            lock: None,
            health: None,
            arguments: Vec::new(),
        };
        let bag = ContainerId::PlayerInventory { player: 1 };
        for (id, name) in [(400_001, "Base.Hammer"), (400_002, "Base.Saw")] {
            if name == "Base.Saw" {
                assert!(game.prepare_build_edit(1, &request).is_err());
            }
            let registry = game.inventory.catalog().lookup(name).unwrap();
            let tool = game.inventory.build_item(registry, id).unwrap();
            game.inventory.insert_item(&bag, tool).unwrap();
        }
        // The native menu uses CanScrap + Material, including non-moveable
        // walls and frames. Exercise both faces of all installed wood stages.
        let original = game.dynamic_object(at, i32::from(index)).unwrap().1.clone();
        assert_eq!(data.world.tiles().scrap_materials(original.sprite), ["Wood", "Nails"]);
        let mut variants = vec![original.name.clone()];
        for prefix in ["WoodDoorFrameLvl", "WoodenWindowFrameLvl", "WoodenWallLvl"] {
            variants.extend((1..=3).map(|level| format!("{prefix}{level}")));
        }
        for name in variants {
            let recipe = game.topology.recipes[&name].clone();
            for (north, face) in [(true, recipe.north), (false, recipe.west)] {
                let mut row = original.clone();
                row.name = name.clone();
                row.sprite = data.world.tiles().sprite_id(&face.unwrap()).unwrap();
                if let Form::Thumpable { north: n, frame, .. } = &mut row.form {
                    *n = north;
                    *frame = name.starts_with("WoodDoorFrame");
                }
                game.commit_topology(at, vec![row], &[], Vec::new()).unwrap();
                let job = game.prepare_build_edit(1, &request).unwrap();
                assert_eq!(job.edit, Edit::ScrapWoodenStructure, "{name} north={north}");
                assert_eq!(job.duration, 16_400);
                if name == "WoodDoorFrameLvl1" {
                    let frame = game.object_rows(at)[0].clone();
                    let mut door = frame.clone();
                    door.id += 1;
                    door.name = "WoodenDoorLvl1".into();
                    let recipe = &game.topology.recipes[&door.name];
                    let face = if north { &recipe.north } else { &recipe.west };
                    door.sprite = data.world.tiles().sprite_id(face.as_deref().unwrap()).unwrap();
                    if let Form::Thumpable { frame, door, .. } = &mut door.form {
                        *frame = false;
                        *door = true;
                    }
                    game.commit_topology(at, vec![frame, door], &[], Vec::new()).unwrap();
                    let blocked = "remove the door before disassembling its frame";
                    assert_eq!(game.prepare_build_edit(1, &request).err(), Some(blocked));
                    assert_eq!(game.finish_build_edit(1, job), Err(blocked));
                    assert_eq!(game.object_rows(at).len(), 2);
                }
            }
        }
        game.commit_topology(at, vec![original], &[], Vec::new()).unwrap();
        let job = game.prepare_build_edit(1, &request).unwrap();
        assert_eq!(job.edit, Edit::ScrapWoodenStructure);
        assert_eq!(job.duration, 16_400);
        game.finish_build_edit(1, job).unwrap();
        assert!(game.dynamic_object(at, i32::from(index)).is_none());
        let floor = ContainerId::Floor { x: at.0, y: at.1, z: 0, squares: Vec::new() };
        let drops = game.inventory.items_in(&floor).unwrap();
        assert!(!drops.is_empty());
        let unusable = game.inventory.catalog().lookup("Base.UnusableWood").unwrap();
        assert!(drops.iter().all(|item| [plank, unusable, nail].contains(&item.registry_id())));
        assert!(drops.iter().any(|item| item.registry_id() == plank || item.registry_id() == unusable));
        assert!(drops.iter().filter(|item| item.registry_id() == nail).count() <= 2);
    }

    #[test]
    fn captured_log_wall_requires_all_materials_and_commits_once_without_a_frame() {
        let media = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
        let data = nec_game::GameData::load(&media, "Muldraugh, KY").unwrap();
        let mut game = Game::new(data.inventory(Box::new(nec_persist::MemoryStore::new()), 81));
        game.set_world(data.world.clone());
        game.load_topology(Some(&media)).unwrap();
        game.prepare_character(1, "builder", 0, &[], &[], &[]).unwrap();
        game.slots.insert(1, 0);
        let at = (10_635, 9_466, 0);
        game.positions.insert(1, (10_634.75, 9_466.5, 0.0));
        let bag = ContainerId::PlayerInventory { player: 1 };

        // Stock 42.23.0 BuildAction, north face, nearby crate among the sources.
        let hex = concat!(
            "0501000046262c004613e80000000000010000000000030100045479706501001049534275696c6449736f456e7469",
            "74790100044e616d650100074c6f6757616c6c010009417267756d656e747304000000040100096368617261637465",
            "720800000001000a6f626a656374496e666f1200074c6f6757616c6c0100076e537072697465024000000000000000",
            "01000a636f6e7461696e6572731a0000000409070000090800002f91471309040000298b000024f900000200000900",
        );
        let bytes: Vec<_> = (0..hex.len())
            .step_by(2)
            .map(|index| u8::from_str_radix(&hex[index..index + 2], 16).unwrap())
            .collect();
        for (name, count) in [("Base.Log", 4), ("Base.RippedSheets", 3), ("Base.RippedSheets", 1)] {
            let registry = game.inventory.catalog().lookup(name).unwrap();
            for _ in 0..count {
                let id = game.inventory.allocate_container_id();
                let item = game.inventory.build_item(registry, id).unwrap();
                game.inventory.insert_item(&bag, item).unwrap();
            }
            if count == 3 {
                game.on_build_action(1, &bytes);
                assert!(game.topology.pending.is_empty());
                assert_eq!(game.inventory.items_in(&bag).unwrap().len(), 7);
            }
        }
        game.on_build_action(1, &bytes);
        assert_eq!(game.topology.pending.len(), 1);
        game.skew_ms = 5_000;
        game.tick();
        let rows = &game.topology.squares[&at];
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].name, "LogWall");
        let bytes = rows[0].body(None).to_remote(rows[0].sprite, at, 1);
        assert_eq!(bytes[6], 0x64);
        for key in ["ES_LogWallLvl1", "BuildingGeneric", "BuildWoodenStructureLarge", "need:Base.Log"] {
            assert!(bytes.windows(key.len()).any(|s| s == key.as_bytes()), "{key}");
        }
        assert_eq!(rows[0].sprite, data.world.tiles().sprite_id("carpentry_02_81").unwrap());
        assert!(matches!(rows[0].form, Form::Thumpable { north: true, frame: false, .. }));
        assert!(game.inventory.items_in(&bag).unwrap().is_empty());
    }

    #[test]
    fn building_arguments_include_the_class_and_injected_trap_player() {
        let table = |kind: &str, count: usize| {
            let args = (0..count).map(|i| (Argument::Text(i.to_string()), Argument::Bool(true))).collect();
            vec![
                (Argument::Text("Type".into()), Argument::Text(kind.into())),
                (Argument::Text("Arguments".into()), Argument::Table(args)),
            ]
        };
        assert_eq!(build_class(&table("ISBuildIsoEntity", 126)), Some("ISBuildIsoEntity"));
        assert_eq!(build_class(&table("ISBuildIsoEntity", 127)), None);
        assert_eq!(build_class(&table("TrapBO", 125)), Some("TrapBO"));
        assert_eq!(build_class(&table("TrapBO", 126)), None);
        assert_eq!(build_class(&table("ISBaseTimedAction", 0)), None);
        assert_eq!(build_class(&table("campingCampfire", 1)), Some("campingCampfire"));
    }

    #[test]
    fn remote_build_cheat_is_bounded_and_rechecked_before_placement() {
        let media = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
        let data = nec_game::GameData::load(&media, "Muldraugh, KY").unwrap();
        let mut game = Game::new(data.inventory(Box::new(nec_persist::MemoryStore::new()), 81));
        game.set_world(data.world.clone());
        game.load_topology(Some(&media)).unwrap();
        game.console_command("adduser builder necrod-fixture");
        let login = nec_proto::Login {
            username: "builder".into(),
            password: crate::game::services::FIXTURE_VERIFIER.into(),
            client_version: "42.23.0".into(),
            auth_type: 1,
        };
        game.login_account(4, "127.0.0.1".parse().unwrap(), &login).unwrap();
        game.prepare_character(4, "builder", 0, &[], &[], &[]).unwrap();
        let start = (10631.5, 9466.5, 0.);
        game.player_ready(4, start);
        game.mark_services_joined(4);
        let at = (10637, 9465, 0);
        // adminRemoteCrate, frame 105. The player stays at the original square.
        let hex = concat!(
            "03010000462634004613e40000000000010000000000030100045479706501001049534275696c6449736f456e746974",
            "790100044e616d6501000f576f6f645f43726174655f4c766c31010009417267756d656e747304000000040100096368",
            "617261637465720800040001000a6f626a656374496e666f12000f576f6f645f43726174655f4c766c310100076e5370",
            "7269746502401000000000000001000a636f6e7461696e6572731a0000000309070000090800002600439b0900",
        );
        let request: Vec<_> = (0..hex.len()).step_by(2)
            .map(|index| u8::from_str_radix(&hex[index..index + 2], 16).unwrap())
            .collect();
        let enable = |g: &mut Game| {
            g.on_role_packet(4, PacketType::Cheats, &[0, 0, 0, 0, 0, 1, 6]);
        };
        let request_crate = |g: &mut Game, accepted: bool| {
            g.outbox.clear();
            g.on_build_action(4, &request);
            assert_eq!(g.has_build_action(4), accepted);
            let state = if accepted { 2 } else { 0 };
            assert!(g.outbox.iter().any(|p| {
                p.kind == PacketType::BuildAction && p.payload[..2] == [3, state]
            }));
        };
        enable(&mut game);
        assert!(!game.player_build_cheat(4));
        request_crate(&mut game, false);
        game.console_command("setaccesslevel builder admin");
        request_crate(&mut game, false);
        enable(&mut game);
        assert!(game.player_build_cheat(4));
        for position in [(10631.5, 9466.5, 1.), (10131.5, 9466.5, 0.)] {
            game.positions.insert(4, position);
            request_crate(&mut game, false);
        }
        game.positions.insert(4, start);
        for demote in [false, true] {
            request_crate(&mut game, true);
            if demote {
                game.console_command("setaccesslevel builder user");
            } else {
                game.on_role_packet(4, PacketType::Cheats, &[0; 6]);
            }
            assert!(!game.player_build_cheat(4));
            game.outbox.clear();
            game.tick_topology(game.now_ms() + 5000);
            assert!(game.object_rows(at).is_empty());
            assert!(game.outbox.iter().any(|p| {
                p.kind == PacketType::BuildAction && p.payload[..2] == [3, 3]
            }));
            assert!(!game.outbox.iter().any(|p| {
                p.kind == PacketType::SyncPlayerFields && p.payload.get(2) == Some(&64)
            }));
            game.console_command("setaccesslevel builder admin");
            enable(&mut game);
        }
        request_crate(&mut game, true);
        game.tick_topology(game.now_ms() + 5000);
        assert_eq!(game.object_rows(at).len(), 1);
        assert_eq!(game.object_rows(at)[0].name, "Wood_Crate_Lvl1");
        assert_eq!(game.positions[&4], start);
    }

    #[test]
    fn stock_build_cheat_does_not_inflate_structural_health() {
        let media = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
        let recipes = build_content::load(&media);
        let data = nec_game::GameData::load(&media, "Muldraugh, KY").unwrap();
        let mut game = Game::new(data.inventory(Box::new(nec_persist::MemoryStore::new()), 81));
        game.prepare_character(1, "novice", 0, &[], &[], &[]).unwrap();
        assert_eq!(game.build_skill(1), 0);
        for (name, base, per_level) in [
            ("WoodenWallFrame", 50, 20),
            ("WoodenWindowFrameLvl1", 450, 20),
            ("WoodenWallLvl1", 450, 20),
            ("WoodDoorFrameLvl1", 0, 300),
            ("WoodLampPillar", 0, 300),
        ] {
            let recipe = &recipes[name];
            game.topology.legacy_woodwork.clear();
            assert_eq!(game.entity_build_health(1, recipe), base, "{name}");
            game.topology.legacy_woodwork.insert("novice".into(), 10_000);
            let level = i32::from(game.build_skill(1));
            assert!(level > 0);
            assert_eq!(game.entity_build_health(1, recipe), base + level * per_level, "{name}");
        }
    }

    #[test]
    fn captured_stock_entity_build_resolves_the_west_face_and_commits_materials() {
        let media = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
        let data = nec_game::GameData::load(&media, "Muldraugh, KY").unwrap();
        let mut game = Game::new(data.inventory(Box::new(nec_persist::MemoryStore::new()), 81));
        game.set_world(data.world.clone());
        game.load_topology(Some(&media)).unwrap();
        game.prepare_character(1, "builder", 0, &[], &[], &[])
            .unwrap();
        game.slots.insert(1, 0);
        game.inventory
            .store_mut()
            .commit(&[StoreWrite::put(
                Key::Meta(format!("{LEGACY_WOODWORK}builder")),
                10_000_i32.to_be_bytes().to_vec(),
            )])
            .unwrap();
        game.topology
            .legacy_woodwork
            .insert("builder".into(), 10_000);
        let at = (10_760, 9_426, 0);
        game.positions.insert(1, (10_760.5, 9_426.5, 0.0));
        let bag = ContainerId::PlayerInventory { player: 1 };
        for (name, count) in [("Base.Hammer", 1), ("Base.Plank", 4), ("Base.Nails", 4)] {
            let registry = game.inventory.catalog().lookup(name).unwrap();
            for _ in 0..count {
                let id = game.inventory.allocate_container_id();
                let item = game.inventory.build_item(registry, id).unwrap();
                game.inventory.insert_item(&bag, item).unwrap();
            }
        }

        // The native ISBuildIsoEntity action has a blank legacy sprite field.
        let hex = concat!(
            "03010000462820004613480000000000000000000000030100045479706501001049534275696c6449736f456e746974",
            "790100044e616d65010011576f6f64446f6f724672616d654c766c31010009417267756d656e74730400000004010009",
            "6368617261637465720800010001000a6f626a656374496e666f120011576f6f64446f6f724672616d654c766c310100",
            "076e537072697465023ff000000000000001000a636f6e7461696e6572731a00000002090700000900",
        );
        let bytes: Vec<_> = (0..hex.len())
            .step_by(2)
            .map(|index| u8::from_str_radix(&hex[index..index + 2], 16).unwrap())
            .collect();
        game.outbox.clear();
        game.on_build_action(1, &bytes);
        assert_eq!(game.action_metabolic_target(1), 6.0);
        assert_eq!(game.action_metabolic_target(2), 0.0);
        game.on_build_action(1, &[3, 0, 0, 0]);
        assert_eq!(game.action_metabolic_target(1), 0.0);
        let histories = |game: &Game| game.outbox.iter().filter(|p|
            p.kind == PacketType::SyncPlayerFields && p.payload.get(2) == Some(&64)
        ).count();
        assert_eq!(histories(&game), 0);
        game.outbox.clear();
        game.on_build_action(1, &bytes);
        let mut competing = game.topology.pending.values().next().unwrap().job.clone();
        let duration = game.outbox.iter()
            .find(|packet| packet.kind == PacketType::BuildAction && packet.payload[..2] == [3, 2])
            .map(|packet| i64::from_be_bytes(packet.payload[4..12].try_into().unwrap()))
            .unwrap();
        assert_eq!(duration, 3400);
        competing.recipe = "WoodenWallFrame".into();
        let competing_sprite = game.topology.recipes[&competing.recipe].west.as_deref().unwrap();
        competing.sprite = data.world.tiles().sprite_id(competing_sprite).unwrap();
        assert!(game
            .outbox
            .iter()
            .any(|packet| packet.kind == PacketType::BuildAction && packet.payload[..2] == [3, 2]));
        game.skew_ms = 5_000;
        game.tick();
        assert_eq!(game.action_metabolic_target(1), 0.0);
        let row = &game.topology.squares[&at][0];
        assert_eq!(row.name, "WoodDoorFrameLvl1");
        assert!(matches!(
            row.form,
            Form::Thumpable {
                north: false,
                frame: true,
                ..
            }
        ));
        assert_eq!(
            data.world.tiles().sprite_id("walls_exterior_wooden_01_54"),
            Some(row.sprite)
        );
        assert_ne!(competing.sprite, row.sprite);
        assert_eq!(game.finish_build(&competing), Err(OCCUPIED_BUILD_EDGE));
        assert_eq!(histories(&game), 1);
        let history = game.outbox.iter().find(|p|
            p.kind == PacketType::SyncPlayerFields && p.payload.get(2) == Some(&64)
        ).unwrap();
        assert_eq!(&history.payload[..history.payload.len() - 8],
            b"\0\x01\x40\0\0\0\x01\0\x11WoodDoorFrameLvl1\0\0\0\x01");
        competing.id = 4;
        let due = competing.due;
        game.topology.pending.insert(
            (1, competing.id), PendingBuild { job: competing, cheat_at_accept: false },
        );
        game.tick_topology(due);
        assert_eq!(game.object_rows(at).len(), 1);
        assert!(game.outbox.iter().any(|packet| {
            packet.kind == PacketType::BuildAction && packet.payload[..2] == [4, 3]
        }));
        let remaining = game.inventory.items_in(&bag).unwrap();
        assert_eq!(remaining.len(), 1);
        assert_eq!(
            Some(remaining[0].registry_id()),
            game.inventory.catalog().lookup("Base.Hammer")
        );
        assert!(game
            .inventory
            .store()
            .meta(&format!("m8:square:{}:{}:{}", at.0, at.1, at.2))
            .is_some());
        assert!(game
            .inventory
            .store()
            .meta(&format!("{LEGACY_WOODWORK}builder"))
            .is_none());
        let key = nec_game::inventory::Inventory::player_profile_key("builder", 0);
        let profile =
            nec_proto::health::SavedProfile::decode(&game.inventory.store().get(&key).unwrap())
                .unwrap();
        assert_eq!(profile.condition.other_skill_xp["Woodwork"], 10_005.0);
        assert!(game.outbox.iter().any(
            |packet| packet.target == Target::Player(1) && packet.kind == PacketType::PlayerXp
        ));
    }

    #[test]
    fn combination_lock_rechecks_crate_and_item_on_completion() {
        let media = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
        let data = nec_game::GameData::load(&media, "Muldraugh, KY").unwrap();
        let mut game = Game::new(data.inventory(Box::new(nec_persist::MemoryStore::new()), 81));
        game.set_world(data.world.clone());
        game.load_topology(Some(&media)).unwrap();
        game.prepare_character(1, "builder", 0, &[], &[], &[]).unwrap();
        let at = (10761, 9426, 0);
        game.positions.insert(1, (10760.5, 9426.5, 0.0));
        let index = game.site(at).unwrap().sprites.len() as i16;
        let row = Object {
            id: 1,
            name: "Wood_Crate_Lvl1".into(),
            sprite: data.world.tiles().sprite_id("carpentry_01_19").unwrap(),
            health: 100,
            max_health: 100,
            form: Form::Thumpable {
                materials: Default::default(),
                north: false, frame: false, door: false, open: false, open_sprite: None,
                lock_key: -1, lock_code: 0, padlocked: false, entity_build: None, finish: None, container: true,
            },
        };
        game.commit_topology(at, vec![row], &[], Vec::new()).unwrap();
        let crate_id = ContainerId::ObjectContainer {
            x: at.0, y: at.1, z: 0, index, container_index: 0,
        };
        let bag = ContainerId::PlayerInventory { player: 1 };
        let item = game.lock_item("Base.CombinationPadlock", -1, 0).unwrap();
        let registry = item.registry_id();
        let id = item.id();
        game.inventory.insert_item(&bag, item).unwrap();
        // Stock frames 28/2361. Removal sends nil in place of the padlock.
        let request = |lock: bool, code: f64| {
            let mut bytes = vec![2, 1, 0, 1];
            put_utf(&mut bytes, "ISPadlockByCodeAction");
            put_utf(&mut bytes, "");
            put_i32(&mut bytes, 5);
            bytes.push(1);
            put_utf(&mut bytes, "character");
            bytes.extend([8, 0, 1, 0, 1]);
            put_utf(&mut bytes, "thump");
            bytes.extend([7, 1]);
            put_i16(&mut bytes, index);
            put_i32(&mut bytes, at.0);
            put_i32(&mut bytes, at.1);
            bytes.extend([0, 1]);
            put_utf(&mut bytes, "padlock");
            if lock {
                bytes.extend([6, 7, 0, 0]);
                put_i32(&mut bytes, id);
            } else {
                bytes.push(27);
            }
            bytes.push(1);
            put_utf(&mut bytes, "lock");
            bytes.extend([5, lock as u8, 1]);
            put_utf(&mut bytes, "code");
            bytes.push(2);
            bytes.extend(code.to_be_bytes());
            timed_action::NetTimedAction::decode(&bytes).unwrap().request.unwrap()
        };
        let count = |game: &mut Game| game.inventory.items_in(&bag).unwrap().iter()
            .filter(|item| item.registry_id() == registry).count();
        let allowed = |game: &Game| game.topology.container_allowed(&crate_id, game.map.as_deref());
        assert!(allowed(&game));
        assert!(game.prepare_build_edit(1, &request(true, 0.0)).is_err());
        let install = game.prepare_build_edit(1, &request(true, 407.0)).unwrap();
        assert_eq!(install.duration, 400);
        game.finish_build_edit(1, install.clone()).unwrap();
        assert!(!allowed(&game));
        assert!(game.finish_build_edit(1, install.clone()).is_err());
        assert!(game.prepare_build_edit(1, &request(false, 408.0)).is_err());
        assert_eq!(count(&mut game), 0);
        let remove = game.prepare_build_edit(1, &request(false, 407.0)).unwrap();
        assert_eq!(remove.duration, 400);
        game.finish_build_edit(1, remove.clone()).unwrap();
        assert!(allowed(&game));
        assert!(game.finish_build_edit(1, remove).is_err());
        assert!(game.finish_build_edit(1, install).is_err());
        assert_eq!(count(&mut game), 1);
    }

    #[test]
    fn recorded_wooden_door_returns_include_fasteners_and_preserve_knob_keys() {
        let media = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
        let data = nec_game::GameData::load(&media, "Muldraugh, KY").unwrap();
        let mut game = Game::new(data.inventory(Box::new(nec_persist::MemoryStore::new()), 81));
        game.load_topology(Some(&media)).unwrap();
        game.prepare_character(1, "builder", 0, &[], &[], &[]).unwrap();
        let materials = BuildMaterials::from([
            ("Base.Plank".into(), 4),
            ("Base.Nails".into(), 4),
            ("Base.Hinge".into(), 2),
            ("Base.Doorknob".into(), 1),
        ]);
        let mut seen = BuildMaterials::new();
        for id in 1..=128 {
            let drops = game.scrap_build_materials(1, id, &materials, Some(93), false).unwrap();
            let mut counts = BuildMaterials::new();
            for item in drops {
                let name = &game.inventory.catalog().info(item.registry_id()).unwrap().full_type;
                if name == "Base.Doorknob" {
                    assert_eq!(item.base_fields().unwrap().key_id, Some(93));
                }
                let n = counts.entry(name.clone()).or_default();
                *n += 1;
                assert!(*n <= materials[name]);
                seen.insert(name.clone(), 1);
            }
        }
        assert!(seen.keys().eq(materials.keys()));
    }

    #[test]
    fn built_door_action_is_authoritative_and_dismantle_displaces_existing_contents() {
        let media = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
        let data = nec_game::GameData::load(&media, "Muldraugh, KY").unwrap();
        let mut game = Game::new(data.inventory(Box::new(nec_persist::MemoryStore::new()), 81));
        game.set_world(data.world.clone());
        let at = (10_745, 9_412, 0);
        let index = game.site(at).unwrap().sprites.len() as i16;
        let sprite = game.site(at).unwrap().sprites[0];
        for (id, name) in [(1, "builder"), (2, "observer")] {
            game.prepare_character(id, name, 0, &[], &[], &[]).unwrap();
            game.positions
                .insert(id, (at.0 as f32 + 0.5, at.1 as f32 + 0.5, 0.0));
        }
        let door = Object {
            id: 1,
            name: "WoodenDoorLvl1".into(),
            sprite,
            health: 100,
            max_health: 100,
            form: Form::Thumpable {
                materials: Default::default(),
                north: true,
                frame: false,
                door: true,
                open: false,
                open_sprite: Some(sprite),
                lock_key: -1,
                lock_code: 0,
                padlocked: false, entity_build: None, finish: None,
                container: false,
            },
        };
        let crate_row = Object {
            id: 2,
            name: "Wood_Crate_Lvl1".into(),
            sprite: data.world.tiles().sprite_id("carpentry_01_19").unwrap(),
            form: Form::Thumpable {
                materials: Default::default(),
                north: false,
                frame: false,
                door: false,
                open: false,
                open_sprite: None,
                lock_key: -1,
                lock_code: 0,
                padlocked: false, entity_build: None, finish: None,
                container: true,
            },
            ..door.clone()
        };
        game.commit_topology(at, vec![door, crate_row.clone()], &[], Vec::new())
            .unwrap();
        for name in ["Base.Saw", "Base.Screwdriver", "Base.Hammer"] {
            let registry = game.inventory.catalog().lookup(name).unwrap();
            let id = game.inventory.allocate_container_id();
            let item = game.inventory.build_item(registry, id).unwrap();
            game.inventory
                .insert_item(&ContainerId::PlayerInventory { player: 1 }, item)
                .unwrap();
        }
        let peer = "127.0.0.1:62210".parse().unwrap();
        let action = |id, kind, index| {
            let mut bytes = vec![id, 1, 0, 1];
            put_utf(&mut bytes, kind);
            put_utf(&mut bytes, "");
            let scrap = kind == "ISMoveablesAction";
            put_i32(&mut bytes, if scrap { 3 } else { 1 });
            if scrap {
                bytes.push(1);
                put_utf(&mut bytes, "square");
                bytes.push(13);
                put_i32(&mut bytes, at.0);
                put_i32(&mut bytes, at.1);
                bytes.push(at.2 as u8);
            }
            bytes.push(1);
            put_utf(&mut bytes, if scrap { "object" } else { "item" });
            bytes.extend([7, 1]);
            put_i16(&mut bytes, index);
            put_i32(&mut bytes, at.0);
            put_i32(&mut bytes, at.1);
            bytes.push(at.2 as u8);
            if scrap {
                bytes.push(1);
                put_utf(&mut bytes, "mode");
                bytes.push(1);
                put_utf(&mut bytes, "scrap");
            }
            bytes
        };
        let mut report = game.thumpable_state_payload(at, index, 2).unwrap();
        let closed = report.clone();
        let open = report.len() - 16;
        report[open] = 1;
        for offset in [open + 1, open + 8, open + 13, open + 14] {
            let mut invalid = report.clone();
            invalid[offset] ^= 1;
            game.on_sync_iso_object(peer, Some(2), &invalid);
            assert_eq!(game.thumpable_state_payload(at, index, 2).unwrap(), closed);
        }
        for packet in [&report, &report, &closed] {
            game.on_sync_iso_object(peer, Some(2), packet);
            assert_eq!(&game.thumpable_state_payload(at, index, 2).unwrap(), packet);
        }
        game.outbox.clear();
        game.on_net_timed_action(peer, 1, &action(5, "ISOpenCloseDoor", index));
        game.tick();
        assert!(matches!(
            game.dynamic_object(at, i32::from(index)).unwrap().1.form,
            Form::Thumpable { open: true, .. }
        ));
        assert!(game
            .outbox
            .iter()
            .any(|message| message.target == Target::Player(2)
                && message.kind == PacketType::SyncIsoObject));

        let north = (at.0, at.1 - 1, at.2);
        assert!(!game.animal_thump_topology(17, at, north, 37));
        game.on_net_timed_action(peer, 1, &action(6, "ISOpenCloseDoor", index));
        game.tick();
        assert!(game.animal_thump_topology(17, at, north, 37));
        assert_eq!(
            game.dynamic_object(at, i32::from(index)).unwrap().1.health,
            63
        );
        let thump = game
            .outbox
            .iter()
            .find(|message| {
                message.target == Target::Player(2)
                    && message.kind == PacketType::AnimalHitThumpable
            })
            .unwrap();
        assert_eq!(thump.payload.len(), 18);
        assert_eq!(&thump.payload[..2], &17_i16.to_be_bytes());
        assert_eq!(&thump.payload[14..], &i32::from(index).to_be_bytes());

        let material = game.inventory.catalog().lookup("Base.Plank").unwrap();
        let item = game.inventory.build_item(material, 400_001).unwrap();
        let container = ContainerId::ObjectContainer {
            x: at.0,
            y: at.1,
            z: 0,
            index: index + 1,
            container_index: 0,
        };
        game.inventory
            .insert_item(&container, item.clone())
            .unwrap();
        game.on_net_timed_action(peer, 1, &action(7, "ISMoveablesAction", index + 1));
        assert!(game.outbox.iter().any(|message| {
            message.kind == PacketType::NetTimedAction && message.payload[..2] == [7, 0]
        }));
        game.on_net_timed_action(peer, 1, &action(8, "ISDismantleAction", index + 1));
        game.skew_ms = 5_000;
        game.tick();
        assert!(game.dynamic_object(at, i32::from(index + 1)).is_none());
        let floor = ContainerId::Floor {
            x: at.0,
            y: at.1,
            z: 0,
            squares: Vec::new(),
        };
        assert!(game.inventory.items_in(&floor).unwrap().contains(&item));
        assert!(game
            .inventory
            .store()
            .meta("m8:built-container:2")
            .is_none());

        let mut rows = game.objects_on_site(at);
        rows.push(Object { id: game.next_object_id().unwrap(), ..crate_row });
        game.commit_topology(at, rows, &[], vec![]).unwrap();
        assert_eq!(game.sandbox.dismantle_xp_cutoff, 0);
        game.sandbox = nec_game::population::Sandbox::parse("LevelForDismantleXPCutoff = 1,");
        assert_eq!(game.sandbox.dismantle_xp_cutoff, 1);
        game.on_net_timed_action(peer, 1, &action(9, "ISMoveablesAction", index + 1));
        assert!(game.outbox.iter().any(|message| {
            message.kind == PacketType::NetTimedAction && message.payload[..2] == [9, 2]
                && i64::from_be_bytes(message.payload[4..12].try_into().unwrap()) == 20_000
        }));
        game.skew_ms += 21_000;
        game.tick();
        assert!(game.dynamic_object(at, i32::from(index + 1)).is_none());
        let salvage: Vec<_> = game.inventory.items_in(&floor).unwrap().into_iter()
            .filter(|record| record.id() != item.id()).map(|record| record.registry_id()).collect();
        let unusable = game.inventory.catalog().lookup("Base.UnusableWood").unwrap();
        assert!(salvage == [material] || (1..=2).contains(&salvage.len())
            && salvage.iter().all(|id| *id == unusable));
        let body = &game.bodies[&1];
        // A medium fixture grants 10 base XP, with the unboosted Woodwork multiplier.
        assert_eq!(body.condition.other_skill_xp["Woodwork"], 2.5);
        let profile_key = game.inventory.loaded_player_profile_key(1).unwrap();
        let saved = nec_proto::health::SavedProfile::decode(&game.inventory.store().get(&profile_key).unwrap()).unwrap();
        assert_eq!(saved.condition.other_skill_xp["Woodwork"], 2.5);

        let earlier = game.inventory.items_in(&floor).unwrap();
        game.on_net_timed_action(peer, 1, &action(10, "ISMoveablesAction", index));
        assert!(game.outbox.iter().any(|message| {
            message.kind == PacketType::NetTimedAction && message.payload[..2] == [10, 2]
                && i64::from_be_bytes(message.payload[4..12].try_into().unwrap()) == 20_000
        }));
        game.skew_ms += 21_000;
        game.tick();
        assert!(game.dynamic_object(at, i32::from(index)).is_none());
        let knob = game.inventory.catalog().lookup("Base.Doorknob").unwrap();
        let hinge = game.inventory.catalog().lookup("Base.Hinge").unwrap();
        let items = game.inventory.items_in(&floor).unwrap();
        let hardware = items.iter().filter(|item| !earlier.contains(item)).collect::<Vec<_>>();
        assert!(hardware.iter().all(|item| [knob, hinge].contains(&item.registry_id())));
        assert!(hardware.iter().filter(|item| item.registry_id() == knob).count() <= 1);
        assert!(hardware.iter().filter(|item| item.registry_id() == hinge).count() <= 2);
        assert_eq!(game.bodies[&1].condition.other_skill_xp["Woodwork"], 5.0);
    }
}

#[cfg(test)]
mod composter_tests {
    use super::*;

    #[test]
    fn both_composter_builds_create_empty_stock_bins_and_reopen_with_food() {
        let assets = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
        let data = nec_game::GameData::load(&assets, "Muldraugh, KY").unwrap();
        let at = (10634, 9466, 0);
        for (name, sprite, skill, xp, capacity) in [
            ("ComposterShoddy", "carpentry_02_116", 3, 30, 20),
            ("Composter", "camping_01_19", 6, 60, 30),
        ] {
            let path = std::env::temp_dir().join(format!("necrod-bin-{name}-{}-{}.db",
                std::process::id(), std::time::SystemTime::now().duration_since(
                    std::time::UNIX_EPOCH).unwrap().as_nanos()));
            let open = || {
                let store = Box::new(nec_persist::SqliteStore::open(&path).unwrap());
                let mut g = Game::new(data.inventory(store, 81));
                g.set_world(data.world.clone());
                g.load_topology(Some(&assets)).unwrap();
                g
            };
            let mut game = open();
            game.prepare_character(1, "builder", 0, &[], &[], &[]).unwrap();
            game.slots.insert(1, 0);
            game.positions.insert(1, (10635.5, 9466.5, 0.));
            game.positions.insert(2, (10636.5, 9466.5, 0.));
            let recipe = &game.topology.recipes[name];
            assert_eq!((recipe.carpentry, recipe.experience, recipe.time), (skill, xp, 200));
            assert_eq!(recipe.sprite_for_rotation(1), Some((false, sprite)));
            let bag = ContainerId::PlayerInventory { player: 1 };
            let job = BuildJob {
                actor: 1, id: 4, at, recipe: name.into(),
                sprite: data.world.tiles().sprite_id(sprite).unwrap(),
                north: false, open_sprite: None, due: 0,
                material_sources: vec![bag.clone()], entity_recipe: false, special: None,
            };
            assert_eq!(game.finish_build(&job), Err("carpentry skill is too low"));
            game.topology.legacy_woodwork.insert("builder".into(), 10000);
            for (kind, n) in [("Base.Hammer", 1), ("Base.Plank", 4), ("Base.Nails", 4)] {
                let reg = game.inventory.catalog().lookup(kind).unwrap();
                for _ in 0..n {
                    let id = game.inventory.allocate_container_id();
                    let item = game.inventory.build_item(reg, id).unwrap();
                    game.inventory.insert_item(&bag, item).unwrap();
                }
            }
            game.outbox.clear();
            game.finish_build(&job).unwrap();
            assert_eq!(game.inventory.items_in(&bag).unwrap().len(), 1);
            assert!(game.finish_build(&job).is_err());
            for actor in [1, 2] {
                let packets: Vec<_> = game.outbox.iter().filter(|e|
                    e.kind == PacketType::SyncCompost && e.target == Target::Player(actor)).collect();
                assert_eq!(packets.len(), 1);
                assert!(packets[0].payload.ends_with(&0f32.to_be_bytes()));
            }
            let index = game.site(at).unwrap().dynamic_index(0) as i16;
            let slot = ContainerId::ObjectContainer { x: at.0, y: at.1, z: 0, index, container_index: 0 };
            let reg = game.inventory.catalog().lookup("Base.Dung_Turkey").unwrap();
            let item = game.inventory.build_item(reg, 12345).unwrap();
            game.inventory.insert_item(&slot, item).unwrap();
            drop(game);
            let mut game = open();
            let (wx, wy) = (at.0 / 8, at.1 / 8);
            let chunk = data.world.chunk(wx, wy).unwrap();
            let objects = game.dynamic_chunk_objects(wx, wy, &chunk);
            let (_, _, ObjectBody::Custom { class: 23, body, .. }) = objects.iter()
                .find(|(pos, s, _)| pos.index == index as usize && *s == job.sprite).unwrap()
                else { panic!("missing IsoCompost") };
            let end = body.len() - 16;
            let c = nec_proto::item::ItemContainerData::decode(&body[3..end]).unwrap();
            assert_eq!((c.capacity, c.items[0].id()), (capacity, 12345));
            assert_eq!(&body[end..end+4], &0f32.to_be_bytes());
            game.inventory.process_appliance_food(6000, [(wx, wy)].into()).unwrap();
            game.world_age = 10.;
            game.tick_composters();
            game.world_age += 336.;
            game.tick_composters();
            assert!(game.inventory.items_in(&slot).unwrap().is_empty());
            drop(game);
            std::fs::remove_file(path).unwrap();
        }
    }

    #[test]
    fn authored_composters_use_stock_classes_ranges_and_capacities() {
        let assets = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
        let data = nec_game::GameData::load(&assets, "Muldraugh, KY").unwrap();
        let mut game = Game::new(data.inventory(Box::new(nec_persist::MemoryStore::new()), 19));
        game.set_world(data.world.clone());
        let at = (10758, 9407, 0);
        for (name, cap, range) in [
            ("carpentry_02_116", 20, 0..10),
            ("carpentry_02_117", 20, 10..100),
            ("camping_01_19", 30, 0..10),
            ("camping_01_20", 30, 10..100),
        ] {
            let sprite = data.world.tiles().sprite_id(name).unwrap();
            let load = || game.compost_chunk(at, 1, sprite).unwrap().1;
            let ObjectBody::Custom { class: 23, special: true, header: 0x40, body } = load()
                else { panic!("wrong composter class") };
            let end = body.len() - 16;
            let c = nec_proto::item::ItemContainerData::decode(&body[3..end]).unwrap();
            assert!(c.explored && c.items.is_empty());
            assert_eq!(c.capacity, cap);
            let amount = f32::from_be_bytes(body[end..end+4].try_into().unwrap());
            assert!(range.contains(&(amount as i32)));
            let ObjectBody::Custom { body: again, .. } = load() else { unreachable!() };
            assert_eq!(body, again);
        }
    }
}
