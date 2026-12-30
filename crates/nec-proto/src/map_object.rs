//! The class of a map object and the body that class adds to `IsoObject.save`
//! (`docs/M4-PERSISTENCE.md` 6f).
//!
//! A chunk square lists its objects, each starting `serialise`, `classId`, `spriteId`,
//! `bitHeader`. The class id decides behaviour: a door blocks the player only if it
//! is an `IsoDoor` (17), a window only if it is an `IsoWindow` (26). The sprite id
//! after it only draws the object. Both classes append a body after the bit header
//! (`codec-spec.csv` `IsoDoor.save` rows 41-50, `IsoWindow.save` rows 41-60).

use crate::writer::{put_i32, put_utf};

/// `flagsObj` bit 2: the object is in its square's special-object list.
pub const FLAG_SPECIAL_OBJECT: u8 = 2;

/// `IsoObject` in the class registry (`game-data.md`).
pub const CLASS_OBJECT: u8 = 0;
pub const CLASS_BROKEN_GLASS: u8 = 20;
/// `IsoWindowFrame`, which appends its orientation byte after the object base.
pub const CLASS_WINDOW_FRAME: u8 = 41;
/// `IsoCurtain`.
pub const CLASS_CURTAIN: u8 = 8;
/// `IsoRadio`.
pub const CLASS_RADIO: u8 = 9;
/// `IsoTelevision`.
pub const CLASS_TELEVISION: u8 = 10;
/// `IsoBarbecue`.
pub const CLASS_BARBECUE: u8 = 12;
pub(crate) const BARBECUE_FIXED_BODY_LEN: usize = 1 + 4 + 1 + 4 + 4;
/// Stock laundry appliance classes from the IsoObject factory registry.
pub const CLASS_CLOTHING_DRYER: u8 = 13;
pub const CLASS_CLOTHING_WASHER: u8 = 14;
pub const CLASS_COMBINATION_WASHER_DRYER: u8 = 34;
pub const CLASS_STACKED_WASHER_DRYER: u8 = 35;
/// `IsoFireplace`, used by ordinary stationary fireplaces and wood stoves.
pub const CLASS_FIREPLACE: u8 = 15;
pub const FIREPLACE_BODY_LEN: usize = 4 + 1 + 4 + 4;
/// `Stove`: `IsoStove` (stove and microwave; added with `AddObject`, not as a special object).
pub const CLASS_STOVE: u8 = 16;
/// `IsoStove.save` after `IsoObject.save`: activated, secondsTimer, maxTemperature,
/// firstTurnOn, broken.
pub const STOVE_BODY_LEN: usize = 1 + 4 + 4 + 1 + 1;
/// `Door`: `IsoDoor`.
pub const CLASS_DOOR: u8 = 17;
/// A placed `IsoCarBatteryCharger`.
pub const CLASS_CAR_BATTERY_CHARGER: u8 = 21;
/// `IsoGenerator`.
pub const CLASS_GENERATOR: u8 = 22;
/// IsoCompost created by MOCompost.lua.
pub const CLASS_COMPOST: u8 = 23;
/// `IsoMannequin`.
pub const CLASS_MANNEQUIN: u8 = 24;
/// `Window`: `IsoWindow`.
pub const CLASS_WINDOW: u8 = 26;
/// `IsoTree` (`M5-ZOMBIES.md` 6c5): a tree is drawn only if it is this class.
pub const CLASS_TREE: u8 = 28;
/// An authored room switch, serialized as `IsoLightSwitch`.
pub const CLASS_LIGHT_SWITCH: u8 = 29;
/// Factory IDs used by the 42.23 SyncIsoObject envelope.
pub const CLASS_THUMPABLE: u8 = 18;
pub const CLASS_BARRICADE: u8 = 27;
pub const CLASS_FEEDING_TROUGH: u8 = 37;
pub const CLASS_HUTCH: u8 = 38;
pub const CLASS_BUTCHER_HOOK: u8 = 40;

/// Stock `IsoMannequin.setCustomSettingsToItem` for the authored scarecrow.
pub fn scarecrow_item_settings(sprite: i32) -> Vec<u8> {
    let mut settings = crate::WORLD_VERSION.to_be_bytes().to_vec();
    ObjectBody::Custom {
        class: CLASS_MANNEQUIN,
        special: false,
        header: 0,
        body: scarecrow_body(),
    }
    .write_save(sprite, &mut settings);
    settings
}

/// Stock placement adds the condition table and render offset before
/// IsoMannequin.save writes the same visual and empty clothing container.
pub fn placed_scarecrow_body(condition: u8, maximum: u8) -> Vec<u8> {
    use crate::classes::{LuaTable, LuaValue};
    let mut state = LuaTable::default();
    state.insert_num("value", f64::from(condition));
    state.insert_num("max", f64::from(maximum));
    let mut body = (4u16 | 128).to_be_bytes().to_vec();
    LuaTable(vec![(
        LuaValue::Str("itemCondition".into()),
        LuaValue::Table(state),
    )])
    .write(&mut body);
    body.extend((-16.0f32).to_be_bytes());
    body.extend(scarecrow_body());
    body
}

fn scarecrow_body() -> Vec<u8> {
    let mut container = crate::item::ItemContainerData::new("mannequin", 50);
    container.explored = true;
    mannequin_body(0, false, "MannequinScarecrow02", "pose01", "Male_Scarecrow", &container, &[])
}

/// IsoMannequin.save references worn garments by compressed save order.
/// Resolve persistent IDs afresh so removed clothing never changes slots.
pub fn mannequin_body(direction: u8, female: bool, script: &str, pose: &str, texture: &str,
    container: &crate::item::ItemContainerData, worn: &[(String, i32)]) -> Vec<u8> {
    let mut body = vec![direction, 1, u8::from(female), 0, 0];
    put_utf(&mut body, script);
    put_utf(&mut body, pose);
    // HumanVisual: white skin tint, explicit texture, empty hair and beard.
    body.extend([0x78, 255, 255, 255, 255, 255, 255]);
    put_utf(&mut body, texture);
    put_utf(&mut body, "");
    put_utf(&mut body, "");
    for _ in 0..3 {
        body.push(18);
        body.extend([0; 18]);
    }
    body.extend([0, 0, 0, 0]); // body overlays, empty non-attached hair, flags2
    body.push(1);
    put_i32(&mut body, -1); // unassigned container ID
    container.write(&mut body);
    let order = crate::item::saved_order(&container.items);
    let count = body.len();
    body.push(0);
    for (location, id) in worn.iter().take(127) {
        if let Some(i) = order.iter().position(|item| item.id() == *id).and_then(|i| i16::try_from(i).ok()) {
            put_utf(&mut body, location);
            body.extend(i.to_be_bytes());
            body[count] += 1;
        }
    }

    body
}

/// `IsoWaveSignal.save` adds a presence byte and the saved device after `IsoObject.save`.
pub fn wave_signal_body(device: &crate::tails::DeviceData) -> ObjectBody {
    let mut body = vec![1];
    device.write(&mut body);
    ObjectBody::Custom {
        class: if device.is_television { CLASS_TELEVISION } else { CLASS_RADIO },
        special: false,
        header: 0,
        body,
    }
}

/// The extra a captured erosion tree carries: its object's own sprite is `main`, with one
/// attached child sprite and a name from the erosion dictionary.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ErosionTree {
    pub main: i32,
    pub attached: i32,
    /// `WorldDictionary` object-name id (the `NatureTrees` species, 0..=10).
    pub name_id: u8,
}

/// Stock NaturePlants and NatureBush records for a named, already placed plant.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SeasonalPlant {
    pub name: &'static str,
    pub children: Vec<i32>,
    pub fields: [u8; 3],
    pub species: u8,
    /// Current bush stage. Imported bushes may still grow to a later stage.
    pub bush_stage: Option<u8>,
    pub bloom: bool,
    pub season: u8,
    pub spawn_time: u16,
    pub bush_maximum: Option<u8>,
    pub wall: Option<PlantWall>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PlantWall {
    Vine([u8; 3]),
    /// Stock also serializes the grown upper sprite on its own wall.
    /// The client uses its ID to replace it when that wall is visible.
    AttachedVine { variant: u8, start: u8, host: usize, sprite: i32 },
    Crack { variant: u8, start: u8 },
}

/// A placed tree with an active NatureTrees category. The name is written
/// directly so a client does not need a WorldDictionary object-name entry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SeasonalTree {
    pub name: &'static str,
    pub canopy: Option<i32>,
    pub fields: [u8; 3],
    pub species: u8,
    pub stage: u8,
    pub max_stage: u8,
    pub spawn_time: u16,
    pub season: u8,
    pub log_yield: u8,
    pub damage: u16,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StreetCracks {
    pub variant: u8,
    pub max_stage: u8,
    pub start: u8,
    pub grass: bool,
}

/// What a map object is, with the body that goes with it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ObjectBody {
    /// A plain `IsoObject`: no body. Walls, floors, stairs and containers are this;
    /// they get their behaviour from the sprite's properties, not the class.
    Plain,
    /// A plain authored plant whose square must retain its stable object indexes.
    Groundcover,
    /// Plain wall whose neighbor-dependent erosion was resolved on first load.
    ErosionWall {
        fields: [u8; 3],
        overlay: Option<PlantWall>,
        /// StreetCracks shares the ground square with the wall category.
        street: Option<StreetCracks>,
    },
    /// NatureGeneric grass already resolved before the floor changed.
    ResolvedGrass,
    /// Imported sprite and attachments have a known name but no category clock.
    ImportedPlant(&'static str),
    Seasonal(SeasonalPlant),
    SeasonalTree(SeasonalTree),
    /// An existing NatureGeneric grass object with a native square category.
    GrowingGrass {
        noise: u8,
        soil: u8,
        magic: u8,
        tile: u8,
        /// WallVines object index, maximum stage and first growth tick.
        vine: Option<[u8; 3]>,
    },
    WaterReserve {
        amount: u32,
    },
    MovedPipedFixture {
        connected: bool,
        render_y_offset: i16,
    },
    ExternalWater,
    Custom {
        class: u8,
        special: bool,
        header: u8,
        body: Vec<u8>,
    },
    Door(DoorBody),
    Window(WindowBody),
    Curtain { open: bool, north: bool, closed_sprite: i32, open_sprite: i32 },
    /// An `IsoTree`: `IsoObject.save` then `u8 logYield` and `u8 damage / 10`.
    Tree {
        log_yield: u8,
        /// `IsoTree.damage`; written as `damage / 10`.
        damage: u16,
        /// An erosion tree as the reference writes it (`M5-ZOMBIES.md` 6c5): `None` is the bare
        /// tile with bit header 0.
        erosion: Option<ErosionTree>,
    },
}

impl ObjectBody {
    /// IsoObject.save writes all container slots, followed by the overlay
    /// name in the extended header when using the string representation.
    pub fn storage(containers: &[crate::item::ItemContainerData], overlay: Option<&str>) -> Self {
        Self::storage_with_labels(containers, overlay, None)
    }

    pub fn storage_with_labels(
        containers: &[crate::item::ItemContainerData],
        overlay: Option<&str>,
        labels: Option<&crate::table::Table>,
    ) -> Self {
        let mut flags: u16 = if overlay.is_some() { 2 | 256 | 512 } else { 2 };
        if labels.is_some() {
            flags |= 4;
        }
        let mut body = flags.to_be_bytes().to_vec();
        body.push(containers.len() as u8);
        for container in containers {
            container.write(&mut body);
        }
        if let Some(fields) = labels {
            crate::table::write_save(fields, &mut body);
        }
        if let Some(name) = overlay {
            put_utf(&mut body, name);
        }
        Self::Custom { class: CLASS_OBJECT, special: false, header: 64, body }
    }

    pub fn class_id(&self) -> u8 {
        match self {
            Self::Custom { class, .. } => *class,
            Self::Plain
            | Self::Groundcover | Self::ErosionWall { .. }
            | Self::WaterReserve { .. }
            | Self::MovedPipedFixture { .. }
            | Self::Seasonal(_) | Self::ImportedPlant(_) | Self::ResolvedGrass
            | Self::GrowingGrass { .. }
            | Self::ExternalWater => CLASS_OBJECT,
            Self::Door(_) => CLASS_DOOR,
            Self::Window(_) => CLASS_WINDOW,
            Self::Curtain { .. } => CLASS_CURTAIN,
            Self::Tree { .. } | Self::SeasonalTree(_) => CLASS_TREE,
        }
    }

    /// The object's `flagsObj` byte (`chunk-format.md`: bit 2 = in the square's special
    /// objects, bit 4 = a world object). **A door and a window are special objects**:
    /// the client only adds an object it loaded to the square's special list when this
    /// bit is set, and `isDoorBlockedTo` / `isWindowBlockedTo` walk that list, so a
    /// door with the right class and this bit clear is an `IsoDoor` that blocks nothing.
    /// `M4-PERSISTENCE.md` 6f does not mention the bit.
    pub fn flags_obj(&self) -> u8 {
        match self {
            Self::Custom { special, .. } => {
                if *special {
                    FLAG_SPECIAL_OBJECT
                } else {
                    0
                }
            }
            Self::Plain
            | Self::Groundcover | Self::ErosionWall { .. }
            | Self::WaterReserve { .. }
            | Self::MovedPipedFixture { .. }
            | Self::ExternalWater
            | Self::Seasonal(_) | Self::ImportedPlant(_) | Self::ResolvedGrass
            | Self::GrowingGrass { .. }
            | Self::Tree { .. } | Self::SeasonalTree(_) => 0,
            Self::Door(_) | Self::Window(_) | Self::Curtain { .. } => FLAG_SPECIAL_OBJECT,
        }
    }

    /// The sprite id written in the object's own prefix.
    pub fn sprite(&self, tile: i32) -> i32 {
        match self {
            // IsoDoor.load reads both poses but keeps the parent IsoObject sprite.
            Self::Door(d) if d.open && tile == d.closed_sprite => d.open_sprite,
            Self::Curtain { open, closed_sprite, open_sprite, .. } =>
                if *open { *open_sprite } else { *closed_sprite },
            // IsoWindow.load restores the state fields but leaves the current
            // sprite from IsoObject.load. Match the live sync precedence.
            Self::Window(w) if w.destroyed && w.glass_removed => {
                w.glass_removed_sprite.or(w.smashed_sprite).unwrap_or(tile)
            }
            Self::Window(w) if w.destroyed => w.smashed_sprite.unwrap_or(tile),
            Self::Window(w) if w.open => w.open_sprite.unwrap_or(tile),
            Self::Tree {
                erosion: Some(tree),
                ..
            } => tree.main,
            _ => tile,
        }
    }

    /// The `bitHeader`: 0, or `0x17` for an erosion tree (attached 1, exactly one 2, name 4,
    /// `doNotSync` 16).
    pub fn bit_header(&self) -> u8 {
        match self {
            Self::Custom { header, .. } => *header,
            Self::Seasonal(_) | Self::ImportedPlant(_) | Self::SeasonalTree(_) => 0x14, // doNotSync and explicit object name
            Self::ResolvedGrass | Self::GrowingGrass { .. } => 4,
            Self::Tree {
                erosion: Some(_), ..
            } => 0x17,
            Self::WaterReserve { .. } | Self::MovedPipedFixture { .. } | Self::ExternalWater => {
                0x40
            }
            _ => 0,
        }
    }

    /// The bytes after the object's `bitHeader`.
    pub fn write_save(&self, sprite: i32, out: &mut Vec<u8>) {
        self.write_save_with_attachments(sprite, &[], None, &[], None, None, out);
    }

    pub(crate) fn write_save_with_attachments(
        &self,
        sprite: i32,
        attached: &[i32],
        overlay: Option<i32>,
        wall_marks: &[(f32, i32)],
        tint: Option<[f32; 3]>,
        sign: Option<(u8, [f32; 3])>,
        out: &mut Vec<u8>,
    ) {
        let attached = match self {
            Self::Seasonal(plant) => plant.children.as_slice(),
            Self::SeasonalTree(tree) => tree.canopy.as_slice(),
            _ => attached,
        };
        let class = self.class_id();
        out.extend_from_slice(&[1, class]);
        if class != 27 {
            // IsoBarricade has its own direct serialized body.
            put_i32(out, self.sprite(sprite));
            // IsoObject.save puts wall splats before class-specific fields.
            // Only basic map walls, windows and fences use this path.
            let marks = if self.bit_header() == 0 {
                &wall_marks[wall_marks.len().saturating_sub(32)..]
            } else {
                &[]
            };
            // The color precedes the secondary header, after any name fields.
            // Named and pre-tinted custom bodies already encode their own prefix.
            let tint = tint.filter(|_| self.bit_header() & 0x0d == 0);
            let sign = sign.filter(|_| self.bit_header() & 64 == 0);
            let custom_lock = match self {
                Self::Door(door) => door.custom_lock,
                _ => None,
            };
            let header = self.bit_header() | (u8::from(tint.is_some()) << 3)
                | if marks.is_empty() && sign.is_none() && custom_lock.is_none() { 0 } else { 64 };
            // Existing attached sprites, such as an erosion tree's canopy, have
            // their own full save body. Static sprite attachments use default data.
            let count = if header & 1 == 0 {
                (attached.len() + usize::from(overlay.is_some())).min(255)
            } else {
                0
            };
            out.push(header | u8::from(count != 0) | (u8::from(count == 1) << 1));
            if count > 1 {
                out.push(count as u8);
            }
            // TileOverlays inserts before authored attachments, with multiplyObjectAlpha.
            let mut remaining = count;
            if let Some(id) = overlay.filter(|_| count != 0) {
                put_i32(out, id);
                out.push(0x10);
                out.extend(1.0_f32.to_be_bytes());
                remaining -= 1;
            }
            for &child in &attached[..remaining] {
                put_i32(out, child);
                out.push(0x08); // copyTargetAlpha, the IsoSpriteInstance default
            }
            if let Some(rgb) = tint {
                out.extend(rgb.map(|v| (v.clamp(0.0, 1.0) * 255.0 - 128.0) as i8 as u8));
            }
            if !marks.is_empty() || sign.is_some() || custom_lock.is_some() {
                let flags = u16::from(!marks.is_empty()) | (u16::from(custom_lock.is_some()) << 2)
                    | if sign.is_some() { 0x700 } else { 0 };
                out.extend(flags.to_be_bytes());
            }
            if !marks.is_empty() {
                out.push(marks.len() as u8);
                for &(age, id) in marks {
                    out.extend(age.to_be_bytes());
                    put_i32(out, id);
                }
            }
            if let Some(value) = custom_lock {
                use crate::table::{write_save, Value};
                write_save(&vec![(Value::Text("CustomLock".into()), Value::Bool(value))], out);
            }
            if let Some((id, rgb)) = sign {
                put_utf(out, &format!("constructedobjects_signs_01_{id}"));
                out.extend(rgb.map(|v| (v * 255.0 - 128.0) as i8 as u8));
                out.push(127);
            }
        }
        self.write_body(out);
    }

    pub fn to_remote(&self, sprite: i32, square: (i32, i32, i32), index: i32) -> Vec<u8> {
        let mut out = Vec::new();
        self.write_save(sprite, &mut out);
        for value in [square.0, square.1, square.2, index] {
            put_i32(&mut out, value);
        }
        out.extend_from_slice(&[u8::from(self.flags_obj() & FLAG_SPECIAL_OBJECT != 0), 0]);
        out
    }

    pub fn write_body(&self, out: &mut Vec<u8>) {
        match self {
            Self::Plain | Self::Groundcover | Self::ErosionWall { .. } => {}
            Self::SeasonalTree(tree) => {
                out.push(8);
                put_utf(out, tree.name);
                out.push(tree.log_yield);
                out.push((tree.damage / 10).min(255) as u8);
            }
            Self::Seasonal(SeasonalPlant { name, .. }) | Self::ImportedPlant(name) => {
                out.push(8);
                put_utf(out, name);
            }
            Self::ResolvedGrass | Self::GrowingGrass { .. } => out.push(2), // IsoObject.save compact Grass name
            Self::Custom { body, .. } => out.extend_from_slice(body),
            Self::WaterReserve { amount } => {
                out.extend(4u16.to_be_bytes()); // IsoObject's second header: mod data
                write_water_amount(out, f64::from(*amount));
            }
            Self::ExternalWater => {
                out.extend(36_u16.to_be_bytes());
                write_fixture_plumbing(out, true);
            }
            Self::MovedPipedFixture {
                connected,
                render_y_offset,
            } => {
                let header =
                    4_u16 | (u16::from(*connected) << 5) | (u16::from(*render_y_offset != 0) << 7);
                out.extend(header.to_be_bytes());
                write_fixture_plumbing(out, *connected);
                if *render_y_offset != 0 {
                    out.extend(f32::from(*render_y_offset).to_be_bytes());
                }
            }
            Self::Door(door) => door.write(out),
            Self::Window(window) => window.write(out),
            Self::Curtain { open, north, closed_sprite, open_sprite } => {
                out.extend([u8::from(*open), u8::from(*north)]);
                out.extend(1000_i32.to_be_bytes());
                out.extend(0_i32.to_be_bytes());
                let alternate = if *open { closed_sprite } else { open_sprite };
                out.extend(alternate.to_be_bytes());
            }
            Self::Tree {
                log_yield,
                damage,
                erosion,
            } => {
                if let Some(tree) = erosion {
                    put_i32(out, tree.attached);
                    out.push(0x08); // copyTargetAlpha, the default
                    out.extend([4, tree.name_id]); // name block: an id from the dictionary
                }
                out.push(*log_yield);
                out.push((*damage / 10).min(255) as u8);
            }
        }
    }
}

pub fn write_fixture_plumbing(out: &mut Vec<u8>, connected: bool) {
    use crate::classes::{LuaTable, LuaValue};
    LuaTable(vec![(
        LuaValue::Str("canBeWaterPiped".into()),
        LuaValue::Bool(!connected),
    )])
    .write(out);
}

pub fn write_water_amount(out: &mut Vec<u8>, amount: f64) {
    put_i32(out, 1);
    out.push(0); // Kahlua string key
    crate::write_utf(out, "waterAmount");
    out.push(1); // Kahlua double value
    out.extend(amount.to_be_bytes());
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LaundryKind {
    Dryer,
    Washer,
    Combination,
    Stacked,
}

impl LaundryKind {
    pub(crate) fn from_class(class: u8) -> Option<Self> {
        match class {
            CLASS_CLOTHING_DRYER => Some(Self::Dryer),
            CLASS_CLOTHING_WASHER => Some(Self::Washer),
            CLASS_COMBINATION_WASHER_DRYER => Some(Self::Combination),
            CLASS_STACKED_WASHER_DRYER => Some(Self::Stacked),
            _ => None,
        }
    }

    fn class(self) -> u8 {
        match self {
            Self::Dryer => CLASS_CLOTHING_DRYER,
            Self::Washer => CLASS_CLOTHING_WASHER,
            Self::Combination => CLASS_COMBINATION_WASHER_DRYER,
            Self::Stacked => CLASS_STACKED_WASHER_DRYER,
        }
    }

    pub(crate) fn saved_len(self) -> usize {
        match self {
            Self::Dryer => 1,
            Self::Washer => 5,
            Self::Stacked => 6,
            Self::Combination => 7,
        }
    }
}

/// Stock washer logic saves activation and its last update hour. Dryer logic
/// only saves activation. Combos put the mode byte before those two bodies.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LaundrySave {
    pub washing: bool,
    pub drying: bool,
    pub wash_last_update: f32,
    pub dryer_mode: bool,
}

impl Default for LaundrySave {
    fn default() -> Self {
        Self {
            washing: false,
            drying: false,
            wash_last_update: -1.0,
            dryer_mode: false,
        }
    }
}

impl LaundrySave {
    pub fn body(
        self,
        kind: LaundryKind,
        containers: &[crate::item::ItemContainerData],
        plumbed: bool,
    ) -> ObjectBody {
        self.object_body(kind, containers, false, plumbed.then_some(true))
    }

    pub fn moved_body(
        self,
        kind: LaundryKind,
        container: crate::item::ItemContainerData,
        plumbing: Option<bool>,
    ) -> ObjectBody {
        self.object_body(kind, std::slice::from_ref(&container), true, plumbing)
    }

    fn object_body(
        self,
        kind: LaundryKind,
        containers: &[crate::item::ItemContainerData],
        moved: bool,
        plumbing: Option<bool>,
    ) -> ObjectBody {
        let mut body = Vec::new();
        let flags = 2_u16
            | (u16::from(plumbing.is_some()) << 2)
            | (u16::from(plumbing == Some(true)) << 5)
            | (u16::from(moved) << 11);
        body.extend(flags.to_be_bytes());
        body.push(containers.len() as u8);
        for container in containers {
            container.write(&mut body);
        }
        if let Some(connected) = plumbing {
            write_fixture_plumbing(&mut body, connected);
        }
        if kind == LaundryKind::Combination {
            body.push(u8::from(self.dryer_mode));
        }
        if kind != LaundryKind::Dryer {
            body.push(u8::from(self.washing));
            body.extend(self.wash_last_update.to_be_bytes());
        }
        if kind != LaundryKind::Washer {
            body.push(u8::from(self.drying));
        }
        ObjectBody::Custom {
            class: kind.class(),
            special: moved,
            header: 0x40,
            body,
        }
    }
}

/// The class-specific save fields of an `IsoFireplace` after its base container.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct FireplaceSave {
    pub fuel_minutes: i32,
    pub lit: bool,
    pub last_update: f32,
    pub minutes_since_extinguished: i32,
}

/// IsoCompost.save includes the explored container before the class fields.
pub fn compost_body(mut container: crate::item::ItemContainerData, amount: f32, last_updated: f32) -> ObjectBody {
    container.explored = true;
    let mut body = vec![0, 2, 1];
    container.write(&mut body);
    body.extend(amount.to_be_bytes());
    body.extend(last_updated.to_be_bytes());
    body.extend(100_i32.to_be_bytes());
    body.extend(100_i32.to_be_bytes());
    ObjectBody::Custom { class: CLASS_COMPOST, special: true, header: 0x40, body }
}

impl FireplaceSave {
    pub fn body(self, container: &crate::item::ItemContainerData) -> ObjectBody {
        // IsoFireplace.addToWorld does not create containers from its sprite.
        let mut body = vec![0, 2, 1]; // base container flag and count
        container.write(&mut body);
        body.extend(self.fuel_minutes.to_be_bytes());
        body.push(u8::from(self.lit));
        body.extend(self.last_update.to_be_bytes());
        body.extend(self.minutes_since_extinguished.to_be_bytes());
        ObjectBody::Custom { class: CLASS_FIREPLACE, special: false, header: 0x40, body }
    }

    pub fn encode_state_change(self, x: i32, y: i32, z: i32, index: i16) -> Vec<u8> {
        let mut out = vec![0]; // square object
        for coordinate in [x, y, z] {
            out.extend((coordinate as f32).to_be_bytes());
        }
        out.extend(i32::from(index).to_be_bytes());
        out.push(10); // IsoObjectChange.STATE
        out.extend(self.fuel_minutes.to_be_bytes());
        out.push(u8::from(self.lit));
        out
    }
}

/// `IsoBarbecue.save`, followed by the independent flags for the live state change.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BarbecueSave {
    pub fire: FireplaceSave,
    pub has_tank: bool,
    pub propane_sprites: Option<(i32, i32)>,
}

impl BarbecueSave {
    pub fn body(self) -> ObjectBody {
        // IsoBarbecue.addToWorld creates its container from the sprite.
        let mut body = vec![u8::from(self.has_tank)];
        body.extend(self.fire.fuel_minutes.to_be_bytes());
        body.push(u8::from(self.fire.lit));
        body.extend(self.fire.last_update.to_be_bytes());
        body.extend(self.fire.minutes_since_extinguished.to_be_bytes());
        if let Some((normal, no_tank)) = self.propane_sprites {
            for sprite in [normal, no_tank] {
                body.push(1);
                body.extend(sprite.to_be_bytes());
            }
        } else {
            body.extend([0, 0]);
        }
        ObjectBody::Custom { class: CLASS_BARBECUE, special: false, header: 0, body }
    }

    pub fn encode_state_change(self, x: i32, y: i32, z: i32, index: i16) -> Vec<u8> {
        let mut out = self.fire.encode_state_change(x, y, z, index);
        out.push(u8::from(self.has_tank));
        out.push(u8::from(!self.fire.lit && self.fire.minutes_since_extinguished > 0));
        out
    }
}

/// The saved state of an `IsoStove`; its containers come from the sprite like a plain object's.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct StoveSave {
    pub activated: bool,
    pub seconds_timer: i32,
    pub max_temperature: f32,
    pub first_turn_on: bool,
    pub broken: bool,
}

impl Default for StoveSave {
    fn default() -> Self {
        Self { activated: false, seconds_timer: -1, max_temperature: 0.0, first_turn_on: true, broken: false }
    }
}

impl StoveSave {
    pub fn body(self) -> ObjectBody {
        let mut body = vec![u8::from(self.activated)];
        body.extend(self.seconds_timer.to_be_bytes());
        body.extend(self.max_temperature.to_be_bytes());
        body.extend([u8::from(self.first_turn_on), u8::from(self.broken)]);
        ObjectBody::Custom { class: CLASS_STOVE, special: false, header: 0, body }
    }
}

/// Stock `IsoLightSwitch.save` for a non-modifiable room switch.
pub fn room_light_switch(room_id: i64, active: bool) -> ObjectBody {
    light_switch(room_id, true, active, None)
}

pub fn light_switch(
    room_id: i64,
    light_room: bool,
    active: bool,
    bulb_color: Option<[f32; 3]>,
) -> ObjectBody {
    let settings = bulb_color.map(LampSettings::new);
    light_switch_body(room_id, light_room, active, settings.as_ref())
}

/// Mutable fields shared by IsoLightSwitch.save and SyncCustomLightSettings.
#[derive(Clone, Debug, PartialEq)]
pub struct LampSettings {
    pub use_battery: bool,
    pub has_battery: bool,
    pub bulb: Option<String>,
    pub power: f32,
    pub delta: f32,
    pub color: [f32; 3],
}

impl LampSettings {
    pub fn new(color: [f32; 3]) -> Self {
        Self {
            use_battery: false,
            has_battery: false,
            bulb: Some("Base.LightBulb".into()),
            power: 0.0,
            delta: 0.00025,
            color,
        }
    }

    fn write(&self, out: &mut Vec<u8>) {
        out.extend([self.use_battery as u8, self.has_battery as u8, self.bulb.is_some() as u8]);
        if let Some(bulb) = &self.bulb {
            put_utf(out, bulb);
        }
        for value in [self.power, self.delta].into_iter().chain(self.color) {
            out.extend(value.to_be_bytes());
        }
    }

    pub fn sync(&self, object: crate::timed_action::ObjectRef, active: bool) -> Vec<u8> {
        let mut out = vec![1]; // NetObject, placed object
        out.extend(object.index.to_be_bytes());
        out.extend(object.x.to_be_bytes());
        out.extend(object.y.to_be_bytes());
        out.extend([object.z as u8, active as u8, 1]);
        self.write(&mut out);
        out
    }
}

pub fn light_switch_body(
    room_id: i64,
    light_room: bool,
    active: bool,
    settings: Option<&LampSettings>,
) -> ObjectBody {
    let mut body = vec![u8::from(light_room)];
    body.extend(room_id.to_be_bytes());
    body.extend([u8::from(active), u8::from(settings.is_some())]);
    if let Some(settings) = settings {
        settings.write(&mut body);
    }
    body.extend((-1_i64).to_be_bytes()); // lastMinuteStamp
    body.extend((-1_i32).to_be_bytes()); // bulbBurnMinutes
    ObjectBody::Custom {
        class: CLASS_LIGHT_SWITCH,
        special: false,
        header: 0,
        body,
    }
}

/// The mutable part of a placed charger's save and `SyncIsoObject` state.
pub struct CarBatteryChargerSync<'a> {
    pub battery: Option<&'a crate::item::ItemRecord>,
    pub activated: bool,
    pub charge_rate: f32,
}

impl CarBatteryChargerSync<'_> {
    pub fn body(&self, charger: &crate::item::ItemRecord, last_update: f32) -> ObjectBody {
        let mut body = Vec::new();
        crate::vehicle::sized_item(&mut body, Some(charger.as_bytes()));
        self.write_battery_state(&mut body);
        body.extend(last_update.to_be_bytes());
        body.extend(self.charge_rate.to_be_bytes());
        ObjectBody::Custom {
            class: CLASS_CAR_BATTERY_CHARGER,
            special: true,
            header: 0,
            body,
        }
    }

    pub fn encode(&self) -> Vec<u8> {
        let mut body = Vec::new();
        self.write_battery_state(&mut body);
        body.extend(self.charge_rate.to_be_bytes());
        body
    }

    fn write_battery_state(&self, out: &mut Vec<u8>) {
        crate::vehicle::sized_item(out, self.battery.map(crate::item::ItemRecord::as_bytes));
        out.push(u8::from(self.activated));
    }
}

/// Class 22's saved state and its independent `SyncIsoObject` body.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct GeneratorSync {
    pub fuel: f32,
    pub condition: i32,
    pub activated: bool,
    pub connected: bool,
}

impl GeneratorSync {
    pub fn body(self, variant: &str, power_draw: f32, last_hour: i32) -> ObjectBody {
        use crate::classes::{LuaTable, LuaValue};
        let mut body = 4_u16.to_be_bytes().to_vec(); // IsoObject second header: mod data.
        LuaTable(vec![
            (
                LuaValue::Str("generatorFullType".to_owned()),
                LuaValue::Str(variant.to_owned()),
            ),
            (
                LuaValue::Str("totalPowerDraw".to_owned()),
                LuaValue::Num(f64::from(power_draw)),
            ),
        ])
        .write(&mut body);
        body.extend([u8::from(self.connected), u8::from(self.activated)]);
        body.extend(self.fuel.to_be_bytes());
        body.extend(self.condition.to_be_bytes());
        body.extend(last_hour.to_be_bytes());
        ObjectBody::Custom {
            class: CLASS_GENERATOR,
            special: true,
            header: 64,
            body,
        }
    }

    pub fn encode(self) -> Vec<u8> {
        let mut body = self.fuel.to_be_bytes().to_vec();
        body.extend(self.condition.to_be_bytes());
        body.extend([u8::from(self.activated), u8::from(self.connected)]);
        body
    }
}

#[cfg(test)]
mod generator_tests {
    use super::*;

    #[test]
    fn generator_save_and_sync_use_different_native_field_orders() {
        let state = GeneratorSync {
            fuel: 7.5,
            condition: 90,
            activated: false,
            connected: true,
        };
        let saved = state.body("Base.Generator", 0.15, -1);
        let wire = saved.to_remote(301, (10755, 9413, 0), 4);
        assert_eq!(&wire[..7], &[1, 22, 0, 0, 1, 45, 64]);
        assert_eq!(&wire[7..9], &[0, 4]);
        let tail = wire.len() - 18 - 14;
        assert_eq!(
            &wire[tail..tail + 14],
            &[1, 0, 64, 240, 0, 0, 0, 0, 0, 90, 255, 255, 255, 255]
        );
        assert_eq!(&wire[wire.len() - 2..], &[1, 0]);
        assert_eq!(state.encode(), [64, 240, 0, 0, 0, 0, 0, 90, 0, 1]);
    }
}

#[cfg(test)]
mod charger_tests {
    use super::*;
    use crate::item::ItemRecord;

    #[test]
    fn car_battery_charger_save_contains_both_items_and_sync_only_contains_the_battery() {
        let charger = ItemRecord::plain(9, 18);
        let battery = ItemRecord::plain(10, 19);
        let state = CarBatteryChargerSync {
            battery: Some(&battery),
            activated: true,
            charge_rate: 1.0 / 6.0,
        };
        let battery_bytes = [1, 0, 0, 0, 8, 0, 10, 255, 0, 0, 0, 19, 0, 1];
        let saved = state.body(&charger, 2.5).to_remote(-1, (4, 5, 0), 2);
        assert_eq!(&saved[..7], &[1, 21, 255, 255, 255, 255, 0]);
        assert_eq!(&saved[7..20], &[1, 0, 0, 0, 8, 0, 9, 255, 0, 0, 0, 18, 0]);
        assert_eq!(&saved[20..34], &battery_bytes);
        assert_eq!(&saved[34..38], &2.5_f32.to_be_bytes());
        assert_eq!(&saved[38..42], &state.charge_rate.to_be_bytes());
        assert_eq!(&saved[saved.len() - 2..], &[1, 0]);
        let sync = state.encode();
        assert_eq!(&sync[..14], &battery_bytes);
        assert_eq!(&sync[14..], &state.charge_rate.to_be_bytes());
        let empty = CarBatteryChargerSync {
            battery: None,
            activated: false,
            ..state
        };
        assert_eq!(empty.encode(), [0, 0, 62, 42, 170, 171]);
    }
}

/// The window body of `SyncIsoObject` (197), written out in `M4-PERSISTENCE.md` 6f
/// because `codec-spec.csv` has no `IsoWindow` rows for the packet: six fields after
/// the shared envelope.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WindowSync {
    pub open: bool,
    pub destroyed: bool,
    pub locked: bool,
    pub perma_locked: bool,
    pub glass_removed: bool,
    pub health: i32,
}

impl WindowSync {
    pub const LEN: usize = 5 + 4;

    /// `None` unless the body is exactly the six fields with 0/1 flags.
    pub fn parse(body: &[u8]) -> Option<Self> {
        if body.len() != Self::LEN || body[..5].iter().any(|flag| *flag > 1) {
            return None;
        }
        Some(Self {
            open: body[0] != 0,
            destroyed: body[1] != 0,
            locked: body[2] != 0,
            perma_locked: body[3] != 0,
            glass_removed: body[4] != 0,
            health: i32::from_be_bytes(body[5..9].try_into().ok()?),
        })
    }

    pub fn encode(&self) -> Vec<u8> {
        let mut out = vec![
            u8::from(self.open),
            u8::from(self.destroyed),
            u8::from(self.locked),
            u8::from(self.perma_locked),
            u8::from(self.glass_removed),
        ];
        put_i32(&mut out, self.health);
        out
    }
}

/// `IsoDoor.save` rows 41-50.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DoorBody {
    /// `0` is closed, which is what blocks.
    pub open: bool,
    pub locked: bool,
    /// `true` blocks the north/south edge of the square, `false` the east/west one.
    /// A door sent with the wrong value is in the square's object list and blocks the
    /// wrong edge.
    pub north: bool,
    pub health: i32,
    pub max_health: i32,
    pub closed_sprite: i32,
    pub open_sprite: i32,
    /// The building's lock id; `-1` for a door with no key.
    pub key_id: i32,
    pub locked_by_key: bool,
    /// Bit 1 has a curtain, bit 2 open, bit 4 inside.
    pub curtain: u8,
    /// IsoObject mod data, serialized before the class-specific door body.
    pub custom_lock: Option<bool>,
    /// Chunk ordering only. IsoDoor.save does not serialize this field.
    pub preceding_items: Option<usize>,
}

impl DoorBody {
    /// A fresh door as the constructor makes it: closed unless the tile is the open
    /// sprite, no key, no curtain, `health == maxHealth`.
    pub fn new(north: bool, health: i32, closed_sprite: i32, open_sprite: i32) -> Self {
        Self {
            open: false,
            locked: false,
            north,
            health,
            max_health: health,
            closed_sprite,
            open_sprite,
            key_id: -1,
            locked_by_key: false,
            curtain: 0,
            custom_lock: None,
            preceding_items: None,
        }
    }

    pub fn write(&self, out: &mut Vec<u8>) {
        out.push(u8::from(self.open));
        out.push(u8::from(self.locked));
        out.push(u8::from(self.north));
        put_i32(out, self.health);
        put_i32(out, self.max_health);
        put_i32(out, self.closed_sprite);
        put_i32(out, self.open_sprite);
        put_i32(out, self.key_id);
        out.push(u8::from(self.locked_by_key));
        out.push(self.curtain);
    }

    /// The length of the body: three flags, five `i32`, a flag and the curtain byte.
    pub const LEN: usize = 3 + 4 * 5 + 1 + 1;
}

/// `IsoWindow.save` rows 41-60.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WindowBody {
    pub open: bool,
    pub north: bool,
    pub health: i32,
    pub locked: bool,
    pub perma_locked: bool,
    pub destroyed: bool,
    pub glass_removed: bool,
    /// Each is written as `u8 present` and, when present, the `i32` id. A present id
    /// is what tells the client the window has that state at all.
    pub open_sprite: Option<i32>,
    pub closed_sprite: Option<i32>,
    pub smashed_sprite: Option<i32>,
    pub glass_removed_sprite: Option<i32>,
    pub max_health: i32,
}

impl WindowBody {
    pub fn write(&self, out: &mut Vec<u8>) {
        out.push(u8::from(self.open));
        out.push(u8::from(self.north));
        put_i32(out, self.health);
        out.push(u8::from(self.locked));
        out.push(u8::from(self.perma_locked));
        out.push(u8::from(self.destroyed));
        out.push(u8::from(self.glass_removed));
        for sprite in [
            self.open_sprite,
            self.closed_sprite,
            self.smashed_sprite,
            self.glass_removed_sprite,
        ] {
            match sprite {
                Some(id) => {
                    out.push(1);
                    put_i32(out, id);
                }
                None => out.push(0),
            }
        }
        put_i32(out, self.max_health);
    }

    /// The length of the body when all four sprites are present: four flags and the
    /// north byte and open byte, `health`, then four `(u8, i32)` and `maxHealth`.
    pub const FULL_LEN: usize = 2 + 4 + 4 + 4 * 5 + 4;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn container_label_follows_slots_and_precedes_overlay() {
        use crate::{item::ItemContainerData, table::Value};
        let slots = [ItemContainerData::new("counter", 50)];
        let labels = vec![(
            Value::Text("counter_customContainerName".into()),
            Value::Text("Night shift".into()),
        )];
        let plain = bytes(&ObjectBody::storage(&slots, None));
        let overlay = bytes(&ObjectBody::storage(&slots, Some("overlay")));
        let named = bytes(&ObjectBody::storage_with_labels(
            &slots, Some("overlay"), Some(&labels),
        ));
        let mut expected = overlay[..plain.len()].to_vec();
        expected[1] |= 4;
        expected.extend_from_slice(b"\0\0\0\x01\0\0\x1bcounter_customContainerName\0\0\x0bNight shift");
        expected.extend_from_slice(&overlay[plain.len()..]);
        assert_eq!(named, expected);
    }

    fn bytes(body: &ObjectBody) -> Vec<u8> {
        let mut out = Vec::new();
        body.write_body(&mut out);
        out
    }

    #[test]
    fn custom_lamp_save_and_sync_share_the_bulb_and_battery_fields() {
        let object = crate::timed_action::ObjectRef { index: 3, x: 10744, y: 9415, z: 0 };
        let mut lamp = LampSettings::new([1.0, 0.0, 0.0]);
        lamp.use_battery = true;
        lamp.has_battery = true;
        lamp.power = 0.994;
        lamp.bulb = Some("Base.LightBulbRed".into());
        let sync = lamp.sync(object, false);
        assert_eq!(&sync[..19], &[1, 0, 3, 0, 0, 41, 248, 0, 0, 36, 199, 0, 0, 1, 1, 1, 1, 0, 17]);
        assert_eq!(&sync[19..36], b"Base.LightBulbRed");
        assert_eq!(&sync[36..40], &0.994_f32.to_be_bytes());
        let ObjectBody::Custom { body, .. } = light_switch_body(10, false, false, Some(&lamp)) else {
            panic!("expected lamp");
        };
        assert_eq!(&body[9..body.len() - 12], &sync[12..]);
        lamp.bulb = None;
        assert_eq!(lamp.sync(object, false).len(), 17 + 20);
    }

    #[test]
    fn an_erosion_tree_is_the_captured_byte_pattern() {
        // The capture: `1c <main> 17 <attached> 08 04 05 08 38`.
        let tree = ObjectBody::Tree {
            log_yield: 8,
            damage: 560,
            erosion: Some(ErosionTree {
                main: 100,
                attached: 103,
                name_id: 5,
            }),
        };
        assert_eq!((tree.sprite(103), tree.bit_header()), (100, 0x17));
        let mut out = Vec::new();
        tree.write_body(&mut out);
        assert_eq!(out, [0, 0, 0, 103, 8, 4, 5, 8, 56]);
    }

    #[test]
    fn class_ids_are_the_registry_ones() {
        assert_eq!(ObjectBody::Plain.class_id(), 0);
        assert_eq!(
            ObjectBody::Tree {
                log_yield: 3,
                damage: 160,
                erosion: None
            }
            .class_id(),
            28
        );
        assert_eq!(
            ObjectBody::Door(DoorBody::new(true, 500, 1, 3)).class_id(),
            17
        );
        let window = WindowBody {
            open: false,
            north: true,
            health: 1,
            locked: false,
            perma_locked: false,
            destroyed: false,
            glass_removed: false,
            open_sprite: None,
            closed_sprite: None,
            smashed_sprite: None,
            glass_removed_sprite: None,
            max_health: 1,
        };
        assert_eq!(ObjectBody::Window(window).class_id(), 26);
    }

    #[test]
    fn a_door_and_a_window_are_special_objects_and_a_plain_one_is_not() {
        assert_eq!(ObjectBody::Plain.flags_obj(), 0);
        assert_eq!(
            ObjectBody::Door(DoorBody::new(true, 500, 1, 3)).flags_obj(),
            2
        );
    }

    #[test]
    fn a_window_sync_body_is_five_flags_then_a_health_and_nothing_else() {
        let sync = WindowSync {
            open: true,
            destroyed: false,
            locked: false,
            perma_locked: true,
            glass_removed: false,
            health: 50,
        };
        let bytes = sync.encode();
        assert_eq!(bytes, [1, 0, 0, 1, 0, 0, 0, 0, 50]);
        assert_eq!(bytes.len(), WindowSync::LEN);
        assert_eq!(WindowSync::parse(&bytes), Some(sync));
        // A flag that is not 0 or 1, a short body and a long one are not window bodies.
        let mut bad = bytes.clone();
        bad[2] = 2;
        assert_eq!(WindowSync::parse(&bad), None);
        assert_eq!(WindowSync::parse(&bytes[..8]), None);
        let mut long = bytes;
        long.push(0);
        assert_eq!(WindowSync::parse(&long), None);
    }

    #[test]
    fn a_plain_object_has_no_body() {
        assert!(bytes(&ObjectBody::Plain).is_empty());
    }

    #[test]
    fn a_door_body_is_the_ten_fields_in_order() {
        let mut door = DoorBody::new(true, 500, 0x1111, 0x2222);
        door.key_id = 77;
        let out = bytes(&ObjectBody::Door(door));
        assert_eq!(out.len(), DoorBody::LEN);
        assert_eq!(out[0], 0, "open: closed is what blocks");
        assert_eq!(out[1], 0, "locked");
        assert_eq!(out[2], 1, "north");
        assert_eq!(&out[3..7], 500i32.to_be_bytes(), "health");
        assert_eq!(&out[7..11], 500i32.to_be_bytes(), "maxHealth");
        assert_eq!(&out[11..15], 0x1111i32.to_be_bytes(), "closedSprite");
        assert_eq!(&out[15..19], 0x2222i32.to_be_bytes(), "openSprite");
        assert_eq!(&out[19..23], 77i32.to_be_bytes(), "keyId");
        assert_eq!(out[23], 0, "lockedByKey");
        assert_eq!(out[24], 0, "curtain");
    }

    #[test]
    fn a_door_with_the_other_north_flips_only_that_byte() {
        let a = bytes(&ObjectBody::Door(DoorBody::new(true, 500, 5, 7)));
        let b = bytes(&ObjectBody::Door(DoorBody::new(false, 500, 5, 7)));
        let differing: Vec<usize> = (0..a.len()).filter(|i| a[*i] != b[*i]).collect();
        assert_eq!(differing, [2]);
    }

    #[test]
    fn a_window_body_writes_each_sprite_as_a_flag_and_an_id() {
        let window = WindowBody {
            open: false,
            north: false,
            health: 75,
            locked: false,
            perma_locked: false,
            destroyed: false,
            glass_removed: false,
            open_sprite: Some(10),
            closed_sprite: Some(11),
            smashed_sprite: None,
            glass_removed_sprite: Some(13),
            max_health: 75,
        };
        for (open, destroyed, removed, expected) in [
            (false, false, false, 11),
            (true, false, false, 10),
            (true, true, false, 12),
            (true, true, true, 13),
        ] {
            let object = ObjectBody::Window(WindowBody {
                open, destroyed, glass_removed: removed, smashed_sprite: Some(12),
                ..window.clone()
            });
            let mut save = Vec::new();
            object.write_save(11, &mut save);
            assert_eq!(i32::from_be_bytes(save[2..6].try_into().unwrap()), expected);
        }
        let out = bytes(&ObjectBody::Window(window.clone()));
        // Three present sprites cost five bytes each, the absent one a single byte.
        assert_eq!(out.len(), WindowBody::FULL_LEN - 4);
        assert_eq!(out[1], 0, "north = false");
        assert_eq!(&out[2..6], 75i32.to_be_bytes());
        assert_eq!(out[10], 1, "openSprite present");
        assert_eq!(&out[11..15], 10i32.to_be_bytes());
        assert_eq!(out[20], 0, "smashedSprite absent: no id follows");
        assert_eq!(out[21], 1, "glassRemovedSprite present");
        assert_eq!(&out[out.len() - 4..], 75i32.to_be_bytes(), "maxHealth last");
        let full = WindowBody {
            smashed_sprite: Some(12),
            ..window
        };
        assert_eq!(bytes(&ObjectBody::Window(full)).len(), WindowBody::FULL_LEN);
    }
}
