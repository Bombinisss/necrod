//! The server's model of where items are: containers on map objects, players'
//! inventories, corpses, bags inside containers, and items lying on the ground.
//!
//! One rule from `docs/M4-PERSISTENCE.md` section 1 shapes everything: **an item
//! lives in exactly one place**, and a change is durable *before* anyone is told
//! about it. Every mutation therefore works on a copy of the containers it
//! touches, writes that copy to the [`Store`] as one batch, and only then
//! replaces the in-memory state. If the store refuses, nothing changed.
//!
//! Items are the bytes `InventoryItem.save` wrote (`nec_proto::item`); the model
//! reads an item's id, its registry id and, for a bag, its contents. It does not
//! understand the rest and does not need to.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::{io, sync::Arc};

use nec_persist::{CorpseSquare, Key, Store, StoreWrite};
use nec_proto::fluid::{FluidContainer, pack_color_channel};
use nec_proto::health::SavedProfile;
use nec_proto::inventory::ContainerId;
use nec_proto::item::{BagTail, ItemContainerData, ItemRecord, LiteratureTail};
use nec_proto::lifecycle::{DeadBody, WornItemDesc};
use nec_proto::tails::{AlarmClothingTail, AlarmTail, MapTail, MoveableTail, RadioTail};
use nec_world::TileContainers;

use crate::content::ItemContent;
use crate::electricity::Coverage;
use crate::item_build;
mod new_character;
pub use new_character::CharacterGrants;
use crate::loot::{LootTables, Rng, Spawn};
use crate::outfit_items::{HairModels, OutfitItems};
use crate::scripts::{ItemScript, ScriptCatalog};

mod animal_weight;
mod floor_incubation;
mod food_aging;

pub use food_aging::{food_rot_multiplier, rotten_food_due, sample_ambient_freezing};
mod annotated_maps;
mod spawned_loot;
mod loot_quality;
mod magazines;
pub use spawned_loot::{CargoKeys, SceneBag};
mod car_keys;
pub use car_keys::{CarPicker, LootCar};
mod stash_storage;
pub use stash_storage::StashFixture;
mod replenishment;
mod loot_location;
mod food_power;
pub use animal_weight::CarriedAnimalDefinition;
pub use floor_incubation::{fertile_floor_egg, floor_egg_hour_write};
pub use food_aging::WORLD_AGE_KEY;
use food_aging::{Location as FoodLocation, Storage as FoodStorage};
use food_power::{ApplianceSite, GeneratorProof};

/// `ItemContainer.capacity` before anything sets it.
pub const DEFAULT_CAPACITY: i32 = 50;
/// A character's main inventory: `none`, capacity 50 in the capture.
pub const PLAYER_INVENTORY_KIND: &str = "none";
const MALE_CORPSE_INVENTORY: &str = "inventorymale";
const FEMALE_CORPSE_INVENTORY: &str = "inventoryfemale";
/// Capacity of human corpses in both death packets and saved bodies.
const HUMAN_CORPSE_CAPACITY: i32 = 12;
const CORPSE_ID_KEY: &str = "last_corpse_id";
const ITEM_ID_RNG_KEY: &str = "item_id_rng";
/// Containers of these types are not real containers on the client
/// (`IsoObject.createContainersFromSpriteProperties` skips them).
const NOT_CONTAINERS: [&str; 6] = [
    "fruitbusha",
    "fruitbushb",
    "fruitbushc",
    "fruitbushd",
    "fruitbushe",
    "corn",
];
/// How much a ground square holds (`ItemContainer` of type `floor`).
const FLOOR_CAPACITY: f32 = 50.0;

/// An object on a square: `(x, y, z, index in the square's object list)`.
type ObjectAt = (i32, i32, i32, i16);

pub fn prepare_human_corpse_inventory(inventory: &mut ItemContainerData, female: bool) {
    inventory.kind = if female {
        FEMALE_CORPSE_INVENTORY
    } else {
        MALE_CORPSE_INVENTORY
    }
    .to_owned();
    inventory.capacity = HUMAN_CORPSE_CAPACITY;
}

fn decode_corpse_inventory(bytes: &[u8]) -> Result<ItemContainerData, nec_proto::DecodeError> {
    let mut inventory = ItemContainerData::decode(bytes)?;
    // Older Necrod saves carried the living inventory's capacity into the corpse.
    if inventory.capacity == DEFAULT_CAPACITY
        && matches!(
            inventory.kind.as_str(),
            MALE_CORPSE_INVENTORY | FEMALE_CORPSE_INVENTORY
        )
    {
        inventory.capacity = HUMAN_CORPSE_CAPACITY;
    }
    Ok(inventory)
}

/// What the server needs to know about the map to place containers.
pub trait WorldView {
    fn authored_map(&self) -> Option<&nec_world::WorldMap> {
        None
    }

    /// The sprite ids of the objects on a square, in object-list order, and the
    /// room it is in. `None` when no map data covers the square.
    fn square(&self, x: i32, y: i32, z: i32) -> Option<SquareView>;
    fn tile_containers(&self, sprite: i32) -> Option<TileContainers>;
    /// IsoChunk marks every lower square under a rain blocker above ground.
    fn authored_roof_above(&self, [x, y, z]: [i32; 3]) -> bool {
        let Some(map) = self.authored_map() else { return false };
        if z >= 31 { return false; }
        map.chunk(x.div_euclid(8), y.div_euclid(8)).is_some_and(|chunk| {
            chunk.squares.iter().any(|sq| {
                sq.x == x.rem_euclid(8) as u8 && sq.y == y.rem_euclid(8) as u8
                    && sq.z > z.max(0)
                    && sq.sprites.iter().any(|&sprite| map.tiles().blocks_rain(sprite))
            })
        })
    }
    /// What an object drawn with this sprite is, if it is a door or a window
    /// (`M4-PERSISTENCE.md` 6f).
    fn object_class(&self, _sprite: i32) -> Option<nec_world::ObjectClass> {
        None
    }
    fn legacy_object_index(&self, _at: [i32; 3], object: i16) -> i16 {
        object
    }
    fn live_object_index(&self, _at: [i32; 3], object: i16) -> Option<i16> {
        Some(object)
    }
    /// Whether an object with this sprite is a door.
    fn is_door(&self, sprite: i32) -> bool {
        matches!(
            self.object_class(sprite),
            Some(nec_world::ObjectClass::Door(_))
        )
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SquareView {
    pub sprites: Vec<i32>,
    pub room: Option<String>,
}

/// Item scripts by name and by registry id. Registry ids are positions in the
/// world dictionary (`crate::dictionary`), so they are the ones the client uses.
#[derive(Debug, Clone, Default)]
pub struct ItemCatalog {
    infos: Vec<ItemInfo>,
    // On upgraded worlds entity IDs can occur between item IDs.
    registry_slots: Vec<Option<usize>>,
    by_name: HashMap<String, i16>,
    fluids: HashMap<String, crate::scripts::FluidProperties>,
    /// A clothing item script by its `ClothingItem` stem.
    by_clothing: HashMap<String, i16>,
    /// The install content for item builders and clothing slots.
    content: ItemContent,
    pub recordings: Arc<crate::radio::Recordings>,
    outfit_items: Option<Arc<OutfitItems>>,
    // The catalog is per world. The installed outfit definitions are shared.
    pub(crate) allow_dark_tints: bool,
    magazine_start_year: u8,
    carried_animal_definitions: HashMap<String, CarriedAnimalDefinition>,
    wild_food: Option<crate::foraging::WildFood>,
}

#[derive(Debug, Clone)]
pub struct ItemInfo {
    pub full_type: String,
    pub script: ItemScript,
}

impl ItemInfo {
    /// InventoryItem.setCooked/setBurnt also advance the saved cooking clock.
    pub fn prepared_food(&self, item: ItemRecord, burnt: bool) -> ItemRecord {
        let Some(mut food) = item.food() else { return item };
        let script = &self.script.food;
        let threshold = if burnt {
            food.burnt = true;
            script.minutes_to_burn.unwrap_or(120.0)
        } else {
            food.cooked = true;
            script.minutes_to_cook.unwrap_or(60.0)
        };
        if food.cooking_time.unwrap_or_default() < threshold {
            food.cooking_time = Some(threshold);
        }
        item.with_food(&food).unwrap_or(item)
    }

    fn prepare_loot_food(&self, item: ItemRecord, dist: &crate::loot::Distribution, seed: u64) -> ItemRecord {
        let script = &self.script.food;
        if !(dist.cook_food || dist.can_burn) || !script.is_cookable || !script.replace_on_cooked.is_empty() {
            return item;
        }
        let burnt = dist.can_burn && script.minutes_to_burn.unwrap_or(120.0) > 0.0
            && Rng::new(seed ^ u64::from(item.id() as u32)).below(100) < 25;
        self.prepared_food(item, burnt)
    }

    fn is_clothing(&self) -> bool {
        matches!(self.script.kind.as_str(), "clothing" | "alarmclockclothing")
    }
}

#[cfg(test)]
#[path = "recording_tests.rs"]
mod recording_tests;

#[cfg(test)]
mod migration_tests;

impl ItemCatalog {
    /// Ground objects load their component from the object, even for an
    /// empty vessel whose inventory record relies on script defaults.
    pub fn materialize_ground_fluid(&self, record: &mut ItemRecord) {
        let Some(info) = self.info(record.registry_id()) else { return };
        let Some(spec) = &info.script.fluid else { return };
        if spec.rain_factor == 0.0 && FluidContainer::has_saved_component(record) {
            return;
        }
        if let Some(updated) = item_fluid(record, Some(&info.script))
            .and_then(|fluid| fluid.write_item(record))
        {
            *record = updated;
        }
    }

    // ItemPickerJava assigns a recording when rolling loot. instanceItem alone
    // produces a blank, so scripted items and fixtures retain that behavior.
    fn recorded_loot(
        &self,
        mut item: ItemRecord,
        seed: u64,
        home: Option<(&dyn Store, &mut Vec<StoreWrite>)>,
    ) -> ItemRecord {
        let category = match self.info(item.registry_id()).map(|i| i.full_type.as_str()) {
            Some("Base.VHS_Retail") => "Retail-VHS",
            Some("Base.Disc_Retail") => "CDs",
            Some("Base.VHS_Home") => "Home-VHS",
            _ => return item,
        };
        let mut rng = Rng::new(seed ^ (item.id() as u64).rotate_left(23));
        let index = self.recordings.roll(category, &mut rng);
        if category == "Home-VHS" {
            if let (Some(index), Some((store, writes))) = (index, home) {
                let key = Key::Meta(format!("radio:home:{index}"));
                if !writes.iter().any(|w| w.key == key) && store.get(&key).is_none() {
                    writes.push(StoreWrite::put(key, vec![1]));
                    item.set_recorded_media(index).expect("fresh media item");
                    return item;
                }
            }
            if let Some(retail) = self
                .lookup("Base.VHS_Retail")
                .and_then(|r| self.build(r, item.id(), seed))
            {
                return self.recorded_loot(retail, seed, None);
            }
        } else if let Some(index) = index {
            item.set_recorded_media(index).expect("fresh media item");
        }
        item
    }

    pub fn wild_food(&self) -> Option<crate::foraging::WildFood> {
        self.wild_food
    }

    pub fn recipe_display_name(&self, recipe: &str) -> Option<&str> {
        self.content.recipe_names.get(recipe).map(String::as_str)
    }

    /// Recover the unique recipe key behind a clipping's localized saved lesson.
    pub fn clipping_recipe_key(&self, lesson: &str) -> Option<&'static str> {
        let (pool, _) = crate::printouts::pool("Base.RecipeClipping")?;
        if let Some(&key) = pool.iter().find(|&&key| key == lesson) {
            return Some(key);
        }
        let mut matches = pool
            .iter()
            .copied()
            .filter(|&key| self.recipe_display_name(key) == Some(lesson));
        let key = matches.next()?;
        matches.next().is_none().then_some(key)
    }

    pub fn display_name(&self, full_type: &str) -> Option<&str> {
        self.content.item_names.get(full_type).map(String::as_str)
    }

    pub fn allows_makeup(&self, product: &str, appearance: &str) -> bool {
        self.content.makeup.get(appearance).is_some_and(|kinds| kinds.iter().any(|k| k == product))
    }

    pub fn evolved_name(&self, full_type: &str) -> Option<&str> {
        self.content.evolved_names.get(full_type).map(String::as_str)
    }

    pub fn context_menu_text(&self, key: &str) -> Option<&str> {
        self.content.context_menu.get(key).map(String::as_str)
    }

    pub fn reading_feedback(&self) -> &crate::content::ReadingFeedback {
        &self.content.reading_feedback
    }

    pub fn skill_label(&self, key: &str) -> Option<&str> {
        self.content.skill_labels.get(key).map(String::as_str)
    }

    /// A stock Tooltip_* template with %1 replaced, as Translator.getText(key, arg) does.
    pub fn tooltip_text(&self, key: &str, arg: &str) -> Option<String> {
        Some(self.content.tooltips.get(key)?.replace("%1", arg))
    }

    pub fn from_scripts(catalog: &ScriptCatalog) -> Self {
        let mut out = Self {
            fluids: catalog.fluids.clone(),
            ..Self::default()
        };
        for (index, (name, script)) in catalog.items.iter().zip(&catalog.item_scripts).enumerate() {
            let full = format!("{}.{}", name.module, name.name);
            out.by_name.insert(full.clone(), index as i16);
            // A bare name means the first module that defines it, `Base` first.
            if name.module == "Base" {
                out.by_name.insert(name.name.clone(), index as i16);
            } else {
                out.by_name.entry(name.name.clone()).or_insert(index as i16);
            }
            if let Some(stem) = &script.clothing_item {
                out.by_clothing.entry(stem.clone()).or_insert(index as i16);
            }
            out.infos.push(ItemInfo {
                full_type: full,
                script: script.clone(),
            });
        }
        out
    }

    pub(crate) fn bind_registry(&mut self, entries: &[nec_proto::world_dictionary::DictionaryInfo]) {
        assert_eq!(entries.len(), self.infos.len());
        self.registry_slots.clear();
        for (index, entry) in entries.iter().enumerate() {
            let id = entry.id as usize;
            if id >= self.registry_slots.len() {
                self.registry_slots.resize(id + 1, None);
            }
            self.registry_slots[id] = Some(index);
        }
        for id in self.by_name.values_mut().chain(self.by_clothing.values_mut()) {
            *id = entries[*id as usize].id;
        }
    }

    fn normalize_saved_item(&self, item: &mut ItemRecord, depth: u8) {
        if depth == 0 {
            return;
        }
        let script = self.info(item.registry_id()).map(|info| &info.script);
        if script.is_some_and(|script| script.kind == "food") {
            if let Some(canonical) = item.food().and_then(|food| item.with_food(&food)) {
                *item = canonical;
            }
        } else if script.is_some_and(|script| script.kind == "animal") {
            if let Some(normalized) = self.normalize_animal_size_gene(item) {
                *item = normalized;
            }
        }
        let rolled = script.and_then(|script| script.fluid.as_ref()).filter(|spec| spec.rolls_contents());
        if let Some(spec) = rolled.filter(|_| !FluidContainer::has_saved_component(item)) {
            // Older items without a saved component keep their previous implicit contents.
            if let Some(normalized) = item_fluid(item, script)
                .and_then(|fluid| fluid.with_can_player_empty(spec.opened).write_item(item))
            {
                *item = normalized;
            }
        }
        if self.is_bag(item) {
            if let Some(mut bag) = item.bag() {
                for item in &mut bag.contents.items {
                    self.normalize_saved_item(item, depth - 1);
                }
                if let Some(canonical) = item.with_bag(&bag) {
                    *item = canonical;
                }
            }
        }
    }

    pub(crate) fn with_outfit_items(mut self, outfits: Arc<OutfitItems>) -> Self {
        self.outfit_items = Some(outfits);
        self
    }

    fn initialized_visual(
        &self,
        info: &ItemInfo,
        id: i32,
        seed: u64,
    ) -> Option<nec_proto::classes::ItemVisual> {
        let seed = seed ^ u64::from(id as u32).wrapping_mul(0x9e37_79b9_7f4a_7c15);
        self.outfit_items.as_ref()?.item_visual(info, seed, self)
    }

    /// Add installed tile, map, and radio content. Stock `InstanceItem` replaces
    /// a moveable script's weight with the constructed item's actual weight.
    pub fn with_content(mut self, content: ItemContent) -> Self {
        for info in &mut self.infos {
            if info.script.kind != "moveable" {
                continue;
            }
            let tile = info.script.world_object_sprite.as_deref().and_then(|sprite| {
                content.moveables.get(sprite).map(|tile| (sprite, tile))
            });
            if let Some((sprite, tile)) = tile {
                info.script.weight = item_build::moveable_body(sprite, tile).1;
                info.script.custom_weight = true;
            } else {
                // A failed sprite read leaves the instance's initial 1 kg weight.
                // getActualWeight reports zero for an untranslated full-type name.
                let name = content.item_names.get(&info.full_type).unwrap_or(&info.full_type);
                info.script.weight = if name == &info.full_type { 0.0 } else { 1.0 };
            }
        }
        self.content = content;
        self
    }

    /// The tile a moveable or radio script's `WorldObjectSprite` names, if it is a
    /// moveable tile.
    fn moveable_tile<'a>(
        &'a self,
        script: &'a ItemScript,
    ) -> Option<(&'a str, &'a nec_world::MoveableTile)> {
        let sprite = script.world_object_sprite.as_deref()?;
        Some((sprite, self.content.moveables.get(sprite)?))
    }

    /// The item script whose `ClothingItem` is `stem` (a clothing definition's file name).
    pub fn by_clothing_item(&self, stem: &str) -> Option<&ItemInfo> {
        self.by_clothing.get(stem).and_then(|id| self.info(*id))
    }

    pub fn lookup(&self, name: &str) -> Option<i16> {
        self.by_name.get(name).copied()
    }

    pub fn moveable_for_sprite(&self, sprite: &str) -> Option<i16> {
        let index = self.infos.iter().position(|info| {
            info.script.kind == "moveable" && info.script.world_object_sprite.as_deref() == Some(sprite)
        })?;
        self.lookup(&self.infos[index].full_type)
    }

    pub fn fluid_properties(&self, name: &str) -> Option<&crate::scripts::FluidProperties> {
        self.fluids
            .get(&name.rsplit('.').next()?.to_ascii_lowercase())
    }

    pub fn info(&self, registry_id: i16) -> Option<&ItemInfo> {
        let id = usize::try_from(registry_id).ok()?;
        let index = if self.registry_slots.is_empty() {
            id
        } else {
            self.registry_slots.get(id).copied().flatten()?
        };
        self.infos.get(index)
    }

    pub fn body_locations(&self) -> &crate::content::BodyLocations {
        &self.content.body_locations
    }

    pub fn len(&self) -> usize {
        self.infos.len()
    }

    /// Whether the server can write a freshly made item of this type exactly, or
    /// the label to count it under if it cannot (its class, with `(complex)` when
    /// the script has features the server does not model).
    pub fn can_build(&self, registry_id: i16) -> Result<(), String> {
        let info = self.info(registry_id).ok_or_else(|| "unknown".to_owned())?;
        if info.script.complex {
            let reason = info.script.complex_reason.as_deref().unwrap_or("complex");
            return Err(format!("{} ({reason})", info.script.kind));
        }
        match info.script.kind.as_str() {
            "normal" | "literature" | "clothing" | "food" | "drainable" | "weaponpart" | "key"
            | "alarmclock" | "alarmclockclothing" | "map" | "weapon" | "container"
            // A radio whose sprite is not a moveable tile (a walkie-talkie has no
            // world sprite at all) is built with an empty one (6e, radios).
            // Moveable construction also succeeds when the sprite read fails.
            | "radio" | "moveable" => Ok(()),
            // An animal item is only a carrier for an animal that already exists
            // (6e): there is nothing to build from the script.
            "animal" => Err("animal (animal subsystem)".to_owned()),
            other => Err(format!("{other} (no builder for this class)")),
        }
    }

    /// A new item of this type: the base fields at their defaults plus the
    /// class's own fields from its script. `can_build` says whether to ask.
    ///
    /// The values `InstanceItem` rolls (an alarm's time, a padlock key's id, a
    /// radio's channel, which map a map is) come from a generator seeded by the
    /// world `seed` and the item's `id`, so the same world builds the same item
    /// again.
    pub fn build(&self, registry_id: i16, id: i32, seed: u64) -> Option<ItemRecord> {
        self.can_build(registry_id).ok()?;
        let info = self.info(registry_id)?;
        let script = &info.script;
        let mut rng = Rng::new(seed ^ u64::from(id as u32).wrapping_mul(0x9e37_79b9_7f4a_7c15));
        let item = match script.kind.as_str() {
            // A drainable is full: `floor(1.0 / UseDelta)` uses. A weapon part is a
            // drainable that writes no rows of its own.
            "drainable" | "weaponpart" => {
                let uses = item_build::full_uses(script.use_delta);
                let mut item = ItemRecord::fresh_drainable(registry_id, id, uses);
                // Item.InstanceItem calls InventoryItem.setTooltip with the
                // script key. The receiving client translates it for display.
                if let Some(key) = &script.tooltip {
                    let mut data = item.mod_data().unwrap_or_default();
                    data.insert_str("Tooltip", key);
                    item = item.with_mod_data(&data)?;
                }
                self.with_drainable_weight(item, info, uses)?
            }
            "weapon" => {
                let mut item =
                    ItemRecord::fresh_weapon(registry_id, id, &item_build::weapon_tail(script));
                let attributes: Vec<_> = [
                    // Item.DoParam also registers TimesHeadRepaired for a head.
                    (4, script.head_condition.map(|_| 0i32.to_be_bytes())),
                    (1, script.head_condition.map(i32::to_be_bytes)),
                    (2, script.head_condition_max.map(i32::to_be_bytes)),
                    (0, script.sharpness.map(f32::to_be_bytes)),
                ].into_iter().filter_map(|(id, data)| Some((id, data?))).collect();
                if !attributes.is_empty() {
                    item = item.with_weapon_attributes(&attributes)?;
                    let mut components = item.components()?;
                    // EntityScriptInfo.save records the original item script.
                    let mut body = vec![1, 1];
                    nec_proto::services::put_utf(&mut body, &info.full_type);
                    components.push(nec_proto::item::Component { type_id: 9, body });
                    item = item.with_components(&components)?;
                }
                // InventoryItem.synchWithVisual prefers WeaponSpritesByIndex.
                let count = if script.weapon_model_count > 0 {
                    script.weapon_model_count
                } else {
                    script.indexed_model_count
                };
                if count > 0 {
                    item.set_model_index(Some(rng.below(count as u32) as i32))?;
                }
                if matches!(
                    info.full_type.as_str(),
                    "Base.FishingRod" | "Base.CraftedFishingRod"
                ) {
                    // Fishing.onCreateFishingRod rolls the starting line and hook.
                    let lines = ["Base.Twine", "Base.FishingLine", "Base.PremiumFishingLine"];
                    let hooks = [
                        "Base.Paperclip",
                        "Base.Nails",
                        "Base.FishingHook",
                        "Base.FishingHook_Forged",
                        "Base.FishingHook_Bone",
                    ];
                    let mut data = nec_proto::classes::LuaTable::default();
                    data.insert_str(
                        "fishing_LineType",
                        lines[rng.next_u64() as usize % lines.len()],
                    );
                    data.insert_str(
                        "fishing_HookType",
                        hooks[rng.next_u64() as usize % hooks.len()],
                    );
                    item.with_mod_data(&data)?
                } else {
                    item
                }
            }
            "key" => {
                let mut key = ItemRecord::fresh_key(registry_id, id, item_build::key_tail(script, &mut rng));
                if script.indexed_model_count > 0 {
                    let index = rng.next_u64() % script.indexed_model_count as u64;
                    key.set_model_index(Some(index as i32))?;
                }
                key
            }
            "alarmclock" => {
                ItemRecord::fresh_alarm_clock(registry_id, id, item_build::alarm_roll(&mut rng, 6))
            }
            // Only a digital garment (its type does not contain `Classic`) rolls,
            // and one time in fifteen; an analogue one keeps the unset values.
            "alarmclockclothing" => ItemRecord::fresh_alarm_clothing(
                registry_id,
                id,
                &AlarmClothingTail {
                    clothing: nec_proto::classes::ClothingTail::default(),
                    alarm: if info.full_type.contains("Classic") {
                        AlarmTail::UNSET
                    } else {
                        item_build::alarm_roll(&mut rng, 15)
                    },
                },
            ),
            "map" => ItemRecord::fresh_map(
                registry_id,
                id,
                &MapTail {
                    map_id: item_build::map_id(script, &self.content, &mut rng),
                },
            ),
            // The inner container's id is another random id; its type string is the
            // bag's full type; capacity and reduction are the script's, unscaled.
            "container" => ItemRecord::fresh_bag(
                registry_id,
                id,
                &BagTail {
                    container_id: (rng.next_u64() % 2_146_250_223) as i32 + 1_233_423,
                    weight_reduction: script.weight_reduction.clamp(0, 100),
                    // InventoryContainer stores the unqualified item type inside the bag.
                    contents: ItemContainerData::new(
                        info.full_type.rsplit('.').next().unwrap_or(&info.full_type),
                        script.capacity,
                    ),
                },
            ),
            "moveable" => {
                let item = match self.moveable_tile(script) {
                    Some((sprite, tile)) => item_build::moveable_record(registry_id, id, sprite, tile)?,
                    None => ItemRecord::fresh_moveable(registry_id, id, None,
                        &MoveableTail { world_sprite: String::new(), light: None }),
                };
                if info.full_type == "Base.Mov_Scarecrow" && self.moveable_tile(script).is_some() {
                    if let Some(sprite) = self.content.scarecrow_sprite {
                        item.with_display_name("Mannequin")?
                            .with_byte_data(&nec_proto::map_object::scarecrow_item_settings(sprite))?
                    } else {
                        item
                    }
                } else {
                    item
                }
            }
            // Radio.ReadFromWorldSprite supplies the sprite. Its weight comes
            // from the item script, and DeviceData follows the moveable body.
            "radio" => {
                let body = nec_proto::tails::MoveableTail {
                    world_sprite: self.moveable_tile(script)
                        .map_or_else(String::new, |(sprite, _)| sprite.to_owned()),
                    light: None,
                };
                ItemRecord::fresh_radio(
                    registry_id,
                    id,
                    None,
                    &RadioTail {
                        moveable: body,
                        device: Some(item_build::device_data(script, &self.content, &mut rng)),
                    },
                )
            }
            "literature" => {
                let mut tail = LiteratureTail::new(script.number_of_pages, script.can_be_write);
                if let Some((pool, multiple_chance)) = crate::printouts::pool(&info.full_type) {
                    let count = if multiple_chance > 0 && rng.below(100) < multiple_chance {
                        (2 + rng.below(pool.len() as u32 - 1)).min(5)
                    } else {
                        1
                    };
                    let clipping = info.full_type == "Base.RecipeClipping";
                    for _ in 0..count {
                        let recipe = pool[rng.below(pool.len() as u32) as usize];
                        let lesson = if clipping {
                            self.recipe_display_name(recipe).unwrap_or(recipe)
                        } else {
                            recipe
                        };
                        tail.learned_recipes.push(lesson.to_owned());
                    }
                    if count == 1 {
                        let lesson = &tail.learned_recipes[0];
                        let recipe_name = if clipping {
                            lesson
                        } else {
                            self.recipe_display_name(lesson).unwrap_or(lesson)
                        };
                        if let (Some(item_name), Some(format)) = (
                            self.display_name(&info.full_type),
                            &self.content.literature_title_format,
                        ) {
                            let title = format.replace("%1", item_name).replace("%2", recipe_name);
                            let mut data = nec_proto::classes::LuaTable::default();
                            data.insert_str("collectibleKey", &title);
                            return ItemRecord::fresh_titled_literature(
                                registry_id,
                                id,
                                &tail,
                                &title,
                            )
                            .with_mod_data(&data);
                        }
                    }
                }
                ItemRecord::fresh_literature(registry_id, id, &tail)
            }
            "food" => {
                let mut tail = food_tail(&info.script.food);
                if let Some(wild_food) = self.wild_food {
                    wild_food.apply(&info.full_type, &mut tail);
                }
                let item = ItemRecord::fresh_food(registry_id, id, &tail);
                if info.full_type == "Base.Chum" {
                    // Fishing.onCreateChum uses the English UI_Chum_Blank text.
                    item.with_display_name("Chum Base")?
                } else {
                    item
                }
            }
            "clothing" => {
                let tail = nec_proto::classes::ClothingTail::default();
                if let Some(visual) = self.initialized_visual(info, id, seed) {
                    ItemRecord::fresh_clothing_visual(registry_id, id, &visual, &tail)
                } else {
                    ItemRecord::fresh_clothing(registry_id, id, &tail)
                }
            }
            _ => ItemRecord::fresh(registry_id, id),
        };
        // The same subject-book callback is installed on literature and hollow bags.
        let item = if script.subject_book {
            let (key, title) = self.content.subject_books.choose(&info.full_type, &mut rng)?;
            let format = self.content.literature_title_format.as_ref()?;
            let label = self.display_name(&info.full_type).unwrap_or(&info.full_type);
            let name = format.replace("%1", label).replace("%2", title);
            let mut data = item.mod_data().unwrap_or_default();
            data.insert_str("literatureTitle", key);
            item.with_display_name(&name)?.with_mod_data(&data)?
        } else {
            item
        };
        let item = if let Some(callback) = script.magazine_callback.as_deref() {
            self.magazine_title(item, info, callback, &mut rng)?
        } else {
            item
        };
        // Item.InstanceItem copies a zero-initialized float by default.
        // The wet boolean is independent of this saved timer.
        let cooldown = script.wet_cooldown.unwrap_or(0.0);
        let item = if cooldown != -1.0 {
            item.with_wet_cooldown(cooldown)?
        } else {
            item
        };
        let item = if script.fabric_roll_color {
            item.with_packed_rgb(item_build::fabric_roll_color(&mut rng))?
        } else {
            item
        };
        let item = if script.gas_mask_create
            && script.kind == "clothing"
            && script.tags.iter().any(|tag| tag.eq_ignore_ascii_case("base:scba"))
        {
            let (tank, charge) = item_build::gas_mask_tank(&mut rng);
            let mut data = item.mod_data().unwrap_or_default();
            data.insert_str(item_build::TANK_TYPE_KEY, tank);
            data.insert_num(item_build::USED_DELTA_KEY, charge);
            item.with_mod_data(&data)?
        } else if let Some((filter, charge)) = (script.gas_mask_create && script.kind == "clothing")
            .then(|| item_build::gas_mask_filter(&script.tags, &mut rng))
            .flatten()
        {
            let mut data = item.mod_data().unwrap_or_default();
            data.insert_str(item_build::FILTER_TYPE_KEY, filter);
            data.insert_num(item_build::USED_DELTA_KEY, charge);
            item.with_mod_data(&data)?
        } else {
            item
        };
        let mut item = item;
        if let Some(spec) = &script.fluid {
            if spec.rolls_contents() {
                let fluid = item_build::roll_initial_fluid(spec, &mut rng)?;
                item = fluid.write_item(&item)?;
                if script.pop_bottle_create || script.soda_can_create {
                    if let Some((Some(kind), _)) = fluid.ingredients().next() {
                        item = self.apply_soda_appearance(item, script, kind)?;
                    }
                }
            } else if !spec.opened {
                item = item_fluid(&item, Some(script))?.with_can_player_empty(false).write_item(&item)?;
            }
        }
        if let Some(range) = script.remote_range { item.with_remote_range(range) } else { Some(item) }
    }

    fn apply_soda_appearance(&self, mut item: ItemRecord, script: &ItemScript, kind: &str) -> Option<ItemRecord> {
        if script.pop_bottle_create {
            item.set_model_index(Some(i32::from(kind == "SodaPop")))?;
        }
        let reference = self.fluid_properties(kind)
            .and_then(|fluid| fluid.color_reference.as_deref());
        let color = item_build::soda_color(kind, reference, script.pop_bottle_create);
        item.with_packed_rgb(color.map(pack_color_channel))
    }

    pub fn is_empty(&self) -> bool {
        self.infos.is_empty()
    }

    fn is_bag(&self, record: &ItemRecord) -> bool {
        self.info(record.registry_id())
            .is_some_and(|info| info.script.kind == "container")
    }

    /// Unequipped item weight for transfers and container limits.
    pub fn weight(&self, record: &ItemRecord) -> f32 {
        let info = self.info(record.registry_id());
        let script = info.map(|info| &info.script);
        let own = self.clothing_actual_weight(record).unwrap_or_else(|| {
            info.map_or(1.0, |info| {
                if self.has_moveable_fallback(info) {
                    self.fallback_moveable_weight(info, record, self.saved_or_script_weight(info, record))
                } else if info.script.kind == "animal" {
                    self.animal_actual_weight(record).unwrap_or(info.script.weight)
                } else if info.script.kind == "drainable" {
                    self.drainable_actual_weight(info, record)
                } else if info.script.kind == "food" {
                    self.food_actual_weight(record, &info.script)
                        .unwrap_or_else(|| self.saved_or_script_weight(info, record))
                } else if info.script.kind == "weapon" {
                    self.weapon_actual_weight(&info.script, record)
                } else if matches!(info.full_type.as_str(), "Base.CorpseMale" | "Base.CorpseFemale") {
                    self.saved_or_script_weight(info, record)
                } else if info.script.kind == "container" || self.ammo_registry(&info.script).is_some() {
                    self.base_instance_actual_weight(
                        info, record, self.saved_or_script_weight(info, record),
                    )
                } else {
                    info.script.weight
                }
            })
        });
        let (ammo, fluid) = self.ammo_and_fluid_weight(record, script);
        let contents = record.bag()
            .filter(|_| self.is_bag(record))
            .map_or(0.0, |bag| self.contents_weight(&bag.contents.items));
        // Stock applies the bag's reduction to carried weight only while equipped.
        own + contents + ammo + fluid
    }

    fn contents_weight(&self, items: &[ItemRecord]) -> f32 {
        items.iter().map(|item| self.weight(item)).sum()
    }

    /// The installed AmmoType registry maps a weapon or magazine's type to a loose round.
    pub fn ammo_registry(&self, script: &crate::scripts::ItemScript) -> Option<i16> {
        let key = script.ammo_type.as_deref()?.to_ascii_lowercase();
        let item = match key.as_str() {
            "base:bullets_3030" => "Base.3030Bullets",
            "base:bullets_308" => "Base.308Bullets",
            "base:bullets_357" => "Base.Bullets357",
            "base:bullets_38" => "Base.Bullets38",
            "base:bullets_44" => "Base.Bullets44",
            "base:bullets_45" => "Base.Bullets45",
            "base:bullets_556" => "Base.556Bullets",
            "base:bullets_9mm" => "Base.Bullets9mm",
            "base:cap_gun_cap" => "Base.CapGunCap",
            "base:shotgun_shells" => "Base.ShotgunShells",
            _ => return None,
        };
        self.lookup(item)
    }

    pub fn magazine_registry(&self, script: &crate::scripts::ItemScript) -> Option<i16> {
        self.lookup(script.weapon.magazine_type.as_deref()?)
    }

    fn ammo_and_fluid_weight(&self, item: &ItemRecord, script: Option<&ItemScript>) -> (f32, f32) {
        let ammo = script
            .filter(|script| script.kind != "container")
            .and_then(|script| self.ammo_registry(script))
            .and_then(|registry| self.info(registry))
            .map(|info| info.script.weight);
        let fluid = if ammo.is_none() {
            fluid_encumbrance(item, script)
        } else {
            0.0
        };
        let mut contents = 0.0;
        if let Some(script) = script.filter(|script| script.kind == "weapon") {
            if let Some(weapon) = item.weapon() {
                if script.weapon.have_chamber.unwrap_or(true) && weapon.round_chambered {
                    contents += ammo.unwrap_or(0.0);
                }
                if weapon.contains_clip {
                    if let Some(magazine) =
                        self.magazine_registry(script).and_then(|id| self.info(id))
                    {
                        contents += magazine.script.weight;
                    }
                }
            }
        }
        contents += ammo.map_or(0.0, |round| round * item.current_ammo_count().unwrap_or(0).max(0) as f32);
        (contents, fluid)
    }

    /// Stock HandWeapon.getActualWeight includes mounted parts and excludes ammunition.
    pub fn weapon_actual_weight(&self, script: &ItemScript, item: &ItemRecord) -> f32 {
        let mut weight = script.weight;
        if let Some(weapon) = item.weapon() {
            let mut seen_slots = HashSet::new();
            for part in weapon
                .attachments
                .iter()
                .rev()
                .filter_map(|part| self.part_script(part))
            {
                if part
                    .slot
                    .as_ref()
                    .is_some_and(|slot| seen_slots.insert(slot))
                {
                    weight += part.weight_modifier;
                }
            }
        }
        weight
    }

    pub fn part_script(&self, item: &ItemRecord) -> Option<&crate::scripts::WeaponPartScript> {
        let info = self.info(item.registry_id())?;
        (info.script.kind == "weaponpart").then_some(&info.script.weapon_part)
    }

    /// Clothing inherits InventoryItem.getActualWeightUnmodded.
    pub fn clothing_actual_weight(&self, item: &ItemRecord) -> Option<f32> {
        let info = self
            .info(item.registry_id())
            .filter(|info| info.is_clothing())?;
        Some(self.weight_with_display_name(info, item, self.saved_or_script_weight(info, item)))
    }

    fn saved_or_script_weight(&self, info: &ItemInfo, item: &ItemRecord) -> f32 {
        item
            .base_fields()
            .and_then(|fields| fields.weight)
            .filter(|weight| weight.is_finite() && *weight >= 0.0)
            .unwrap_or(info.script.weight)
    }

    /// The stock use setter refreshes the saved weight for variable-weight
    /// drainables, including those whose authored full and empty weights match.
    pub fn with_item_uses(&self, item: &ItemRecord, uses: i32) -> Option<ItemRecord> {
        let updated = item.with_uses(uses)?;
        match self.info(item.registry_id()) {
            Some(info) => self.with_drainable_weight(updated, info, uses),
            None => Some(updated),
        }
    }

    fn with_drainable_weight(&self, item: ItemRecord, info: &ItemInfo, uses: i32) -> Option<ItemRecord> {
        match self.drainable_weight_at_uses(info, uses) {
            Some(weight) => item.with_custom_weight(self.base_instance_actual_weight(info, &item, weight)),
            None => Some(item),
        }
    }

    fn referenced_item(&self, owner: &ItemInfo, name: &str) -> Option<&ItemInfo> {
        let registry = if name.contains('.') {
            self.lookup(name)
        } else {
            let (module, _) = owner.full_type.rsplit_once('.')?;
            self.lookup(&format!("{module}.{name}"))
        }?;
        self.info(registry)
    }

    fn drainable_weight_at_uses(&self, info: &ItemInfo, uses: i32) -> Option<f32> {
        let script = &info.script;
        if script.kind != "drainable" {
            return None;
        }
        let full = script.weight.max(0.0);
        let fraction = uses as f32 * script.use_delta.unwrap_or(item_build::DEFAULT_USE_DELTA);
        if script.replace_on_deplete.is_some() && fraction >= 1.0 {
            return Some(full);
        }
        let empty = script.weight_empty.filter(|weight| *weight != 0.0).or_else(|| {
            let replacement = script.replace_on_deplete.as_deref()?;
            self.referenced_item(info, replacement).map(|info| info.script.weight.max(0.0))
        })?;
        Some(((full - empty) * fraction + empty).max(0.0))
    }

    fn drainable_actual_weight(&self, info: &ItemInfo, item: &ItemRecord) -> f32 {
        let fields = item.base_fields();
        let saved = fields.and_then(|fields| fields.weight)
            .filter(|weight| weight.is_finite() && *weight >= 0.0);
        let weight = saved.or_else(|| {
            // Older records may omit the custom weight. A stock load derives
            // their current weight when it reads the base use count.
            self.drainable_weight_at_uses(info, fields.and_then(|fields| fields.uses).unwrap_or(1))
        }).unwrap_or_else(|| info.script.weight.max(0.0));
        self.base_instance_actual_weight(info, item, weight)
    }

    fn base_instance_actual_weight(&self, info: &ItemInfo, item: &ItemRecord, weight: f32) -> f32 {
        // A script-only catalog has no installed names to resolve.
        if self.content.item_names.is_empty() && item.saved_display_name().is_none() {
            weight
        } else {
            self.weight_with_display_name(info, item, weight)
        }
    }

    fn has_moveable_fallback(&self, info: &ItemInfo) -> bool {
        info.script.kind == "moveable" && self.moveable_tile(&info.script).is_none()
    }

    fn fallback_moveable_weight(&self, info: &ItemInfo, item: &ItemRecord, shell: f32) -> f32 {
        // A picked-up fixture can share the generic registry and has its own
        // saved sprite and weight.
        if item.moveable().is_some_and(|body| body.world_sprite.is_empty()) {
            self.weight_with_display_name(info, item, shell)
        } else {
            shell
        }
    }

    fn weight_with_display_name(&self, info: &ItemInfo, item: &ItemRecord, shell: f32) -> f32 {
        let name = item
            .saved_display_name()
            .or_else(|| self.display_name(&info.full_type))
            .unwrap_or(&info.full_type);
        if name == info.full_type {
            0.0
        } else {
            shell.max(0.0)
        }
    }

    /// Food's actual weight includes its remaining portion and ingredients.
    pub fn food_actual_weight(
        &self,
        item: &ItemRecord,
        script: &crate::scripts::ItemScript,
    ) -> Option<f32> {
        let food = item.food()?;
        let info = self.info(item.registry_id())?;
        let actual = item
            .base_fields()
            .and_then(|fields| fields.weight)
            .filter(|weight| weight.is_finite() && *weight >= 0.0);
        let full = script.weight.max(0.0);
        let base_weight = || self.base_instance_actual_weight(info, item, actual.unwrap_or(full));
        let packaging = script
            .replace_on_use
            .as_deref()
            .and_then(|replacement| self.referenced_item(info, replacement))
            .map(|info| info.script.weight.max(0.0));
        let hunger = food.hunger_change.unwrap_or(0.0);
        if let Some(extras) = item
            .item_stats_fields()
            .filter(|fields| !fields.extra_items.is_empty())
        {
            let extra_weight: f32 = extras
                .extra_items
                .iter()
                .filter_map(|&registry| self.factory_extra_weight(registry))
                .filter(|weight| *weight > 0.0)
                .sum();
            let portion = food
                .base_hunger
                .filter(|&base| base != 0.0)
                .map_or(0.0, |base| hunger / base);
            let empty = packaging.unwrap_or(0.0);
            return Some((base_weight() + extra_weight * 0.6 - empty) * portion + empty);
        }
        // An unresolved ReplaceOnUse goes straight to InventoryItem.getActualWeight.
        if actual.is_some() || (script.replace_on_use.is_some() && packaging.is_none()) {
            return Some(base_weight());
        }
        let portion = if script.food.hunger_change < 0.0 {
            hunger * 100.0 / script.food.hunger_change
        } else if script.food.thirst_change < 0.0 {
            food.effective_thirst() * 100.0 / script.food.thirst_change
        } else {
            1.0
        };
        Some(packaging.map_or(full * portion, |empty| (full - empty) * portion + empty))
    }

    fn factory_extra_weight(&self, registry: i16) -> Option<f32> {
        let info = self.info(registry)?;
        // Stock instantiates each extra, then takes its actual weight without contents.
        let extra = self.build(registry, 0, 0)?;
        match info.script.kind.as_str() {
            "food" => self.food_actual_weight(&extra, &info.script),
            "drainable" => Some(self.drainable_actual_weight(info, &extra)),
            "weapon" => Some(self.weapon_actual_weight(&info.script, &extra)),
            // A readable world sprite provides the moveable's runtime display name.
            "moveable" if !self.has_moveable_fallback(info) =>
                Some(self.saved_or_script_weight(info, &extra)),
            _ => Some(self.base_instance_actual_weight(info, &extra, self.saved_or_script_weight(info, &extra))),
        }
    }

    fn carried_item_weight(
        &self,
        item: &ItemRecord,
        equipped: bool,
        hotbar: bool,
        top_level: bool,
        worn: f32,
    ) -> f32 {
        let info = self.info(item.registry_id());
        let script = info.map(|info| &info.script);
        let base = item.base_fields();
        let actual = base
            .and_then(|fields| fields.weight)
            .filter(|weight| weight.is_finite() && *weight >= 0.0);
        let mut shell = actual.unwrap_or_else(|| script.map_or(1.0, |script| script.weight));
        let (ammo, fluid) = self.ammo_and_fluid_weight(item, script);
        let mut contents = ammo + fluid;
        if let Some(info) = info.filter(|info| info.script.kind == "container") {
            shell = self.base_instance_actual_weight(info, item, shell);
            if let Some(bag) = item.bag() {
                let items: f32 = bag
                    .contents
                    .items
                    .iter()
                    .map(|item| self.carried_item_weight(item, false, false, false, worn))
                    .sum();
                contents = items + contents;
                let key_ring = top_level
                    && !hotbar
                    && script
                        .is_some_and(|script| script.tags.iter().any(|tag| tag == "base:keyring"));
                if equipped || key_ring {
                    return shell * worn
                        + contents * (1.0 - bag.weight_reduction.clamp(0, 100) as f32 / 100.0);
                }
            }
        } else if let Some(script) = script.filter(|script| script.kind == "weapon") {
            shell = self.weapon_actual_weight(script, item);
        } else if let Some(info) = info.filter(|info| info.script.kind == "drainable") {
            shell = self.drainable_actual_weight(info, item);
        } else if let Some(script) = script.filter(|script| script.kind == "food") {
            shell = self.food_actual_weight(item, script).unwrap_or(shell);
        } else if let Some(info) = info.filter(|info| info.is_clothing()) {
            shell = self.weight_with_display_name(info, item, shell);
        } else if let Some(info) = info.filter(|info| self.has_moveable_fallback(info)) {
            shell = self.fallback_moveable_weight(info, item, shell);
        } else if script.is_some_and(|script| script.kind == "animal") {
            shell = self.animal_actual_weight(item).unwrap_or(shell);
        } else if let Some(info) = info.filter(|info| self.ammo_registry(&info.script).is_some()) {
            shell = self.base_instance_actual_weight(info, item, shell);
        }
        let total = shell + contents;
        if equipped
            || (hotbar
                && script.is_some_and(|script| {
                    script
                        .tags
                        .iter()
                        .any(|tag| tag == "base:lightwhenattached")
                }))
        {
            total * worn
        } else if hotbar {
            total * 0.7
        } else {
            total
        }
    }
}

/// The items on one square of a chunk, by the square position in the chunk
/// `(x, y, z)`.
pub type SquareFloor = ((u8, u8, i32), Vec<FloorItem>);

/// A saved component overrides the initial contents from the item's script.
pub fn item_fluid(
    record: &ItemRecord,
    script: Option<&crate::scripts::ItemScript>,
) -> Option<nec_proto::fluid::FluidContainer> {
    FluidContainer::from_item(record).or_else(|| {
        let spec = script?.fluid.as_ref()?;
        let (name, amount) = spec
            .initial
            .as_ref()
            .map_or(("", 0.0), |(name, amount)| (name.as_str(), *amount));
        let fluid = FluidContainer::filled(spec.capacity, &spec.name, name, amount)?
            .with_can_player_empty(spec.opened);
        Some(match spec.color {
            Some(rgb) => fluid.with_script_color(rgb),
            None => fluid,
        })
    }).map(|fluid| {
        let factor = script.and_then(|s| s.fluid.as_ref()).map_or(0.0, |spec| spec.rain_factor);
        fluid.with_default_rain_factor(factor)
    })
}

fn fluid_encumbrance(record: &ItemRecord, script: Option<&ItemScript>) -> f32 {
    item_fluid(record, script).map_or(0.0, |fluid| fluid.reported_amount())
}

/// `Item.InstanceItem` for food (`M4-PERSISTENCE.md` 6c): **hunger, thirst and
/// endurance are hundredths in the script** and are divided by 100; the nutrition
/// values, reductions and `DaysFresh` / `DaysTotallyRotten` map unchanged. A field
/// is written only when it differs from its default (a new item has `age = 0`,
/// `lastAged = 0`, no rot), which is what `Food.save` tests.
pub fn food_tail(script: &crate::scripts::FoodScript) -> nec_proto::classes::FoodTail {
    let nonzero = |value: f32| (value != 0.0).then_some(value);
    let hunger = nonzero(script.hunger_change).map(|value| value / 100.0);
    nec_proto::classes::FoodTail {
        age: 0.0,
        last_aged: 0.0,
        // The mood fields are not on one scale (6c): boredom and unhappiness are
        // as written, stress and fatigue are hundredths.
        unhappy_change: nonzero(script.unhappy_change),
        boredom_change: nonzero(script.boredom_change),
        stress_change: nonzero(script.stress_change).map(|value| value / 100.0),
        fatigue_change: nonzero(script.fatigue_change).map(|value| value / 100.0),
        // `IsCookable` / `DangerousUncooked` are flag bits with no payload.
        is_cookable: script.is_cookable,
        dangerous_uncooked: script.dangerous_uncooked,
        nutrition: (script.calories != 0.0
            || script.proteins != 0.0
            || script.lipids != 0.0
            || script.carbohydrates != 0.0)
            .then_some([
                script.calories,
                script.proteins,
                script.lipids,
                script.carbohydrates,
            ]),
        hunger_change: hunger,
        base_hunger: hunger,
        thirst_change: nonzero(script.thirst_change).map(|value| value / 100.0),
        end_change: nonzero(script.endurance_change).map(|value| value / 100.0),
        pain_reduction: nonzero(script.pain_reduction),
        flu_reduction: (script.flu_reduction != 0).then_some(script.flu_reduction),
        food_sickness_change: (script.food_sickness_change != 0)
            .then_some(script.food_sickness_change),
        poison: script.poison,
        poison_power: (script.poison_power != 0).then_some(script.poison_power),
        use_for_poison: (script.use_for_poison != 0).then_some(script.use_for_poison),
        off_age: script.days_fresh,
        off_age_max: script.days_totally_rotten,
        ..Default::default()
    }
}

/// A world item: an item lying on a square.
#[derive(Debug, Clone, PartialEq)]
pub struct FloorItem {
    /// World age in hours at creation. Older saves have no recorded age.
    pub drop_time: Option<f64>,
    pub ignore_remove_sandbox: bool,
    pub record: ItemRecord,
    pub offset: (f32, f32, f32),
}

/// Why the server will not do something. For logs; the client only ever sees
/// `Reject`, so a rejection cannot be used to learn about the item table.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Reject {
    /// A container type or feature this server does not model.
    Unsupported(&'static str),
    NoSuchContainer(String),
    NotInSource,
    ContainerInsideItself,
    NotOnTheFloor,
    NoRoom,
    /// The destination already holds a different item with this id.
    DuplicateId,
    /// Another transaction is already moving this item or its bag.
    Busy,
    Storage(String),
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
enum TopKey {
    Object {
        x: i32,
        y: i32,
        z: i32,
        object: i16,
        container: i16,
    },
    Player(i16),
    Built {
        durable: i32,
    },
    Vehicle {
        durable: i32,
        part: String,
    },
    Corpse(CorpseSquare),
    Square {
        x: i32,
        y: i32,
        z: i32,
    },
}

pub struct DrainedTrough(TopKey, ItemContainerData);

#[derive(Debug, Clone)]
enum TopVal {
    Container(ItemContainerData),
    Square(Vec<FloorItem>),
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum BuiltFoodKind {
    Ambient,
    Fridge,
    Freezer,
}

#[derive(Clone, Copy)]
struct ColdAppliance {
    site: ApplianceSite,
    freezer: bool,
    grid_eligible: bool,
    legacy_grid_scope: bool,
}

#[derive(Clone, Copy)]
struct GeneratorPowerChange<'a> {
    plugs: Option<(&'a [ApplianceSite], bool)>,
    coverage: &'a Coverage,
    settle_previous: bool,
    food_epoch: Option<u64>,
    destination_clock: Option<food_aging::Clock>,
}

impl ColdAppliance {
    fn storage(self, food_epoch: Option<u64>, generator: GeneratorProof) -> Option<FoodStorage> {
        let appliance = food_aging::Appliance {
            grid_eligible: self.grid_eligible,
            site: self.site,
            food_epoch: food_epoch?,
            generator,
        };
        Some(if self.freezer {
            FoodStorage::Freezer(appliance)
        } else {
            FoodStorage::Fridge(appliance)
        })
    }
}

/// A container, found: where its top level lives and how to get into bags.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Loc {
    Container {
        top: TopKey,
        /// Ids of the bags to open, outermost first.
        path: Vec<i32>,
    },
    /// The ground: every world item on these squares.
    Ground { z: i32, squares: Vec<(i32, i32)> },
    /// One world item and, if it is a bag, what is in it.
    WorldItem { x: i32, y: i32, z: i32, id: i32 },
}

/// Something the clients must be told after a change.
#[derive(Debug, Clone, PartialEq)]
pub struct Notice {
    pub audience: Audience,
    pub change: Change,
}

/// Current target of an authored cooking container during the cell item pass.
#[derive(Debug, Clone, Copy)]
pub struct CookingHeat {
    pub temperature: f32,
    pub microwave: bool,
}

#[derive(Default)]
pub struct ApplianceFoodUpdates {
    pub notices: Vec<Notice>,
    pub cooking_stats: Vec<(ContainerId, ItemRecord)>,
}

/// One prepared food pass. Commit it before making other inventory changes.
pub struct ApplianceFoodPass {
    changed: Vec<(TopKey, TopVal)>,
    writes: Vec<StoreWrite>,
    queue: HashMap<TopKey, HashMap<i32, food_aging::ProcessHeat>>,
    rng: Rng,
    updates: ApplianceFoodUpdates,
    cooking_chefs: Vec<String>,
    cooking_ignitions: Vec<(ContainerId, i32)>,
}

pub enum ApplianceSave {
    Inline(ApplianceFoodPass),
    Queued(PendingApplianceRefresh),
}

pub struct PendingApplianceRefresh {
    pass: ApplianceFoodPass,
    result: nec_persist::CommitResult,
}

impl PendingApplianceRefresh {
    /// Only the ordered writer's success makes the new food and process
    /// clocks visible. On failure retain the last committed queue and items.
    pub fn finish(self, inventory: &mut Inventory, wait: bool) -> Result<Option<Self>, Reject> {
        use std::sync::mpsc::TryRecvError;
        let result = if wait {
            self.result.recv().ok()
        } else {
            match self.result.try_recv() {
                Err(TryRecvError::Empty) => return Ok(Some(self)),
                Err(TryRecvError::Disconnected) => None,
                Ok(result) => Some(result),
            }
        };
        result.ok_or_else(|| Reject::Storage("appliance writer stopped".into()))?
            .map_err(|error| Reject::Storage(error.to_string()))?;
        inventory.install_tops(self.pass.changed);
        inventory.appliance_queue = self.pass.queue;
        Ok(None)
    }
}

impl ApplianceFoodPass {
    pub fn cooking_chefs(&self) -> &[String] {
        &self.cooking_chefs
    }

    pub fn take_cooking_ignitions(&mut self) -> Vec<(ContainerId, i32)> {
        std::mem::take(&mut self.cooking_ignitions)
    }

    pub fn disable_food_cooking(&mut self, id: i32) -> Result<(), Reject> {
        let item = self.changed.iter_mut().find_map(|(_, value)| {
            let TopVal::Container(data) = value else { return None };
            data.items.iter_mut().find(|item| item.id() == id)
        });
        // The same pass may already have removed the food for spoilage.
        if let Some(item) = item {
            let mut food = item
                .food()
                .ok_or_else(|| Reject::Storage("invalid burnt Food".into()))?;
            food.is_cookable = false;
            *item = item.with_food(&food).ok_or_else(|| {
                Reject::Storage("cannot disable burnt Food cooking".into())
            })?;
        }
        Ok(())
    }

    pub fn notices(&self) -> &[Notice] {
        &self.updates.notices
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Audience {
    /// Only the player who owns the container.
    Player(i16),
    /// Everyone near a square.
    Near { x: i32, y: i32 },
}

#[derive(Debug, Clone, PartialEq)]
pub enum Change {
    Add {
        container: ContainerId,
        items: Vec<ItemRecord>,
    },
    Remove {
        container: ContainerId,
        ids: Vec<i32>,
    },
    /// An item was put on the ground: `AddItemToMap`. `index` is the object index
    /// it takes in the square (the map objects first, then the items in order).
    GroundAdd {
        x: i32,
        y: i32,
        z: i32,
        index: i32,
        offset: (f32, f32, f32),
        item: ItemRecord,
    },
    /// An item left the ground: `RemoveItemFromSquare`, by the index it had.
    GroundRemove { x: i32, y: i32, z: i32, index: i16 },
}

/// What loot generation has skipped, by item class, so the gap is measurable.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LootStats {
    pub containers_filled: u64,
    pub items_spawned: u64,
    /// `ItemType` of items the roll chose but the server cannot yet build.
    pub unsupported: BTreeMap<String, u64>,
    pub unknown_names: u64,
    /// Items built although their script names an `OnCreate` function the server
    /// cannot run: valid, but possibly not what the reference would have made.
    pub built_without_on_create: u64,
    /// Items built whose script defines entity components: the server sends none
    /// (the client keeps the defaults its own copy of the script gives), counted by
    /// component name.
    pub components_not_emitted: BTreeMap<String, u64>,
    /// Items built, by class: the other half of `unsupported`.
    pub built: BTreeMap<String, u64>,
}

/// The live ID and position are checked before reaching the stable container key.
pub struct VehicleInventory {
    pub durable: i32,
    pub square: [i32; 3],
    pub parts: Vec<(String, Option<(String, i32)>)>,
}

#[derive(Clone)]
pub struct BuiltContainer {
    /// Generated camp props use the normal distribution on first access.
    pub scene_loot: bool,
    pub durable: i32,
    pub sprite: i32,
    pub container: Option<(String, i32)>,
}

pub enum ContainerOpen {
    Ready(Vec<ItemRecord>),
    Pending(nec_persist::CommitResult, Box<PendingLoot>),
}

/// A first fill owns its rolls until the inventory and allocator are durable.
pub struct PendingLoot {
    changed: Vec<(TopKey, TopVal)>,
    batch: replenishment::LootBatch,
    items: Vec<ItemRecord>,
}

impl PendingLoot {
    pub fn publish(self, inventory: &mut Inventory) -> Vec<ItemRecord> {
        inventory.id_rng = self.batch.rng.clone();
        inventory.install_tops(self.changed);
        inventory.publish_rolls(self.batch);
        self.items
    }
}

pub struct Inventory {
    pub(crate) key_names: crate::building_keys::KeyNames,
    // Like RoomDef.proceduralSpawnedContainer, these counts live for this session.
    room_rolls: replenishment::RoomRolls,
    // Explicit resets use a fresh roll on next inspection. Ordinary first
    // exploration keeps its coordinate seed independent of visitation order.
    refill_pending: HashSet<TopKey>,
    // BuildingDef.keySpawned is runtime only. IsoMetaGrid saves the lock and refill hour.
    spawned_keys: HashMap<nec_world::BuildingId, usize>,
    world: Box<dyn WorldView>,
    store: Box<dyn Store>,
    catalog: ItemCatalog,
    loot: LootTables,
    rolls_multiplier: f64,
    annotated_map_chance: u8,
    loot_policy: crate::loot::rates::Policy,
    hair_models: HairModels,
    seed: u64,
    /// Whether the ground can be used (drop and pick up). On: `AddItemToMap` and
    /// `RemoveItemFromSquare` are implemented, so the client hears about it.
    ground_enabled: bool,
    tops: HashMap<TopKey, TopVal>,
    /// Which containers an object has, found once from the map.
    object_containers: HashMap<ObjectAt, Vec<(String, i32)>>,
    fridge_sprites: HashSet<i32>,
    composters: std::collections::BTreeSet<ObjectAt>,
    built_composters: std::collections::BTreeMap<(i32, i32, i32), usize>,
    burnt_map_objects: HashSet<ObjectAt>,
    players: HashMap<i16, PlayerSlot>,
    vehicles: HashMap<i16, VehicleInventory>,
    built: HashMap<(i32, i32, i32), Vec<BuiltContainer>>,
    // Locate active wet containers without scanning the entire construction map.
    built_storage: HashMap<i32, ((i32, i32, i32), usize)>,
    known_ids: HashSet<i32>,
    /// Stock item infection reduction is runtime-only and is lost when the item reloads.
    item_infection_power: HashMap<i32, f32>,
    /// Stock saves actual weight and keeps the separate getWeight value in memory.
    item_runtime_weight: HashMap<i32, f32>,
    id_rng: Rng,
    food_clock: Option<food_aging::Clock>,
    appliance_chunks: HashSet<(i32, i32)>,
    appliance_queue: HashMap<TopKey, HashMap<i32, food_aging::ProcessHeat>>,
    last_appliance_pass: u64,
    appliance_transfer_time: Option<u64>,
    floor_incubation: floor_incubation::FloorIncubation,
    wet_floor_sites: HashSet<(i32, i32, i32)>,
    alarm_floor_sites: HashSet<(i32, i32, i32)>,
    wet_storage: HashSet<TopKey>,
    floor_food: food_aging::FloorSettings,
    fridge_rules: food_aging::FridgeRules,
    food_grid: food_aging::GridSettings,
    food_power_regions: crate::vehicle_content::FuelRegions,
    food_appliances: HashMap<([i32; 3], i16), i32>,
    generator_coverage: Coverage,
    pub stats: LootStats,
}

/// What `CreatePlayer` carries for a character: see [`Inventory::start_character`].
#[derive(Debug, Clone)]
pub struct CharacterStart {
    pub inventory: ItemContainerData,
    pub worn: Vec<(String, i16)>,
    /// A living character found on file, returned as it was.
    pub returning: bool,
    /// Worn-item descriptions the server could not build.
    pub skipped: usize,
}

#[derive(Debug, Clone)]
struct PlayerSlot {
    username: String,
    slot: u8,
}

impl Inventory {
    pub fn new(
        world: Box<dyn WorldView>,
        store: Box<dyn Store>,
        mut catalog: ItemCatalog,
        loot: LootTables,
        seed: u64,
    ) -> Self {
        let id_rng = store
            .meta(ITEM_ID_RNG_KEY)
            .as_deref()
            .and_then(Rng::from_state)
            // A different starting stream for saves written before the cursor was stored.
            .unwrap_or_else(|| Rng::new(seed ^ 0x6974_656d_5f69_6432));
        let floor_food = food_aging::FloorSettings::load(store.as_ref());
        let food_grid = food_aging::GridSettings::load(store.as_ref());
        let floor_incubation = floor_incubation::FloorIncubation::load(store.as_ref());
        catalog.wild_food = Some(crate::foraging::WildFood::load(store.as_ref(), seed));
        Self {
            world,
            store,
            catalog,
            loot,
            rolls_multiplier: 1.0,
            annotated_map_chance: 4,
            loot_policy: Default::default(),
            hair_models: HairModels::default(),
            key_names: Default::default(),
            room_rolls: replenishment::RoomRolls::new(),
            refill_pending: HashSet::new(),
            spawned_keys: HashMap::new(),
            seed,
            ground_enabled: true,
            tops: HashMap::new(),
            object_containers: HashMap::new(),
            fridge_sprites: HashSet::new(),
            composters: Default::default(),
            built_composters: Default::default(),
            burnt_map_objects: HashSet::new(),
            players: HashMap::new(),
            vehicles: HashMap::new(),
            built: HashMap::new(),
            built_storage: HashMap::new(),
            known_ids: HashSet::new(),
            item_infection_power: HashMap::new(),
            item_runtime_weight: HashMap::new(),
            id_rng,
            food_clock: None,
            appliance_chunks: HashSet::new(),
            appliance_queue: HashMap::new(),
            last_appliance_pass: 0,
            appliance_transfer_time: None,
            floor_incubation,
            wet_floor_sites: HashSet::new(),
            alarm_floor_sites: HashSet::new(),
            wet_storage: HashSet::new(),
            floor_food,
            fridge_rules: food_aging::FridgeRules::from_sandbox(
                &crate::population::Sandbox::default(),
            ),
            food_grid,
            food_power_regions: Default::default(),
            food_appliances: HashMap::new(),
            generator_coverage: Coverage::default(),
            stats: LootStats::default(),
        }
    }

    /// None means that the requested model isn't registered for this character.
    pub fn attached_hair_style(&self, female: bool, beard: bool, name: &str) -> Option<bool> {
        self.hair_models.attached(female, beard, name)
    }

    pub(crate) fn with_hair_models(mut self, hair_models: HairModels) -> Self {
        self.hair_models = hair_models;
        self
    }

    pub(crate) fn with_food_power_regions(
        mut self,
        regions: crate::vehicle_content::FuelRegions,
    ) -> Self {
        self.food_power_regions = regions;
        self
    }

    /// Recognize a source-checked installation in saves predating site proofs.
    pub(crate) fn admit_food_appliance(&mut self, at: [i32; 3], object: i16, sprite: i32) {
        self.food_appliances.insert((at, object), sprite);
    }

    pub fn update_built_square(&mut self, at: (i32, i32, i32), rows: Vec<BuiltContainer>) {
        self.built_composters.remove(&at);
        if let Some(previous) = self.built.get(&at) {
            for row in previous {
                self.built_storage.remove(&row.durable);
            }
        }
        for (index, row) in rows.iter().enumerate() {
            if row.container.is_some() {
                self.built_storage.insert(row.durable, (at, index));
            }
            if row.container.as_ref().is_some_and(|(kind, _)| kind == "composter") {
                self.built_composters.insert(at, index);
            }
            if row.container.is_some() && self.world.tile_containers(row.sprite).is_some_and(|t| t.is_fridge) {
                self.fridge_sprites.insert(row.sprite);
            }
        }
        if rows.is_empty() {
            self.built.remove(&at);
        } else {
            self.built.insert(at, rows);
        }
    }

    /// Open inner gate leaves are inserted after items already on the ground.
    /// The saved IDs distinguish earlier items from later drops after a reload.
    pub fn gate_layout(&self, (x, y, z): (i32, i32, i32)) -> Vec<(i32, i32, i16, Vec<i32>)> {
        self.store.meta(&format!("gate-order/{x}/{y}/{z}"))
            .and_then(|bytes| serde_json::from_slice(&bytes).ok()).unwrap_or_default()
    }

    /// Floor roots are loaded on chunk activation and updated on committed moves.
    /// Only loose items are exposed, never the contents of a dropped bag.
    pub fn ground_rain_sites(&self) -> Vec<(i32, i32, i32)> {
        self.tops.iter().filter_map(|(key, value)| {
            let (TopKey::Square { x, y, z }, TopVal::Square(items)) = (key, value) else {
                return None;
            };
            items.iter().any(|item| {
                let script = self.catalog.info(item.record.registry_id()).map(|i| &i.script);
                item_fluid(&item.record, script)
                    .is_some_and(|f| f.can_player_empty() && f.rain_factor() > 0.0)
            }).then_some((*x, *y, *z))
        }).collect()
    }

    fn index_wet_items_and_alarms(&mut self, key: &TopKey, value: &TopVal) {
        let wet = |i: &ItemRecord| self.catalog.info(i.registry_id()).is_some_and(|info| info.script.wet);
        if let (TopKey::Square { x, y, z }, TopVal::Square(items)) = (key, value) {
            let at = (*x, *y, *z);
            if items.iter().any(|i| wet(&i.record)) {
                self.wet_floor_sites.insert(at);
            } else {
                self.wet_floor_sites.remove(&at);
            }
            if items.iter().any(|i| self.catalog.info(i.record.registry_id())
                .is_some_and(|info| matches!(info.script.kind.as_str(), "alarmclock" | "alarmclockclothing"))) {
                self.alarm_floor_sites.insert(at);
            } else {
                self.alarm_floor_sites.remove(&at);
            }
        }
        let stored = match (key, value) {
            (TopKey::Object { .. } | TopKey::Built { .. }, TopVal::Container(c)) => c.items.iter().any(wet),
            (TopKey::Square { .. }, TopVal::Square(items)) => items.iter().any(|i| {
                self.catalog.is_bag(&i.record)
                    && i.record.bag().is_some_and(|bag| bag.contents.items.iter().any(wet))
            }),
            _ => return,
        };
        if stored {
            self.wet_storage.insert(key.clone());
        } else {
            self.wet_storage.remove(key);
        }
    }

    pub fn wet_storage_items(&self, cells: &HashSet<(i32, i32)>) -> Vec<(ContainerId, Vec<ItemRecord>)> {
        let loaded = |x: i32, y: i32| cells.contains(&(x.div_euclid(64), y.div_euclid(64)));
        let mut result = Vec::new();
        for key in &self.wet_storage {
            let Some(top) = self.tops.get(key) else { continue };
            let (x, y, z, index, container_index) = match *key {
                TopKey::Square { x, y, z } if loaded(x, y) => {
                    let TopVal::Square(items) = top else { continue };
                    for item in items.iter().filter(|i| self.catalog.is_bag(&i.record)) {
                        let Some(bag) = item.record.bag() else { continue };
                        let wet = self.wet_records(&bag.contents.items);
                        if !wet.is_empty() {
                            result.push((ContainerId::WorldObject {
                                x, y, z: z as i8, world_item_id: item.record.id(),
                            }, wet));
                        }
                    }
                    continue;
                }
                TopKey::Object { x, y, z, object, container } => (x, y, z, object, container),
                TopKey::Built { durable } => {
                    let Some(&((x, y, z), index)) = self.built_storage.get(&durable) else { continue };
                    if !loaded(x, y) { continue; }
                    let Some(square) = self.world.square(x, y, z) else { continue };
                    let Ok(index) = i16::try_from(square.sprites.len() + index) else { continue };
                    (x, y, z, index, 0)
                }
                _ => continue,
            };
            if !loaded(x, y) { continue; }
            let TopVal::Container(c) = top else { continue };
            let wet = self.wet_records(&c.items);
            if !wet.is_empty() {
                result.push((ContainerId::ObjectContainer { x, y, z: z as i8, index, container_index }, wet));
            }
        }
        result
    }

    pub fn alarm_floor_sites(&self) -> impl Iterator<Item = (i32, i32, i32)> + '_ {
        self.alarm_floor_sites.iter().copied()
    }

    pub fn wet_floor_sites(&self) -> impl Iterator<Item = (i32, i32, i32)> + '_ {
        self.wet_floor_sites.iter().copied()
    }

    pub fn loaded_floor_items(&self, (x, y, z): (i32, i32, i32)) -> &[FloorItem] {
        match self.tops.get(&TopKey::Square { x, y, z }) {
            Some(TopVal::Square(items)) => items,
            _ => &[],
        }
    }

    pub fn ground_objects(&self, x: i32, y: i32, z: i32) -> Option<usize> {
        let authored = self.world.square(x, y, z);
        let built = self.built.get(&(x, y, z));
        if authored.is_none() && built.is_none() {
            return None;
        }
        Some(authored.map_or(0, |square| square.sprites.len()) + built.map_or(0, Vec::len))
    }

    pub fn world_seed(&self) -> u64 {
        self.seed
    }

    /// Reindex inventory caches after a map object disappears from the live
    /// layout. The store still uses each object's original authored index.
    pub fn map_object_removed(&mut self, at: (i32, i32, i32), removed: i16) {
        let (x, y, z) = at;
        let affected = |key: &TopKey| {
            matches!(*key, TopKey::Object { x, y, z, object, .. }
                if (x, y, z) == at && object >= removed)
        };
        let shifted = |key: TopKey| match key {
            TopKey::Object { x, y, z, object, container } if object > removed => {
                Some(TopKey::Object { x, y, z, object: object - 1, container })
            }
            _ => None,
        };
        let tops: Vec<_> = self.tops.extract_if(|key, _| affected(key)).collect();
        // A shifted key can equal another object's old key. Clear every
        // original slot before publishing any of the new ones.
        for (key, _) in &tops {
            self.wet_storage.remove(key);
        }
        for (key, value) in tops {
            if let Some(key) = shifted(key) {
                self.index_wet_items_and_alarms(&key, &value);
                self.tops.insert(key, value);
            } else {
                self.forget_ids(&value);
            }
        }
        let queue: Vec<_> = self.appliance_queue.extract_if(|key, _| affected(key)).collect();
        self.appliance_queue.extend(queue.into_iter().filter_map(|(key, value)| {
            Some((shifted(key)?, value))
        }));
        self.object_containers.retain(|&(ox, oy, oz, object), _| {
            (ox, oy, oz) != at || object < removed
        });
        self.composters.retain(|&(ox, oy, oz, object)| {
            (ox, oy, oz) != at || object < removed
        });
        let burnt: Vec<_> = self.burnt_map_objects.extract_if(|&(ox, oy, oz, object)| {
            (ox, oy, oz) == at && object >= removed
        }).collect();
        self.burnt_map_objects.extend(burnt.into_iter().filter(|entry| entry.3 > removed)
            .map(|(_, _, _, object)| (x, y, z, object - 1)));
        let appliances: Vec<_> = self.food_appliances.extract_if(|&(square, index), _| {
            square == [x, y, z] && index >= removed
        }).collect();
        self.food_appliances.extend(appliances.into_iter().filter(|((_, index), _)| *index > removed)
            .map(|((square, index), sprite)| ((square, index - 1), sprite)));
    }

    fn built_at(&self, x: i32, y: i32, z: i32, index: i16) -> Option<&BuiltContainer> {
        let built = self.built.get(&(x, y, z))?;
        let base = self.world.square(x, y, z)?.sprites.len();
        let index = usize::try_from(index).ok()?.checked_sub(base)?;
        built.get(index)
    }

    /// IsoFeedingTrough.checkContainer creates a fresh default ItemContainer
    /// after the water is gone. Stage that empty replacement with the fluid
    /// transaction so a chunk reload cannot resurrect the sprite capacity.
    pub fn stage_drained_trough(
        &mut self,
        id: &ContainerId,
        writes: &mut Vec<StoreWrite>,
    ) -> Result<DrainedTrough, Reject> {
        let Loc::Container { top, .. } = self.resolve(id)? else {
            return Err(Reject::Unsupported("missing trough storage"));
        };
        let TopVal::Container(old) = self.load_top(&top)? else {
            return Err(Reject::Unsupported("invalid trough storage"));
        };
        if old.kind != "trough" || !old.items.is_empty() {
            return Err(Reject::Unsupported("cannot replace occupied trough storage"));
        }
        let empty = ItemContainerData::new("trough", 50);
        writes.push(self.container_write(&top, store_key(&top), &empty));
        Ok(DrainedTrough(top, empty))
    }

    pub fn install_drained_trough(&mut self, DrainedTrough(key, data): DrainedTrough) {
        self.tops.insert(key, TopVal::Container(data));
    }

    pub fn built_contents(&mut self, durable: i32) -> Option<ItemContainerData> {
        match self.load_top(&TopKey::Built { durable }).ok()? {
            TopVal::Container(data) => Some(data),
            TopVal::Square(_) => None,
        }
    }

    pub fn forget_built_contents(&mut self, durable: i32) {
        let key = TopKey::Built { durable };
        self.wet_storage.remove(&key);
        self.tops.remove(&key);
        self.appliance_queue.remove(&key);
    }

    /// Explicitly discard installed map-container records with the burnt replacement.
    pub fn map_object_burn_writes(
        &self,
        (x, y, z): (i32, i32, i32),
        object: i16,
    ) -> Vec<StoreWrite> {
        let mut writes = vec![StoreWrite::delete(Key::ObjectState {
            wx: x.div_euclid(8),
            wy: y.div_euclid(8),
            xyz: (x.rem_euclid(8) + y.rem_euclid(8) * 8 + z * 64) as i16,
            object,
        })];
        let sprite = self
            .world
            .square(x, y, z)
            .and_then(|square| square.sprites.get(usize::try_from(object).ok()?).copied());
        // Tile containers can have a primary slot and a secondary freezer.
        for container in 0..2 {
            let key = Key::ObjectContainer {
                x,
                y,
                z,
                object,
                container,
            };
            let power_key = sprite.map(|sprite| {
                ApplianceSite {
                    at: [x, y, z],
                    object: self.world.legacy_object_index([x, y, z], object),
                    slot: container,
                    sprite,
                }
                .key()
            });
            let witnessed_power = power_key
                .as_ref()
                .filter(|key| self.store.get(key).is_some());
            if let Some(data) = self
                .store
                .get(&key)
                .as_deref()
                .and_then(|bytes| ItemContainerData::decode(bytes).ok())
            {
                food_aging::visit_food(&self.catalog, &data.items, 0, &mut |item, _| {
                    writes.push(StoreWrite::delete(food_aging::marker(item.id())));
                });
            }
            if let Some(power_key) = witnessed_power {
                writes.push(StoreWrite::delete(power_key.clone()));
            }
            writes.push(StoreWrite::delete(key));
        }
        writes
    }

    pub fn mark_burnt_map_object(&mut self, (x, y, z): (i32, i32, i32), object: i16) {
        self.burnt_map_objects.insert((x, y, z, object));
        self.object_containers.remove(&(x, y, z, object));
        self.composters.remove(&(x, y, z, object));
        for container in 0..2 {
            self.wet_storage.remove(&TopKey::Object { x, y, z, object, container });
            self.tops.remove(&TopKey::Object {
                x,
                y,
                z,
                object,
                container,
            });
        }
    }

    pub fn register_vehicle(&mut self, runtime: i16, vehicle: VehicleInventory) {
        self.vehicles.insert(runtime, vehicle);
    }

    pub fn unregister_vehicle(&mut self, runtime: i16) {
        let Some(vehicle) = self.vehicles.remove(&runtime) else { return };
        for (part, _) in vehicle.parts {
            let key = TopKey::Vehicle { durable: vehicle.durable, part };
            if let Some(top) = self.tops.remove(&key) {
                self.forget_ids(&top);
            }
            self.appliance_queue.remove(&key);
        }
    }

    pub fn move_vehicle(&mut self, runtime: i16, square: [i32; 3]) {
        if let Some(vehicle) = self.vehicles.get_mut(&runtime) {
            vehicle.square = square;
        }
    }

    pub fn set_vehicle_container_capacity(&mut self, runtime: i16, part: usize, capacity: i32) {
        let Some(vehicle) = self.vehicles.get_mut(&runtime) else {
            return;
        };
        if let Some((name, Some((_, current)))) = vehicle.parts.get_mut(part) {
            *current = capacity;
            let key = TopKey::Vehicle {
                durable: vehicle.durable,
                part: name.clone(),
            };
            if let Some(TopVal::Container(data)) = self.tops.get_mut(&key) {
                data.capacity = capacity;
            }
        }
    }

    pub fn vehicle_contents(&mut self, runtime: i16, part: usize) -> Option<ItemContainerData> {
        let vehicle = self.vehicles.get(&runtime)?;
        let (name, spec) = vehicle.parts.get(part)?;
        spec.as_ref()?;
        let key = TopKey::Vehicle {
            durable: vehicle.durable,
            part: name.clone(),
        };
        match self.load_top(&key).ok()? {
            TopVal::Container(data) => Some(data),
            TopVal::Square(_) => None,
        }
    }

    pub fn vehicle_contents_weight(&mut self, runtime: i16, part: usize) -> f32 {
        self.vehicle_contents(runtime, part)
            .map_or(0.0, |contents| self.catalog.contents_weight(&contents.items))
    }

    pub fn set_ground_enabled(&mut self, enabled: bool) {
        self.ground_enabled = enabled;
    }

    pub fn catalog(&self) -> &ItemCatalog {
        &self.catalog
    }

    /// Only subsequent fills use the new scale.
    pub fn configure_loot(&mut self, sandbox: &crate::population::Sandbox, initialize: bool) {
        self.rolls_multiplier = sandbox.rolls_multiplier;
        self.annotated_map_chance = sandbox.annotated_map_chance;
        self.catalog.allow_dark_tints = !sandbox.no_black_clothes;
        self.catalog.magazine_start_year = sandbox.start_year;
        self.loot_policy.configure(sandbox, initialize);
    }

    pub(crate) fn zombie_attachment_allowed(&self, name: &str) -> bool {
        self.loot_policy.story_modifier(&self.catalog, name) != 0.
    }

    fn loot_intensity(&self, x: i32, y: i32) -> Option<u8> {
        if self.loot_policy.environment.density == 0 {
            return None;
        }
        let cell = self.world.authored_map()?.population_cell(x.div_euclid(256), y.div_euclid(256))?;
        let index = (x.rem_euclid(256) / 8) * 32 + y.rem_euclid(256) / 8;
        cell.get(index as usize).copied()
    }

    /// ItemSpawner fills a newly placed bag from its own distribution.
    pub fn fill_story_bag(&mut self, item: ItemRecord, position: [f32; 3]) -> ItemRecord {
        if !self.catalog.is_bag(&item) {
            return item;
        }
        let Some(info) = self.catalog.info(item.registry_id()) else { return item };
        let name = info.full_type.rsplit('.').next().unwrap();
        self.fill_story_bag_from(item, position, &name.to_owned())
    }

    pub fn fill_story_bag_from(&mut self, item: ItemRecord, position: [f32; 3], name: &str) -> ItemRecord {
        let Some(dist) = self.loot.story_bags.get(name).cloned() else { return item };
        let Some(mut bag) = item.bag() else { return item };
        let mut rng = crate::loot::Rng::new(self.seed ^ (item.id() as u64).rotate_left(11));
        if self.fill_spawned_container(&dist, position, &mut rng, &mut bag.contents, None).is_err() {
            return item;
        }
        item.with_bag(&bag).unwrap_or(item)
    }

    /// Bank and barricaded building stories roll the bag before handing it to ItemSpawner,
    /// which rolls the same distribution again against the remaining capacity.
    pub fn prefilled_story_bag(&mut self, name: &str, position: [f32; 3]) -> Result<ItemRecord, Reject> {
        let reg = self.catalog.lookup(name).ok_or(Reject::Unsupported("story bag type"))?;
        let id = self.allocate_container_id();
        let item = self.build_item(reg, id).ok_or(Reject::Unsupported("story bag"))?;
        let mut bag = item.bag().ok_or(Reject::Unsupported("story bag container"))?;
        let dist = self.loot.story_bags.get(name.rsplit('.').next().unwrap()).cloned().ok_or(Reject::Unsupported("story bag distribution"))?;
        let mut rng = Rng::new(self.seed ^ (id as u64).rotate_left(27));
        for _ in 0..2 {
            self.fill_spawned_container(&dist, position, &mut rng, &mut bag.contents, None)?;
        }
        item.with_bag(&bag).ok_or(Reject::Unsupported("story bag contents"))
    }

    /// StashSystem rolls the named cache first. ItemSpawner then fills the
    /// bag from its own distribution using the capacity that remains.
    pub fn build_stash_bag(
        &mut self,
        name: &str,
        table: &str,
        fallback: Option<&str>,
        position: [f32; 3],
    ) -> Result<ItemRecord, Reject> {
        let registry = self.catalog.lookup(name).ok_or(Reject::Unsupported("stash bag type"))?;
        let id = self.allocate_container_id();
        let item = self.catalog.build(registry, id, self.seed).ok_or(Reject::Unsupported("stash bag"))?;
        let mut bag = item.bag().ok_or(Reject::Unsupported("stash container"))?;
        let kind = name.rsplit('.').next().unwrap_or(name);
        if let Some(dist) = self.loot.stash_bag(table, kind, fallback).cloned() {
            let mut rng = Rng::new(self.seed ^ (id as u64).rotate_left(27));
            self.fill_spawned_container(&dist, position, &mut rng, &mut bag.contents, None)?;
        }
        let filled = item.with_bag(&bag).ok_or(Reject::Unsupported("stash bag contents"))?;
        Ok(self.fill_story_bag(filled, position))
    }

    fn loot_roll<'a>(&'a self, x: i32, y: i32, location: &'a dyn Fn(crate::loot::Force, &[String]) -> bool) -> crate::loot::Roll<'a> {
        crate::loot::Roll {
            scale: self.rolls_multiplier,
            intensity: self.loot_intensity(x, y),
            location: Some(location),
            policy: Some((&self.loot_policy, &self.catalog)),
        }
    }

    /// Replacing the roll tables leaves existing container contents and RNG intact.
    pub fn is_shop_room(&self, name: &str) -> bool {
        self.loot.is_shop(name)
    }

    pub fn set_loot_tables(&mut self, tables: LootTables) {
        self.loot.replace_distributions(tables);
    }

    pub fn set_body_locations(&mut self, locations: crate::content::BodyLocations) {
        self.catalog.content.body_locations = locations;
    }

    pub fn set_outfit_items(&mut self, items: Arc<OutfitItems>) {
        self.catalog.outfit_items = Some(items);
    }

    pub fn set_carried_animal_definitions(
        &mut self,
        definitions: impl IntoIterator<Item = (String, CarriedAnimalDefinition)>,
    ) {
        self.catalog.carried_animal_definitions = definitions.into_iter().collect();
    }

    pub fn prepare_carried_animal(&self, item: ItemRecord) -> ItemRecord {
        self.catalog.normalize_animal_size_gene(&item).unwrap_or(item)
    }

    /// Whether the `index`-th object of square `(x, y, z)` is a door.
    pub fn is_door_at(&self, x: i32, y: i32, z: i32, index: i16) -> bool {
        self.sprite_at(x, y, z, index)
            .is_some_and(|sprite| self.world.is_door(sprite))
    }

    /// The door or window class of the `index`-th object of square `(x, y, z)`.
    pub fn object_class_at(
        &self,
        x: i32,
        y: i32,
        z: i32,
        index: i16,
    ) -> Option<nec_world::ObjectClass> {
        self.sprite_at(x, y, z, index)
            .and_then(|sprite| self.world.object_class(sprite))
    }

    /// The store, for the object-state records that are not items.
    pub fn store(&self) -> &dyn Store {
        self.store.as_ref()
    }

    pub fn store_mut(&mut self) -> &mut dyn Store {
        self.store.as_mut()
    }

    /// All inventory changes in one gameplay step use the same world sample.
    pub fn world_hours(&self) -> f64 {
        self.loot_policy.world_hours
    }

    pub fn set_food_clock(&mut self, world_age: f64, rot_speed: u8) {
        self.loot_policy.world_hours = world_age;
        self.floor_incubation.sample(world_age);
        self.food_clock =
            food_aging::Clock::new(world_age, rot_speed, self.fridge_rules, self.food_grid);
    }

    /// The dedicated cell's periodic item pass uses wall time, even on short game days.
    pub fn appliance_pass_due(&self, now: u64) -> bool {
        let elapsed = now.saturating_sub(self.last_appliance_pass);
        // After 500 ms allow unrelated writes to queue ahead of this pass.
        // Aging reads the last saved world age during preparation. If that
        // exact key is still in flight, retry next tick instead of blocking
        // that read or using an older clock.
        if elapsed > 5500 {
            !self.store.meta_write_pending(WORLD_AGE_KEY)
        } else {
            elapsed > 5000 && !self.store.periodic_write_busy()
        }
    }

    pub fn set_appliance_transfer_time(&mut self, now: u64) {
        self.appliance_transfer_time = Some(now);
    }

    pub fn process_appliance_food(
        &mut self,
        now: u64,
        chunks: HashSet<(i32, i32)>,
    ) -> Result<Vec<Notice>, Reject> {
        self.process_appliance_food_inner(now, chunks, None).map(|update| update.notices)
    }

    pub fn process_appliance_food_with_cooking(
        &mut self,
        now: u64,
        chunks: HashSet<(i32, i32)>,
        minute: i32,
        heaters: &HashMap<(i32, i32, i32, i16), CookingHeat>,
    ) -> Result<ApplianceFoodUpdates, Reject> {
        self.process_appliance_food_inner(now, chunks, Some((minute, heaters)))
    }

    fn process_appliance_food_inner(
        &mut self,
        now: u64,
        chunks: HashSet<(i32, i32)>,
        cooking: Option<(i32, &HashMap<(i32, i32, i32, i16), CookingHeat>)>,
    ) -> Result<ApplianceFoodUpdates, Reject> {
        let Some(pass) = self.prepare_appliance_food(now, chunks, cooking)? else {
            return Ok(ApplianceFoodUpdates::default());
        };
        self.commit_appliance_food(pass, Vec::new())
    }

    pub fn prepare_appliance_food_with_cooking(
        &mut self,
        now: u64,
        chunks: HashSet<(i32, i32)>,
        minute: i32,
        heaters: &HashMap<(i32, i32, i32, i16), CookingHeat>,
    ) -> Result<Option<ApplianceFoodPass>, Reject> {
        self.prepare_appliance_food(now, chunks, Some((minute, heaters)))
    }

    fn prepare_appliance_food(
        &mut self,
        now: u64,
        chunks: HashSet<(i32, i32)>,
        cooking: Option<(i32, &HashMap<(i32, i32, i32, i16), CookingHeat>)>,
    ) -> Result<Option<ApplianceFoodPass>, Reject> {
        self.last_appliance_pass = now;
        let Some(clock) = self.food_clock else {
            return Ok(None);
        };
        let loading: Vec<_> = chunks.difference(&self.appliance_chunks).copied().collect();
        if !loading.is_empty() {
            let built: Vec<_> = self
                .built_storage
                .iter()
                .filter_map(|(&durable, &((x, y, _), _))| {
                    let chunk = (x.div_euclid(8), y.div_euclid(8));
                    (chunks.contains(&chunk) && !self.appliance_chunks.contains(&chunk)
                        && self.built_food_kind(durable).is_some())
                        .then_some(TopKey::Built { durable })
                })
                .collect();
            for key in built {
                match self.load_top(&key) {
                    Ok(value) => self.enqueue_map_food(&key, None, &value),
                    Err(error) => {
                        eprintln!("m6: cannot queue built appliance {key:?}: {error:?}")
                    }
                }
            }
        }
        for (wx, wy) in loading {
            let slots = self
                .store
                .object_container_slots(wx, wy)
                .map_err(|error| Reject::Storage(error.to_string()))?;
            for slot in slots {
                let Key::ObjectContainer {
                    x,
                    y,
                    z,
                    object,
                    container,
                } = slot
                else {
                    continue;
                };
                let key = TopKey::Object {
                    x,
                    y,
                    z,
                    object,
                    container,
                };
                if self.container_specs(x, y, z, object).is_err()
                    || !self.is_map_food_container(&key)
                {
                    continue;
                }
                match self.load_top(&key) {
                    Ok(value) => self.enqueue_map_food(&key, None, &value),
                    Err(error) => eprintln!("m6: cannot queue map container {key:?}: {error:?}"),
                }
            }
            for (x, y, z, _) in self.store.floor_squares(wx, wy) {
                let key = TopKey::Square { x, y, z };
                if let Ok(TopVal::Square(items)) = self.load_top(&key) {
                    let foods = self.ground_process_food_ids(&items);
                    if !foods.is_empty() {
                        let states = self.appliance_queue.entry(key).or_default();
                        for id in foods {
                            states.entry(id).or_default().queued = true;
                        }
                    }
                }
            }
            self.appliance_chunks.insert((wx, wy));
        }
        self.appliance_chunks.retain(|chunk| chunks.contains(chunk));
        let built_storage = &self.built_storage;
        self.appliance_queue.retain(|key, _| {
            self.tops.contains_key(key)
                && match key {
                    TopKey::Object { x, y, .. } | TopKey::Square { x, y, .. } => {
                        chunks.contains(&(x.div_euclid(8), y.div_euclid(8)))
                    }
                    TopKey::Player(player) => self.players.contains_key(player),
                    TopKey::Built { durable } => built_storage.get(durable).is_some_and(
                        |&((x, y, _), _)| chunks.contains(&(x.div_euclid(8), y.div_euclid(8))),
                    ),
                    _ => false,
                }
        });

        // Stage the item states and transient process entries together. A
        // failed transaction leaves the previous pass's snapshots available.
        let mut next = self.appliance_queue.clone();
        let mut changed = Vec::new();
        let mut notices = Vec::new();
        let mut id_rng = self.id_rng.clone();
        let mut minted = Vec::new();
        let mut aging = food_aging::Batch::new(clock, &self.catalog, self.store.as_ref());
        for (key, items) in &mut next {
            if !items.values().any(|state| state.queued) {
                continue;
            }
            if let Some(mut value) = self.tops.get(key).cloned() {
                let container = match *key {
                    TopKey::Player(player) => Some(ContainerId::PlayerInventory { player }),
                    TopKey::Object {
                        x,
                        y,
                        z,
                        object,
                        container,
                    } if self.is_map_food_container(key) => Some(ContainerId::ObjectContainer {
                        x,
                        y,
                        z: z as i8,
                        index: object,
                        container_index: container,
                    }),
                    TopKey::Built { durable } => self.built_storage_index(durable).map(
                        |(x, y, z, index)| ContainerId::ObjectContainer {
                            x,
                            y,
                            z: z as i8,
                            index,
                            container_index: 0,
                        },
                    ),
                    _ => None,
                };
                let location = self.top_food_storage(key);
                let spoilage_depth = match key {
                    TopKey::Player(_) => Some(food_aging::MAX_DEPTH),
                    TopKey::Square { .. } => Some(1),
                    _ if container.is_some() => Some(0),
                    _ => None,
                };
                aging.set_spoilage(
                    self.floor_food.removal_days(),
                    location.at(0).and(spoilage_depth),
                );
                aging.set_cooking(cooking.map(|(minute, heaters)| {
                    let heater = self.map_cooking_container(key).map(|(key, microwave)| {
                        heaters.get(&key).copied().unwrap_or(CookingHeat { temperature: 1.0, microwave })
                    });
                    food_aging::CookingSample { minute, heater }
                }));
                let floor_container = match key {
                    TopKey::Square { x, y, z } => Some(ContainerId::Floor {
                        x: *x, y: *y, z: *z as i8, squares: Vec::new(),
                    }),
                    _ => None,
                };
                let mut modified = value.process_food(
                    &mut aging,
                    location,
                    items,
                    now,
                    container.as_ref().or(floor_container.as_ref()),
                )?;
                if let (Some(container), TopVal::Container(data)) = (container, &mut value) {
                    modified |= self.stage_container_spoilage(
                        data,
                        container,
                        location,
                        items,
                        &mut aging,
                        &mut id_rng,
                        &mut minted,
                        &mut notices,
                    )?;
                }
                if let (&TopKey::Square { x, y, z }, TopVal::Square(floor)) = (key, &mut value) {
                    if let Some(base) = self.ground_objects(x, y, z) {
                        let mut index = 0;
                        for _ in 0..floor.len() {
                            let original = &mut floor[index].record;
                            if self.catalog.is_bag(original) {
                                if let Some(mut bag) = original.bag() {
                                    let container = ContainerId::WorldObject {
                                        x,
                                        y,
                                        z: z as i8,
                                        world_item_id: original.id(),
                                    };
                                    if self.stage_container_spoilage(
                                        &mut bag.contents,
                                        container,
                                        location.in_bags(1),
                                        items,
                                        &mut aging,
                                        &mut id_rng,
                                        &mut minted,
                                        &mut notices,
                                    )? {
                                        *original = original.with_bag(&bag).ok_or_else(|| {
                                            Reject::Storage(
                                                "cannot write spoilage inside a grounded bag"
                                                    .into(),
                                            )
                                        })?;
                                        modified = true;
                                    }
                                }
                                index += 1;
                                continue;
                            }
                            let original = &floor[index];
                            let Some(replacement) = self.stage_spoilage(
                                &original.record,
                                location,
                                items,
                                &mut aging,
                                &mut id_rng,
                                &mut minted,
                            )?
                            else {
                                index += 1;
                                continue;
                            };
                            let audience = Audience::Near { x, y };
                            if let Some(item) = replacement {
                                let offset = original.offset;
                                notices.push(Notice {
                                    audience,
                                    change: Change::GroundAdd {
                                        x,
                                        y,
                                        z,
                                        index: (base + floor.len()) as i32,
                                        offset,
                                        item: item.clone(),
                                    },
                                });
                                floor.push(FloorItem {
                                    drop_time: Some(self.world_hours()),
                                    ignore_remove_sandbox: false,
                                    record: item,
                                    offset,
                                });
                            }
                            floor.remove(index);
                            notices.push(Notice {
                                audience,
                                change: Change::GroundRemove {
                                    x,
                                    y,
                                    z,
                                    index: (base + index) as i16,
                                },
                            });
                            modified = true;
                        }
                    }
                }
                if modified {
                    changed.push((key.clone(), value));
                }
            }
        }
        let cooking_stats = std::mem::take(&mut aging.cooking_stats);
        let cooking_chefs = std::mem::take(&mut aging.cooking_chefs);
        let cooking_ignitions = std::mem::take(&mut aging.cooking_ignitions);
        let mut writes = aging.writes();
        for notice in &notices {
            if let Change::Remove {
                container: ContainerId::PlayerInventory { player },
                ids,
            } = &notice.change
            {
                writes.extend(self.spoiled_hands_write(*player, ids));
            }
        }
        next.retain(|_, items| !items.is_empty());
        Ok(Some(ApplianceFoodPass {
            changed,
            writes,
            queue: next,
            rng: id_rng,
            updates: ApplianceFoodUpdates { notices, cooking_stats },
            cooking_chefs,
            cooking_ignitions,
        }))
    }

    /// Only autonomous map food with unchanged identities and no gameplay
    /// effects may wait alongside motion traffic. A player action, cooking
    /// notification, replacement or ignition still takes the inline path.
    pub fn begin_appliance_refresh(&mut self, pass: ApplianceFoodPass) -> Result<ApplianceSave, Reject> {
        if pass.changed.is_empty()
            || !pass.updates.notices.is_empty()
            || !pass.updates.cooking_stats.is_empty()
            || !pass.cooking_chefs.is_empty()
            || !pass.cooking_ignitions.is_empty()
            || pass.rng.state() != self.id_rng.state()
            || !pass.changed.iter().all(|(k, v)| matches!((k, v), (TopKey::Object { .. }, TopVal::Container(_))))
        {
            return Ok(ApplianceSave::Inline(pass));
        }
        let mut batch = Vec::with_capacity(pass.changed.len() + pass.writes.len() + 1);
        for (key, value) in &pass.changed {
            let TopVal::Container(data) = value else { unreachable!() };
            batch.push(self.container_write(key, store_key(key), data));
        }
        batch.extend_from_slice(&pass.writes);
        batch.push(self.allocator_write());
        match self.store.queue_refresh(batch).map_err(|e| Reject::Storage(e.to_string()))? {
            Some(result) => Ok(ApplianceSave::Queued(PendingApplianceRefresh { pass, result })),
            None => Ok(ApplianceSave::Inline(pass)),
        }
    }

    /// A periodic animal step with no item edits writes the same pair as
    /// apply_item_edits(&[], vec![record]). All other actions stay inline.
    pub fn queue_animal_refresh(&mut self, record: StoreWrite) -> std::io::Result<Option<nec_persist::CommitResult>> {
        self.queue_record_refresh(vec![record])
    }

    /// The no-item-edit form of apply_item_edits for periodic updates.
    pub fn queue_record_refresh(&mut self, mut records: Vec<StoreWrite>) -> std::io::Result<Option<nec_persist::CommitResult>> {
        records.push(self.allocator_write());
        self.store.queue_refresh(records)
    }

    /// Make the food changes and dependent gameplay records durable together.
    pub fn commit_appliance_food(
        &mut self,
        pass: ApplianceFoodPass,
        extra: Vec<StoreWrite>,
    ) -> Result<ApplianceFoodUpdates, Reject> {
        let ApplianceFoodPass { changed, mut writes, queue, rng, updates, .. } = pass;
        writes.extend(extra);
        let previous_rng = std::mem::replace(&mut self.id_rng, rng);
        if let Err(error) = self.write_tops_with(changed, writes) {
            self.id_rng = previous_rng;
            return Err(error);
        }
        self.appliance_queue = queue;
        Ok(updates)
    }

    fn stage_container_spoilage(
        &self,
        data: &mut ItemContainerData,
        container: ContainerId,
        location: FoodLocation,
        items: &mut HashMap<i32, food_aging::ProcessHeat>,
        aging: &mut food_aging::Batch<'_>,
        rng: &mut Rng,
        minted: &mut Vec<i32>,
        notices: &mut Vec<Notice>,
    ) -> Result<bool, Reject> {
        let mut ids = Vec::new();
        let mut replacements = Vec::new();
        let carried_player = match container {
            ContainerId::PlayerInventory { player }
            | ContainerId::InventoryContainer { player, .. } => Some(player),
            _ => None,
        };
        let mut changed = false;
        for item in &mut data.items {
            if let Some(microwave) = aging.cooking_replacements.remove(&item.id()) {
                for mut replacement in self.cooked_food_replacements(item, microwave, rng, minted)? {
                    aging.apply(&mut replacement, &mut |_, _| Some(None), location, &mut |_| {})?;
                    if replacement.food().is_some() {
                        items.insert(replacement.id(), food_aging::ProcessHeat::default());
                    }
                    replacements.push(replacement);
                }
                ids.push(item.id());
                aging.forget(item.id());
                items.remove(&item.id());
            } else if let Some(replacement) =
                self.stage_spoilage(item, location, items, aging, rng, minted)?
            {
                ids.push(item.id());
                replacements.extend(replacement);
            } else if let Some(player) = carried_player
                .filter(|_| location.can_descend_into_bag() && self.catalog.is_bag(item))
            {
                if let Some(mut bag) = item.bag() {
                    let nested = ContainerId::InventoryContainer {
                        player,
                        world_item_id: item.id(),
                    };
                    if self.stage_container_spoilage(
                        &mut bag.contents,
                        nested,
                        location.in_bags(1),
                        items,
                        aging,
                        rng,
                        minted,
                        notices,
                    )? {
                        *item = item.with_bag(&bag).ok_or_else(|| {
                            Reject::Storage("cannot write spoilage inside a carried bag".into())
                        })?;
                        changed = true;
                    }
                }
            }
        }
        if ids.is_empty() {
            return Ok(changed);
        }
        data.items.retain(|item| !ids.contains(&item.id()));
        let audience = audience_of(&container);
        if !replacements.is_empty() {
            data.items.extend(replacements.iter().cloned());
            notices.push(Notice {
                audience,
                change: Change::Add {
                    container: container.clone(),
                    items: replacements,
                },
            });
        }
        notices.push(Notice {
            audience,
            change: Change::Remove { container, ids },
        });
        Ok(true)
    }

    fn cooked_food_replacements(
        &self,
        source: &ItemRecord,
        microwave: bool,
        rng: &mut Rng,
        minted: &mut Vec<i32>,
    ) -> Result<Vec<ItemRecord>, Reject> {
        let origin = self.catalog.info(source.registry_id()).expect("validated Food");
        let mut replacements = Vec::new();
        for target in &origin.script.food.replace_on_cooked {
            let Some(registry) = self.catalog.lookup(target) else { continue };
            let info = self.catalog.info(registry).expect("indexed replacement");
            let id = fresh_id(rng, &self.known_ids, minted, &[]);
            let mut item = self.catalog.build(registry, id, self.seed)
                .ok_or(Reject::Unsupported("cooked Food replacement"))?;
            copy_replacement_condition(source, origin, &mut item, info);
            if microwave && info.script.food.bad_in_microwave {
                if let Some(mut food) = item.food() {
                    food.unhappy_change = Some(5.0);
                    food.boredom_change = Some(5.0);
                    food.cooked_in_microwave = true;
                    item = item.with_food(&food).expect("new Food accepts its tail");
                }
            }
            minted.push(id);
            replacements.push(item);
        }
        Ok(replacements)
    }

    fn spoiled_hands_write(&self, player: i16, ids: &[i32]) -> Option<StoreWrite> {
        let key = self.loaded_player_profile_key(player)?;
        let mut profile = SavedProfile::decode(&self.store.get(&key)?).ok()?;
        let keep = |id| if ids.contains(&id) { -1 } else { id };
        let hands = (keep(profile.hands.0), keep(profile.hands.1));
        if hands == profile.hands {
            return None;
        }
        profile.hands = hands;
        Some(StoreWrite::put(key, profile.encode()))
    }

    fn stage_spoilage(
        &self,
        item: &ItemRecord,
        location: FoodLocation,
        items: &mut HashMap<i32, food_aging::ProcessHeat>,
        aging: &mut food_aging::Batch<'_>,
        rng: &mut Rng,
        minted: &mut Vec<i32>,
    ) -> Result<Option<Option<ItemRecord>>, Reject> {
        let id = item.id();
        if !items.get(&id).is_some_and(|state| state.queued) {
            return Ok(None);
        }
        let replacement = if let Some(target) = aging.rotten_replacement(item) {
            match self.rotten_food_replacement(item, target, rng, minted) {
                Ok(replacement) => replacement,
                Err(error) => {
                    eprintln!("m6: cannot replace spoiled food {id}: {error:?}");
                    return Ok(None);
                }
            }
        } else if aging.should_remove_rotten(item) {
            None
        } else {
            return Ok(None);
        };
        let mut replacement = replacement;
        if let Some(replacement) = &mut replacement {
            aging.apply(replacement, &mut |_, _| Some(None), location, &mut |_| {})?;
            items.insert(replacement.id(), food_aging::ProcessHeat::default());
        }
        aging.forget(id);
        items.remove(&id);
        Ok(Some(replacement))
    }

    fn rotten_food_replacement(
        &self,
        source: &ItemRecord,
        target: &str,
        rng: &mut Rng,
        minted: &mut Vec<i32>,
    ) -> Result<Option<ItemRecord>, Reject> {
        let origin = self
            .catalog
            .info(source.registry_id())
            .expect("indexed Food record");
        let module = origin
            .full_type
            .split_once('.')
            .map_or("Base", |(module, _)| module);
        let qualified;
        let target = if target.contains('.') {
            target
        } else {
            qualified = format!("{module}.{target}");
            &qualified
        };
        let Some(registry) = self.catalog.lookup(target) else {
            return Ok(None);
        };
        let target_info = self.catalog.info(registry).expect("indexed replacement");
        if target_info.script.kind != "food" {
            return Ok(None);
        }
        let id = fresh_id(rng, &self.known_ids, minted, &[]);
        let mut item = self
            .catalog
            .build(registry, id, self.seed)
            .ok_or(Reject::Unsupported("food spoilage replacement"))?;
        let original = source.food().expect("eligible Food");
        let mut food = item.food().expect("new Food");
        food.age = original.age;
        food.nutrition = original.nutrition;
        food.base_hunger = original.base_hunger;
        food.hunger_change = original.hunger_change;
        food.boredom_change = original.boredom_change;
        food.unhappy_change = original.unhappy_change;
        item = item.with_food(&food).expect("new Food accepts its tail");
        copy_replacement_condition(source, origin, &mut item, target_info);
        minted.push(id);
        Ok(Some(item))
    }

    fn enqueue_map_food(&mut self, key: &TopKey, old: Option<&TopVal>, new: &TopVal) {
        let TopVal::Container(data) = new else { return };
        let prior = match old {
            Some(TopVal::Container(data)) => data.items.as_slice(),
            _ => &[],
        };
        let cooking_container = self.map_cooking_container(key).is_some();
        let entry = self.appliance_queue.entry(key.clone()).or_default();
        let mut present = HashSet::new();
        new.visit_food(&self.catalog, |id, _| {
            present.insert(id);
        });
        entry.retain(|id, _| present.contains(id));
        for item in &data.items {
            if !prior.iter().any(|previous| previous.id() == item.id())
                && (food_aging::can_process_appliance(&self.catalog, item)
                    || (cooking_container || food_aging::has_cooking_heat(item))
                        && food_aging::can_process_cooking(&self.catalog, item))
            {
                entry.entry(item.id()).or_default();
            }
        }
        if entry.is_empty() {
            self.appliance_queue.remove(key);
        }
    }

    fn food_process_root(&self, loc: &Loc) -> Option<TopKey> {
        if let Some(top) = self.active_map_food_container(loc) {
            return Some(top.clone());
        }
        self.appliance_transfer_time?;
        match loc {
            Loc::Container {
                top: top @ TopKey::Player(_),
                ..
            } => Some(top.clone()),
            Loc::WorldItem { x, y, z, .. } => Some(TopKey::Square {
                x: *x,
                y: *y,
                z: *z,
            }),
            Loc::Ground { z, squares } => {
                let (x, y) = *squares.first()?;
                Some(TopKey::Square { x, y, z: *z })
            }
            _ => None,
        }
    }

    fn ground_process_food_ids(&self, floor: &[FloorItem]) -> HashSet<i32> {
        let mut ids = HashSet::new();
        for FloorItem { record, .. } in floor {
            if self.catalog.is_bag(record) {
                if let Some(bag) = record.bag() {
                    ids.extend(bag.contents.items.iter().filter_map(|item| {
                        food_aging::can_process_appliance(&self.catalog, item).then(|| item.id())
                    }));
                }
            } else if (food_aging::has_cooking_heat(record)
                && food_aging::can_process_cooking(&self.catalog, record))
                || food_aging::active_spoilage_food(
                &self.catalog,
                record,
                self.floor_food.removal_days(),
            ) {
                ids.insert(record.id());
            }
        }
        ids
    }

    fn enqueue_carried_spoilage(
        catalog: &ItemCatalog,
        days: Option<i32>,
        queue: &mut HashMap<TopKey, HashMap<i32, food_aging::ProcessHeat>>,
        key: &TopKey,
        data: &ItemContainerData,
    ) {
        food_aging::visit_food(catalog, &data.items, 0, &mut |item, _| {
            if (food_aging::has_cooking_heat(item) && food_aging::can_process_cooking(catalog, item))
                || food_aging::active_spoilage_food(catalog, item, days) {
                queue
                    .entry(key.clone())
                    .or_default()
                    .entry(item.id())
                    .or_default()
                    .queued = true;
            }
        });
    }

    fn active_map_food_container<'a>(&self, loc: &'a Loc) -> Option<&'a TopKey> {
        let Loc::Container { top, .. } = loc else {
            return None;
        };
        let chunk = self.appliance_food_chunk(top)?;
        (self.appliance_transfer_time.is_some() || self.appliance_chunks.contains(&chunk))
            .then_some(top)
    }

    fn appliance_food_chunk(&self, key: &TopKey) -> Option<(i32, i32)> {
        let (x, y) = match *key {
            TopKey::Object { x, y, .. } if self.is_map_food_container(key) => (x, y),
            TopKey::Built { durable } => {
                self.built_food_kind(durable)?;
                let &((x, y, _), _) = self.built_storage.get(&durable)?;
                (x, y)
            }
            _ => return None,
        };
        Some((x.div_euclid(8), y.div_euclid(8)))
    }

    /// Save the food-history epochs atomically with a live sandbox edit.
    pub fn save_food_storage_settings(
        &mut self,
        sandbox: &crate::population::Sandbox,
        writes: Vec<StoreWrite>,
    ) -> Result<(), Reject> {
        self.save_food_storage_settings_with_power(sandbox, writes, None)
    }

    /// Commit live grid or generator settings with the resulting food samples.
    pub fn save_food_storage_settings_with_generator_power(
        &mut self,
        sandbox: &crate::population::Sandbox,
        writes: Vec<StoreWrite>,
        coverage: &Coverage,
    ) -> Result<(), Reject> {
        self.save_food_storage_settings_with_power(sandbox, writes, Some(coverage))
    }

    fn save_food_storage_settings_with_power(
        &mut self,
        sandbox: &crate::population::Sandbox,
        mut writes: Vec<StoreWrite>,
        coverage: Option<&Coverage>,
    ) -> Result<(), Reject> {
        let mut settings = self.floor_food;
        let mut grid = self.food_grid;
        let fridge = food_aging::FridgeRules::from_sandbox(sandbox);
        writes.extend(settings.change(sandbox.rotten_food_removal_days));
        writes.extend(grid.change(sandbox));
        let destination_clock = self.food_clock.map(|mut clock| {
            clock.fridge = fridge;
            clock.grid = grid;
            clock
        });
        if let Some(coverage) = coverage {
            let change = GeneratorPowerChange {
                plugs: None,
                coverage,
                settle_previous: true,
                food_epoch: settings.epoch(),
                destination_clock,
            };
            self.commit_item_edits_with_power(false, &[], writes, Some(change), |_| (0.5, 0.5, 0.0))?;
            self.generator_coverage = coverage.clone();
        } else if !writes.is_empty() {
            self.store
                .commit(&writes)
                .map_err(|error| Reject::Storage(error.to_string()))?;
        }
        if self.floor_food.removal_days() != settings.removal_days() {
            for (key, value) in &self.tops {
                if let (TopKey::Player(_), TopVal::Container(data)) = (key, value) {
                    Self::enqueue_carried_spoilage(
                        &self.catalog,
                        settings.removal_days(),
                        &mut self.appliance_queue,
                        key,
                        data,
                    );
                }
            }
        }
        self.floor_food = settings;
        self.fridge_rules = fridge;
        self.food_grid = grid;
        self.food_clock = destination_clock;
        Ok(())
    }

    fn top_food_storage(&self, key: &TopKey) -> FoodLocation {
        self.top_food_storage_with(key, &self.generator_coverage, self.floor_food.epoch())
    }

    fn top_food_storage_with(
        &self,
        key: &TopKey,
        coverage: &Coverage,
        food_epoch: Option<u64>,
    ) -> FoodLocation {
        match key {
            TopKey::Player(_) => FoodLocation::new(Some(FoodStorage::Carried)),
            TopKey::Square { .. } => FoodLocation::new(self.floor_food.storage()),
            TopKey::Built { durable } if self.built_food_kind(*durable) == Some(BuiltFoodKind::Ambient) => {
                FoodLocation::new(food_epoch.map(|food_epoch| FoodStorage::BuiltContainer {
                    durable: *durable,
                    food_epoch,
                }))
                .with_cooking_container(self.map_cooking_container(key).is_some())
            }
            TopKey::Object { .. } | TopKey::Built { .. } => {
                if let Some(site) = self.ambient_container(key) {
                    return FoodLocation::new(food_epoch.map(|food_epoch| {
                        FoodStorage::AmbientContainer(food_aging::ContainerSite {
                            site,
                            food_epoch,
                        })
                    }))
                    .with_cooking_container(self.map_cooking_container(key).is_some());
                }
                self.cold_appliance(key)
                    .map_or_else(FoodLocation::default, |appliance| {
                        let powered = self.cold_supply(coverage, appliance.site);
                        let saved = self.store.get(&appliance.site.key());
                        let recorded = saved.as_deref().and_then(GeneratorProof::decode);
                        let proof = match recorded {
                            Some(proof) if proof.unplugged || (proof.powered, proof.local) == powered => {
                                return FoodLocation::new(appliance.storage(food_epoch, proof))
                            }
                            Some(proof) => proof.transition(powered),
                            None => Some(GeneratorProof::first(powered)),
                        };
                        // A current observation can repair a missing or unreadable
                        // site row. Only the old audited grid saves predate that row.
                        FoodLocation::new(
                            proof.and_then(|proof| appliance.storage(food_epoch, proof)),
                        )
                        .with_unproved_source(
                            powered.0 || powered.1 || saved.is_some() || !appliance.legacy_grid_scope,
                        )
                    })
            }
            _ => FoodLocation::default(),
        }
    }

    fn loc_food_storage(&self, loc: &Loc) -> FoodLocation {
        match loc {
            Loc::Container { top, path } => self.top_food_storage(top).in_bags(path.len()),
            Loc::Ground { .. } | Loc::WorldItem { .. } => {
                FoodLocation::new(self.floor_food.storage())
            }
        }
    }

    // A built container may change its network index when a neighbor goes
    // away. Use the durable ID for aging and resolve the live index on send.
    fn built_food_kind(&self, durable: i32) -> Option<BuiltFoodKind> {
        let &(at, index) = self.built_storage.get(&durable)?;
        let row = self.built.get(&at)?.get(index)?;
        match row.container.as_ref()?.0.as_str() {
            "composter" => None,
            "freezer" => Some(BuiltFoodKind::Freezer),
            "fridge" => Some(BuiltFoodKind::Fridge),
            _ if self.fridge_sprites.contains(&row.sprite) => Some(BuiltFoodKind::Fridge),
            _ => Some(BuiltFoodKind::Ambient),
        }
    }

    // ItemContainer.isSquarePowered uses cardinal room neighbors for grid
    // access. Generator access instead follows the consumer's exterior flag.
    // IsoObject.getSpriteGridObjects excludes self. ItemContainer only falls
    // back to the original square if no other grid member is present.
    fn other_cold_supply(
        &self, [x, y, z]: [i32; 3], sprite: i32, test: impl Fn([i32; 3]) -> bool,
    ) -> Option<bool> {
        let tiles = self.world.authored_map()?.tiles();
        let base = tiles.moveable_by_id(sprite)?;
        let (index, total) = base.grid?;
        if total <= 1 { return None; }
        let (width, height) = base.grid_size?;
        let area = width * height;
        let origin = [x - (index - 1) % width, y - (index - 1) % area / width, z - (index - 1) / area];
        let mut found = false;
        for pos in 0..total {
            if pos + 1 == index { continue; }
            let at = [origin[0] + pos % width, origin[1] + pos % area / width, origin[2] + pos / area];
            let [a, b, c] = at;
            let belongs = |id| {
                tiles.moveable_by_id(id).is_some_and(|tile| {
                    tile.grid == Some((pos + 1, total))
                        && tiles.sheet_of(id).map(|p| p.0) == tiles.sheet_of(sprite).map(|p| p.0)
                        && ["Facing", "GroupName", "CustomName"].iter()
                            .all(|key| tile.get(key) == base.get(key))
                })
            };
            let present = self.world.square(a, b, c).is_some_and(|sq| {
                sq.sprites.iter().enumerate().any(|(i, &id)| {
                    belongs(id) && !self.burnt_map_objects.contains(&(a, b, c, i as i16))
                })
            }) || self.built.get(&(a, b, c)).is_some_and(|rows| rows.iter().any(|row| belongs(row.sprite)));
            if present {
                if test(at) { return Some(true); }
                found = true;
            }
        }
        found.then_some(false)
    }

    fn cold_supply(&self, coverage: &Coverage, site: ApplianceSite) -> (bool, bool) {
        let local = self.food_generator_power(coverage, site.at);
        let powered = self.other_cold_supply(site.at, site.sprite, |at| self.food_generator_power(coverage, at));
        (powered.unwrap_or(local), local)
    }

    fn appliance_grid(&self, at: [i32; 3], sprite: i32, room: Option<&str>) -> bool {
        self.other_cold_supply(at, sprite, |pt @ [x, y, z]| {
            self.world.square(x, y, z).is_some_and(|sq| self.cold_grid_eligible(pt, sq.room.as_deref()))
        }).unwrap_or_else(|| self.cold_grid_eligible(at, room))
    }

    fn cold_grid_eligible(&self, [x, y, z]: [i32; 3], room: Option<&str>) -> bool {
        if self.food_power_regions.no_power(x, y) {
            return false;
        }
        if let Some(name) = room {
            return !name.to_ascii_lowercase().contains("derelict");
        }
        [(0, -1), (0, 1), (-1, 0), (1, 0)].into_iter().any(|(dx, dy)| {
            self.world.square(x.saturating_add(dx), y.saturating_add(dy), z)
                .is_some_and(|sq| sq.room.is_some())
        })
    }

    fn food_generator_power(&self, coverage: &Coverage, at @ [x, y, z]: [i32; 3]) -> bool {
        if !coverage.covers(at, false) {
            return false;
        }
        if coverage.covers(at, true)
            || self.world.square(x, y, z).is_some_and(|sq| sq.room.is_some())
            || self.world.authored_roof_above(at)
        {
            return true;
        }
        let Some(map) = self.world.authored_map() else { return false };
        (z.max(0) + 1..=31).any(|level| {
            self.built.get(&(x, y, level)).is_some_and(|rows| {
                rows.iter().any(|row| map.tiles().blocks_rain(row.sprite))
            })
        })
    }

    fn cold_appliance(&self, key: &TopKey) -> Option<ColdAppliance> {
        if let TopKey::Built { durable } = *key {
            let &((x, y, z), index) = self.built_storage.get(&durable)?;
            let row = self.built.get(&(x, y, z))?.get(index)?;
            let kind = self.built_food_kind(durable)?;
            if kind == BuiltFoodKind::Ambient || durable < 0 {
                return None;
            }
            let room = self.world.square(x, y, z)?.room;
            // Negative object numbers cannot collide with authored map slots.
            // Retain all 31 durable ID bits even if another object moves.
            return Some(ColdAppliance {
                site: ApplianceSite {
                    at: [x, y, z],
                    object: !((durable >> 16) as i16),
                    slot: durable as i16,
                    sprite: row.sprite,
                },
                freezer: kind == BuiltFoodKind::Freezer,
                grid_eligible: self.appliance_grid([x, y, z], row.sprite, room.as_deref()),
                legacy_grid_scope: false,
            });
        }
        let &TopKey::Object {
            x,
            y,
            z,
            object,
            container: slot,
        } = key
        else {
            return None;
        };
        if self.burnt_map_objects.contains(&(x, y, z, object)) {
            return None;
        }
        let kinds = self.object_containers.get(&(x, y, z, object))?;
        let (kind, _) = kinds.get(usize::try_from(slot).ok()?)?;
        let square = self.world.square(x, y, z)?;
        let sprite = *square.sprites.get(usize::try_from(object).ok()?)?;
        let freezer = match kind.as_str() {
            "freezer" => true,
            "fridge" => false,
            _ if self.fridge_sprites.contains(&sprite) => false,
            _ => return None,
        };
        let room = square.room.as_deref();
        let at = [x, y, z];
        let legacy_grid_scope =
            room == Some("kitchen") && self.food_appliances.get(&(at, object)) == Some(&sprite);
        Some(ColdAppliance {
            site: ApplianceSite {
                at,
                // Appliance proofs and food ageing intervals both persist this identity.
                object: self.world.legacy_object_index(at, object),
                slot,
                sprite,
            },
            freezer,
            grid_eligible: self.appliance_grid(at, sprite, room),
            legacy_grid_scope,
        })
    }

    fn is_map_food_container(&self, key: &TopKey) -> bool {
        self.ambient_container(key).is_some() || self.cold_appliance(key).is_some()
    }

    fn built_storage_index(&self, durable: i32) -> Option<(i32, i32, i32, i16)> {
        let &((x, y, z), index) = self.built_storage.get(&durable)?;
        let base = self.world.square(x, y, z)?.sprites.len();
        Some((x, y, z, i16::try_from(base + index).ok()?))
    }

    fn map_cooking_container(&self, key: &TopKey) -> Option<((i32, i32, i32, i16), bool)> {
        if let TopKey::Built { durable } = key {
            let &(at, index) = self.built_storage.get(durable)?;
            let kind = &self.built.get(&at)?.get(index)?.container.as_ref()?.0;
            if !matches!(kind.as_str(), "campfire" | "barbecue") {
                return None;
            }
            return Some((self.built_storage_index(*durable)?, false));
        }
        let &TopKey::Object { x, y, z, object, container: 0 } = key else { return None };
        if self.burnt_map_objects.contains(&(x, y, z, object)) {
            return None;
        }
        let kinds = self.object_containers.get(&(x, y, z, object))?;
        let (kind, _) = kinds.first()?;
        let microwave = match kind.as_str() {
            "microwave" => true,
            "stove" | "fireplace" | "woodstove" | "barbecue" | "barbecuepropane" => false,
            _ => return None,
        };
        Some(((x, y, z, object), microwave))
    }

    fn ambient_container(&self, key: &TopKey) -> Option<ApplianceSite> {
        let &TopKey::Object {
            x,
            y,
            z,
            object,
            container: slot,
        } = key
        else {
            return None;
        };
        if self.burnt_map_objects.contains(&(x, y, z, object)) {
            return None;
        }
        let (kind, _) = self
            .object_containers
            .get(&(x, y, z, object))?
            .get(usize::try_from(slot).ok()?)?;
        // IsoObject.addToWorld queues every ordinary container regardless
        // of room. Cold appliances and compost have their own clocks.
        if matches!(kind.as_str(), "fridge" | "freezer" | "composter") {
            return None;
        }
        let square = self.world.square(x, y, z)?;
        let sprite = *square.sprites.get(usize::try_from(object).ok()?)?;
        if self.fridge_sprites.contains(&sprite) {
            return None;
        }
        let at = [x, y, z];
        Some(ApplianceSite {
            at,
            object: self.world.legacy_object_index(at, object),
            slot,
            sprite,
        })
    }

    fn stage_generator_food_changes(
        &mut self,
        change: GeneratorPowerChange<'_>,
        work: &mut Work,
        records: &mut Vec<StoreWrite>,
    ) -> Result<HashMap<TopKey, (FoodLocation, FoodLocation)>, Reject> {
        let observed = self
            .store
            .meta_entries(food_power::PREFIX)
            .map_err(|error| Reject::Storage(error.to_string()))?;
        let mut sites: BTreeMap<_, _> = observed
            .into_iter()
            .filter_map(|(name, value)| {
                Some((
                    ApplianceSite::decode(&name)?,
                    GeneratorProof::decode(&value)?,
                ))
            })
            .collect();
        if let Some((targets, _)) = change.plugs {
            for &site in targets {
                sites.entry(site).or_insert_with(|| {
                    GeneratorProof::first(self.cold_supply(&self.generator_coverage, site))
                });
            }
        }
        let audited: Vec<_> = self.food_appliances.keys().copied().collect();
        // Older M6 saves can have a committed grid interval without a
        // generator registry row. Include any already stored audited slots.
        for ([x, y, z], object) in audited {
            let Ok(specs) = self.container_specs(x, y, z, object) else {
                continue;
            };
            for container in 0..specs.len() as i16 {
                let key = TopKey::Object {
                    x,
                    y,
                    z,
                    object,
                    container,
                };
                if let Some(appliance) = self
                    .cold_appliance(&key)
                    .filter(|appliance| appliance.legacy_grid_scope)
                {
                    if self.store.get(&store_key(&key)).is_some() {
                        sites.entry(appliance.site).or_default();
                    }
                }
            }
        }
        let mut transitions = HashMap::new();
        let grid_changed = matches!(
            (self.food_clock, change.destination_clock),
            (Some(before), Some(after)) if before.grid != after.grid
        );
        for (site, previous) in sites {
            let unplugged = change.plugs.filter(|(targets, _)| targets.contains(&site))
                .map_or(previous.unplugged, |(_, state)| state);
            let switched = unplugged != previous.unplugged;
            let supply = if unplugged { (false, false) } else { self.cold_supply(change.coverage, site) };
            let unchanged = !switched && (previous.powered, previous.local) == supply;
            if unchanged && (supply.0 && supply.1 || !grid_changed) {
                continue;
            }
            let [x, y, z] = site.at;
            let key = if site.object < 0 {
                TopKey::Built {
                    durable: (i32::from(!site.object) << 16) | i32::from(site.slot as u16),
                }
            } else {
                let Some(object) = self.world.live_object_index(site.at, site.object) else {
                    continue;
                };
                if self.container_specs(x, y, z, object).is_err() {
                    continue;
                }
                TopKey::Object { x, y, z, object, container: site.slot }
            };
            let durable = store_key(&key);
            if records
                .iter()
                .any(|write| write.key == durable && write.value.is_none())
            {
                continue;
            }
            let Some(appliance) = self
                .cold_appliance(&key)
                .filter(|appliance| appliance.site == site)
            else {
                continue;
            };
            let mut next = if unchanged {
                previous
            } else {
                previous
                    .switch(supply, unplugged)
                    .ok_or_else(|| Reject::Storage("food power revision exhausted".into()))?
            };
            let known_previous = change.settle_previous
                && (previous.unplugged || self.cold_supply(&self.generator_coverage, site) == (previous.powered, previous.local))
                && self
                    .store
                    .get(&site.key())
                    .is_none_or(|record| GeneratorProof::decode(&record) == Some(previous));
            if known_previous && previous.powered && !supply.0 {
                let prior_off = self
                    .food_clock
                    .and_then(food_aging::Clock::steady_outage_epoch);
                let next_off = change
                    .destination_clock
                    .and_then(food_aging::Clock::steady_outage_epoch);
                if let Some(epoch) = prior_off.filter(|epoch| Some(*epoch) == next_off) {
                    next = next.with_steady_outage(epoch);
                }
            }
            let before = if known_previous {
                appliance.storage(self.floor_food.epoch(), previous)
            } else {
                None
            };
            let after = appliance.storage(change.food_epoch, next);
            let loc = Loc::Container {
                top: key.clone(),
                path: Vec::new(),
            };
            self.stage(work, &loc)?;
            if previous != next {
                records.push(next.write(site));
            }
            transitions.insert(key, (FoodLocation::new(before), FoodLocation::new(after)));
        }
        Ok(transitions)
    }

    /// Preview the owned Eat record without committing its sample. The ensuing
    /// item edit commits the remainder and player effects together.
    pub fn preview_carried_food(
        &mut self,
        id: &ContainerId,
        item: &mut ItemRecord,
    ) -> Result<(), Reject> {
        if let Some(clock) = self.food_clock {
            if self.resolve(id)?.is_carried() {
                let mut aging = food_aging::Batch::new(clock, &self.catalog, self.store.as_ref());
                aging.apply(
                    item,
                    &mut |_, _| Some(Some(FoodStorage::Carried)),
                    FoodLocation::new(Some(FoodStorage::Carried)),
                    &mut |_| {},
                )?;
            }
        }
        Ok(())
    }

    /// Stage a living inventory at its supported clock boundary before the
    /// corpse packet and durable corpse record are constructed.
    pub fn stage_carried_food_for_death(
        &mut self,
        id: i16,
    ) -> Result<(ItemContainerData, Vec<StoreWrite>), Reject> {
        let (inventory, _, writes) = self.stage_carried_food(id, false)?;
        Ok((inventory, writes))
    }

    fn stage_carried_food(
        &mut self,
        id: i16,
        carried: bool,
    ) -> Result<(ItemContainerData, bool, Vec<StoreWrite>), Reject> {
        let mut inventory = self
            .player_inventory(id)
            .ok_or_else(|| Reject::Storage("unreadable inventory".into()))?;
        let mut changed = false;
        let mut writes = Vec::new();
        if let Some(clock) = self.food_clock {
            let mut aging = food_aging::Batch::new(clock, &self.catalog, self.store.as_ref());
            for item in &mut inventory.items {
                changed |= aging.apply(
                    item,
                    &mut |_, _| Some(Some(FoodStorage::Carried)),
                    FoodLocation::new(carried.then_some(FoodStorage::Carried)),
                    &mut |_| {},
                )?;
            }
            writes = aging.writes();
        }
        Ok((inventory, changed, writes))
    }

    pub fn refresh_carried_food(&mut self, id: i16) -> Result<ItemContainerData, Reject> {
        let (inventory, changed, writes) = self.stage_carried_food(id, true)?;
        let tops = changed.then(|| (TopKey::Player(id), TopVal::Container(inventory.clone())));
        self.write_tops_with(tops.into_iter().collect(), writes)?;
        Ok(inventory)
    }

    // ---- players -------------------------------------------------------

    /// A player has joined: load their saved inventory, or start an empty one.
    pub fn player_joined(&mut self, id: i16, username: &str, slot: u8) {
        self.players.insert(
            id,
            PlayerSlot {
                username: username.to_owned(),
                slot,
            },
        );
        let key = TopKey::Player(id);
        self.tops.remove(&key);
        self.appliance_queue.remove(&key);
        if let Ok(TopVal::Container(data)) = self.load_top(&key) {
            Self::enqueue_carried_spoilage(
                &self.catalog,
                self.floor_food.removal_days(),
                &mut self.appliance_queue,
                &key,
                &data,
            );
        }
    }

    /// The player left. Their inventory was written with every change, so there
    /// is nothing to flush; the memory is dropped.
    pub fn player_left(&mut self, id: i16) {
        if let Some(top) = self.tops.remove(&TopKey::Player(id)) {
            self.forget_ids(&top);
        }
        self.players.remove(&id);
        self.appliance_queue.remove(&TopKey::Player(id));
    }

    /// A player's inventory as `ItemContainer.save` bytes, for `CreatePlayer`.
    pub fn player_inventory(&mut self, id: i16) -> Option<ItemContainerData> {
        match self.load_top(&TopKey::Player(id)).ok()? {
            TopVal::Container(data) => Some(data),
            TopVal::Square(_) => None,
        }
    }

    /// Top-level inventory in saved order, without cloning nested containers.
    pub fn loaded_player_items(&self, id: i16) -> &[ItemRecord] {
        match self.tops.get(&TopKey::Player(id)) {
            Some(TopVal::Container(root)) => &root.items,
            _ => &[],
        }
    }

    /// The capacity of a joined player's root ItemContainer.
    pub fn player_inventory_capacity(&self, id: i16) -> Option<i32> {
        let TopVal::Container(root) = self.tops.get(&TopKey::Player(id))? else {
            return None;
        };
        Some(root.capacity.min(100))
    }

    fn wet_records(&self, records: &[ItemRecord]) -> Vec<ItemRecord> {
        records.iter()
            .filter(|item| self.catalog.info(item.registry_id()).is_some_and(|info| info.script.wet))
            .cloned()
            .collect()
    }

    fn collect_carried_wet(
        &self, player: i16, container: ContainerId, items: &[ItemRecord], depth: usize,
        result: &mut Vec<(ContainerId, Vec<ItemRecord>)>,
    ) {
        let wet = self.wet_records(items);
        if !wet.is_empty() { result.push((container, wet)); }
        if depth >= 16 { return; }
        for item in items.iter().filter(|i| self.catalog.is_bag(i)) {
            if let Some(bag) = item.bag() {
                let child = ContainerId::InventoryContainer { player, world_item_id: item.id() };
                self.collect_carried_wet(player, child, &bag.contents.items, depth + 1, result);
            }
        }
    }

    pub fn carried_wet_containers(&self, player: i16) -> Vec<(ContainerId, Vec<ItemRecord>)> {
        let mut result = Vec::new();
        let Some(TopVal::Container(root)) = self.tops.get(&TopKey::Player(player)) else {
            return result;
        };
        self.collect_carried_wet(player, ContainerId::PlayerInventory { player }, &root.items, 0, &mut result);
        result
    }

    /// Stage a reward in the selected container, then the player's inventory,
    /// with the remainder placed on the player's square. The actual batch is
    /// committed by the caller alongside the gameplay state that earned it.
    pub fn plan_collection(
        &mut self,
        player: i16,
        selected: &ContainerId,
        floor: &ContainerId,
        items: Vec<ItemRecord>,
        carry_limit: Option<f32>,
        equipment: (impl Fn(i32) -> bool, f32),
        organized: Option<bool>,
    ) -> Result<Vec<ItemEdit>, Reject> {
        let root = ContainerId::PlayerInventory { player };
        let target_loc = self.resolve(selected)?;
        let root_loc = self.resolve(&root)?;
        let mut work = Work::default();
        self.stage(&mut work, &root_loc)?;
        self.stage(&mut work, &target_loc)?;
        let mut edits = Vec::with_capacity(items.len());
        for item in items {
            let weight = self.catalog.weight(&item);
            let target_room = if *selected == root {
                false
            } else {
                let mut capacity = work.capacity_of(&target_loc)?;
                if !matches!(selected, ContainerId::DeadBody { .. }) {
                    capacity = organized_capacity(capacity, organized);
                }
                let contents = work.items(&self.catalog, &target_loc)?;
                self.catalog.contents_weight(&contents) + weight <= capacity
            };
            let (container, location) = if target_room {
                (selected, &target_loc)
            } else {
                (&root, &root_loc)
            };
            work.put(false, self.world_hours(), &self.catalog, location, item.clone(), (0.0, 0.0, 0.0))?;
            let root_items = work.items(&self.catalog, &root_loc)?;
            let container = if carry_limit.is_some_and(|limit| {
                self.carry_weight(&root_items, &equipment.0, equipment.1) > limit
            }) {
                work.take(&self.catalog, location, item.id())?;
                floor
            } else {
                container
            };
            edits.push(ItemEdit {
                container: container.clone(),
                remove: None,
                insert: Some(item),
            });
        }
        Ok(edits)
    }

    /// Stock character encumbrance reads the committed top-level inventory. Neither bag
    /// discounts nor equipment state change the inventory transaction capacity rules.
    pub fn player_carry_weight(
        &self,
        id: i16,
        is_equipped: impl Fn(i32) -> bool,
        worn: f32,
    ) -> f32 {
        let Some(TopVal::Container(root)) = self.tops.get(&TopKey::Player(id)) else {
            return 0.0;
        };
        self.carry_weight(&root.items, is_equipped, worn)
    }

    /// In-hand crafting weighs the output after using the fluid, while the
    /// consumed solid ingredients are still in their containers.
    pub fn player_can_stow_craft_output(
        &mut self,
        actor: i16,
        fluid_edit: &ItemEdit,
        output: &ItemRecord,
        is_equipped: impl Fn(i32) -> bool,
        worn: f32,
    ) -> Result<bool, Reject> {
        Ok(self.player_craft_stow_plan(
            actor,
            std::slice::from_ref(fluid_edit),
            std::iter::once(output),
            is_equipped,
            worn,
        )?[0])
    }

    /// Weigh outputs in creation order, retaining the weight of earlier stowed outputs.
    pub fn player_craft_stow_plan<'a>(
        &mut self,
        actor: i16,
        pre_output_edits: &[ItemEdit],
        outputs: impl IntoIterator<Item = &'a ItemRecord>,
        is_equipped: impl Fn(i32) -> bool,
        worn: f32,
    ) -> Result<Vec<bool>, Reject> {
        let root = TopKey::Player(actor);
        let mut work = Work::default();
        work.tops.insert(root.clone(), self.load_top(&root)?);
        for edit in pre_output_edits.iter().filter(|edit| matches!(edit.container,
            ContainerId::PlayerInventory { player } | ContainerId::InventoryContainer { player, .. } if player == actor))
        {
            let loc = self.resolve(&edit.container)?;
            let old = edit.remove.ok_or(Reject::NotInSource)?;
            work.take(&self.catalog, &loc, old)?;
            if let Some(new) = edit.insert.clone() {
                work.put(false, self.world_hours(), &self.catalog, &loc, new, (0.5, 0.5, 0.0))?;
            }
        }
        let Some(TopVal::Container(mut root)) = work.tops.remove(&root) else {
            return Err(Reject::NoSuchContainer("player inventory".into()));
        };
        Ok(outputs
            .into_iter()
            .map(|output| {
                root.items.push(output.clone());
                let fits = self.carry_weight(&root.items, &is_equipped, worn)
                    <= root.capacity.min(100) as f32;
                if !fits {
                    root.items.pop();
                }
                fits
            })
            .collect())
    }

    pub fn carry_weight(
        &self,
        items: &[ItemRecord],
        is_equipped: impl Fn(i32) -> bool,
        worn: f32,
    ) -> f32 {
        items
            .iter()
            .map(|item| {
                self.catalog.carried_item_weight(
                    item,
                    is_equipped(item.id()),
                    item.attachment().is_some_and(|link| link.slot >= 0),
                    true,
                    worn,
                )
            })
            .sum()
    }

    pub fn worn_vision(&self, id: i16, is_worn: impl Fn(i32) -> bool) -> (f32, bool) {
        let Some(TopVal::Container(root)) = self.tops.get(&TopKey::Player(id)) else {
            return (1.0, false);
        };
        let mut vision = 1.0;
        let mut aid = false;
        for info in root.items.iter().filter(|item| is_worn(item.id()))
            .filter_map(|item| self.catalog.info(item.registry_id()))
        {
            if info.script.vision_modifier > 0.0 {
                vision *= info.script.vision_modifier;
            }
            aid |= info.script.visual_aid;
        }
        (vision, aid)
    }

    pub fn bag_speed_modifier(
        &self,
        player: i16,
        equipped_count: impl Fn(i32) -> u8,
        organized: Option<bool>,
    ) -> f32 {
        let Some(TopVal::Container(root)) = self.tops.get(&TopKey::Player(player)) else {
            return 0.0;
        };
        root.items
            .iter()
            .filter_map(|item| {
                let count = equipped_count(item.id());
                if count == 0 {
                    return None;
                }
                let info = self.catalog.info(item.registry_id())?;
                let modifier = info.script.run_speed_modifier - 1.0;
                if info.script.kind != "container" || modifier == 0.0 {
                    return None;
                }
                let bag = item.bag()?;
                let capacity = bag.contents.capacity as f32;
                let capacity = organized_capacity(capacity, organized);
                let own = self.catalog.saved_or_script_weight(info, item);
                let capacity = capacity.min((50.0 - own).trunc());
                let weight = self.catalog.contents_weight(&bag.contents.items)
                    + fluid_encumbrance(item, Some(&info.script));
                let fullness = if capacity > 0.0 { weight / capacity } else { 0.0 };
                Some(f32::from(count) * modifier * (1.0 + fullness / 2.0))
            })
            .sum()
    }

    pub fn worn_item_condition(&self, player: i16, item_id: i32) -> Option<u8> {
        let Some(TopVal::Container(root)) = self.tops.get(&TopKey::Player(player)) else {
            return None;
        };
        let item = root.items.iter().find(|item| item.id() == item_id)?;
        item.condition()
            .or_else(|| Some(self.catalog.info(item.registry_id())?.script.condition_max))
    }

    pub fn worn_discomfort(&self, id: i16, factor: f64, is_worn: impl Fn(i32) -> bool) -> f32 {
        let Some(TopVal::Container(root)) = self.tops.get(&TopKey::Player(id)) else {
            return 0.0;
        };
        root.items
            .iter()
            .filter(|item| is_worn(item.id()))
            .filter_map(|item| self.catalog.info(item.registry_id()))
            .filter_map(|info| {
                let modifier = info.script.discomfort_modifier;
                // IsoGameCharacter uses the scaled getter for clothes, but reads
                // the script field directly for worn inventory containers.
                match info.script.kind.as_str() {
                    "clothing" | "alarmclockclothing" => Some((f64::from(modifier) * factor) as f32),
                    "container" => Some(modifier),
                    _ => None,
                }
            })
            .sum::<f32>()
            .max(0.0)
    }

    pub fn player_profile_key(username: &str, slot: u8) -> Key {
        Key::Meta(format!("profile:{slot}:{username}"))
    }

    pub fn loaded_player_profile_key(&self, id: i16) -> Option<Key> {
        let player = self.players.get(&id)?;
        Some(Self::player_profile_key(&player.username, player.slot))
    }

    pub fn loaded_player_preferences_key(&self, id: i16) -> Option<Key> {
        let player = self.players.get(&id)?;
        Some(Key::Meta(format!("preferences:{}:{}", player.slot, player.username)))
    }

    /// A container holding the garments `worn` describes, each a real item, and the worn list
    /// naming them by their index in the container **as saved**; the third value counts the
    /// descriptions that could not be built. The caller stores the resulting player inventory.
    pub fn dress(
        &mut self,
        worn: &[WornItemDesc],
    ) -> (ItemContainerData, Vec<(String, i16)>, usize) {
        self.dress_with_items(worn, "")
    }

    fn dress_with_items(
        &mut self,
        worn: &[WornItemDesc],
        spawn_items: &str,
    ) -> (ItemContainerData, Vec<(String, i16)>, usize) {
        let mut inventory = ItemContainerData::new(PLAYER_INVENTORY_KIND, DEFAULT_CAPACITY);
        let mut minted: Vec<i32> = Vec::new();
        let mut wanted: Vec<(String, i32)> = Vec::new();
        let mut skipped = 0;
        for desc in worn {
            let full_type = format!("Base.{}", desc.item_type);
            let Some(registry) = self.catalog.lookup(&full_type) else {
                skipped += 1;
                continue;
            };
            let item_id = fresh_id(&mut self.id_rng, &self.known_ids, &minted, &inventory.items);
            minted.push(item_id);
            let record = match self.catalog.info(registry) {
                Some(info)
                    if info.script.kind == "clothing" && info.script.clothing_item.is_some() =>
                {
                    let visual = desc.visual(
                        &full_type,
                        info.script.clothing_item.as_deref().unwrap_or_default(),
                    );
                    ItemRecord::fresh_clothing_visual(
                        registry,
                        item_id,
                        &visual,
                        &nec_proto::classes::ClothingTail::default(),
                    )
                }
                _ => self
                    .catalog
                    .build(registry, item_id, self.seed)
                    .unwrap_or_else(|| ItemRecord::fresh(registry, item_id)),
            };
            inventory.items.push(record);
            wanted.push((desc.location.clone(), item_id));
        }
        // SpawnItems.OnNewGame grants one item per entry. Include them
        // before computing worn indexes in the compressed save order.
        for name in spawn_items.split(',').map(str::trim).filter(|s| !s.is_empty()) {
            let Some(registry) = self.catalog.lookup(name) else {
                skipped += 1;
                continue;
            };
            let id = fresh_id(&mut self.id_rng, &self.known_ids, &minted, &inventory.items);
            if let Some(item) = self.catalog.build(registry, id, self.seed) {
                inventory.items.push(item);
            } else {
                skipped += 1;
            }
        }
        let order: Vec<i32> = nec_proto::item::saved_order(&inventory.items)
            .iter()
            .map(|record| record.id())
            .collect();
        let worn: Vec<(String, i16)> = wanted
            .into_iter()
            .filter_map(|(location, item_id)| {
                order
                    .iter()
                    .position(|id| *id == item_id)
                    .map(|at| (location, at as i16))
            })
            .collect();
        (inventory, worn, skipped)
    }

    /// Build the corpse container from the zombie's seeded outfit. Bags retain both
    /// their own container and the visual selected by the outfit.
    pub fn dress_outfit(
        &mut self,
        garments: Vec<crate::outfit_items::OutfitGarment>,
        attachments: Vec<crate::outfit_items::OutfitAttachment>,
    ) -> nec_proto::lifecycle::CorpseInventory {
        let mut inventory = ItemContainerData::new(PLAYER_INVENTORY_KIND, DEFAULT_CAPACITY);
        let mut wanted = Vec::<(String, ItemRecord)>::new();
        let mut minted = Vec::new();
        for garment in garments {
            let Some(info) = self.catalog.by_clothing_item(&garment.stem) else {
                continue;
            };
            let script = &info.script;
            let Some(location) = script
                .body_location
                .as_ref()
                .or(script.can_be_equipped.as_ref())
            else {
                continue;
            };
            let Some(registry_id) = self.catalog.lookup(&info.full_type) else {
                continue;
            };
            let id = fresh_id(&mut self.id_rng, &self.known_ids, &minted, &inventory.items);
            minted.push(id);
            let Some(mut item) = self.catalog.build(registry_id, id, self.seed) else {
                continue;
            };
            let mut visual = garment.visual.clone();
            visual.full_type.clone_from(&info.full_type);
            if item.set_visual(&visual).is_none() {
                continue;
            }
            // WornItems.addItemsToItemContainer converts each visual hole to
            // three points of condition loss when creating a corpse inventory.
            let holes = visual.arrays[2].iter().filter(|&&v| v != 0).count() as u8;
            if holes > 0 {
                item.set_condition(script.condition_max.saturating_sub(holes.saturating_mul(3)));
            }
            if script.kind == "clothing" {
                let mut tail = item.clothing().unwrap_or_default();
                tail.blood_level = garment.stain(0, &self.catalog);
                tail.dirtyness = garment.stain(1, &self.catalog);
                item.set_clothing_tail(&tail);
            }
            // When two visuals use the same slot, the later one replaces the earlier one.
            wanted.retain(|(other, _)| other != location);
            wanted.push((location.clone(), item));
        }
        let mut locations = HashMap::new();
        for (location, item) in wanted {
            locations.insert(item.id(), location);
            inventory.items.push(item);
        }
        let mut attachment_slots = HashMap::new();
        for attachment in attachments {
            let Some(registry) = self.catalog.lookup(&attachment.full_type) else {
                continue;
            };
            let id = fresh_id(&mut self.id_rng, &self.known_ids, &minted, &inventory.items);
            let Some(mut item) = self.catalog.build(registry, id, self.seed) else {
                continue;
            };
            if item.set_condition(attachment.condition).is_none() {
                continue;
            }
            attachment_slots.insert(id, attachment.location);
            inventory.items.push(item);
        }
        let mut worn = Vec::new();
        let mut attached = Vec::new();
        for (index, item) in nec_proto::item::saved_order(&inventory.items)
            .into_iter()
            .enumerate()
        {
            let Ok(index) = i16::try_from(index) else {
                break;
            };
            if let Some(location) = locations.remove(&item.id()) {
                worn.push((location, index));
            }
            if let Some(location) = attachment_slots.remove(&item.id()) {
                attached.push((location, index));
            }
        }
        nec_proto::lifecycle::CorpseInventory {
            container: inventory,
            worn,
            attached,
        }
    }

    pub fn mint_building_key(
        &mut self,
        lock: i32,
        ring: bool,
        name: Option<&str>,
    ) -> Option<ItemRecord> {
        let registry = self.catalog.lookup("Base.Key1")?;
        let id = self.allocate_container_id();
        let tail = nec_proto::tails::KeyTail {
            key_id: lock,
            number_of_key: 0,
        };
        let key = match name {
            Some(name) => ItemRecord::fresh_named_key(registry, id, tail, name),
            None => ItemRecord::fresh_key(registry, id, tail),
        };
        if !ring {
            return Some(key);
        }
        let registry = self.catalog.lookup("Base.KeyRing")?;
        let id = self.allocate_container_id();
        let ring = self.catalog.build(registry, id, self.seed)?;
        let mut tail = ring.bag()?;
        tail.container_id = self.allocate_container_id();
        tail.contents.items.push(key);
        ring.with_bag(&tail)
    }

    pub fn has_building_key(&mut self, player: i16, lock: i32) -> bool {
        if lock == -1 {
            return false;
        }
        let Ok(inventory) = self.items_in(&ContainerId::PlayerInventory { player }) else {
            return false;
        };
        let Some(key) = self.catalog.lookup("Base.Key1") else {
            return false;
        };
        let mut pending = inventory;
        while let Some(item) = pending.pop() {
            if item.registry_id() == key && item.key().is_some_and(|tail| tail.key_id == lock) {
                return true;
            }
            if self.catalog.is_bag(&item) {
                if let Some(tail) = item.bag() {
                    pending.extend(tail.contents.items);
                }
            }
        }
        false
    }

    pub fn next_corpse_id(&self) -> Option<i16> {
        let last = match self.store.meta(CORPSE_ID_KEY) {
            Some(bytes) => u16::from_be_bytes(bytes.try_into().ok()?),
            None => 0,
        };
        let next = last.checked_add(1)?;
        (next != u16::MAX).then_some(next as i16) // -1 represents an unset short ID
    }

    pub fn corpse_storage_fits(
        &mut self,
        container: &ContainerId,
        organized: Option<bool>,
        vehicle_seat: bool,
    ) -> Result<bool, Reject> {
        let loc = self.resolve(container)?;
        let Loc::Container { top, path } = &loc else {
            return Ok(false);
        };
        if !matches!(container, ContainerId::ObjectContainer { .. } | ContainerId::Vehicle { .. })
            || !path.is_empty()
        {
            return Ok(false);
        }
        let mut work = Work::default();
        self.stage(&mut work, &loc)?;
        let TopVal::Container(contents) = work.top(top)? else {
            return Ok(false);
        };
        let allowed = [
            "bin", "cardboardbox", "crate", "militarycrate", "clothingdryer",
            "clothingdryerbasic", "clothingwasher", "coffin", "doghouse", "dumpster",
            "fireplace", "fridge", "freezer", "locker", "militarylocker", "postbox",
            "shelter", "tent", "wardrobe",
        ];
        let weight = self.catalog.contents_weight(&contents.items);
        if vehicle_seat {
            let contains_body = contents.items.iter().any(|item| {
                self.catalog.info(item.registry_id()).is_some_and(|info| {
                    matches!(info.full_type.as_str(), "Base.CorpseMale" | "Base.CorpseFemale")
                })
            });
            return Ok(!contains_body && weight <= 5.0);
        }
        let allowed = matches!(container, ContainerId::Vehicle { .. })
            || allowed.iter().any(|kind| contents.kind.eq_ignore_ascii_case(kind));
        Ok(allowed && organized_capacity(work.capacity_of(&loc)?, organized) - weight >= 20.0)
    }

    /// Reserve the same object ID that is encoded in the stored corpse item.
    pub fn commit_stored_corpse(
        &mut self,
        id: i16,
        edit: &ItemEdit,
        mut batch: Vec<StoreWrite>,
    ) -> Result<(), Reject> {
        if self.next_corpse_id() != Some(id) {
            return Err(Reject::DuplicateId);
        }
        batch.push(StoreWrite::put(
            Key::Meta(CORPSE_ID_KEY.to_owned()),
            id.to_be_bytes().to_vec(),
        ));
        self.apply_item_edits(std::slice::from_ref(edit), batch)
    }

    /// Commit the body and, for a player, move ownership of their items in the
    /// same transaction. Both the loot slot and the wire ID survive a restart.
    pub fn add_corpse(
        &mut self,
        square: CorpseSquare,
        body: &DeadBody<'_>,
        player: Option<i16>,
    ) -> Result<(), Reject> {
        self.add_corpse_with(square, body, player, Vec::new())
    }

    pub fn add_corpse_with(
        &mut self,
        square: CorpseSquare,
        body: &DeadBody<'_>,
        player: Option<i16>,
        batch: Vec<StoreWrite>,
    ) -> Result<(), Reject> {
        self.add_corpse_with_edits(square, body, player, batch, &[])
    }

    /// Store the source inventory change and the corpse holding that same item together.
    pub fn add_corpse_with_edits(
        &mut self,
        square: CorpseSquare,
        body: &DeadBody<'_>,
        player: Option<i16>,
        mut batch: Vec<StoreWrite>,
        edits: &[ItemEdit],
    ) -> Result<(), Reject> {
        batch.extend(Self::corpse_records(square, body));
        if let Some(id) = player {
            batch.extend(self.character_death_writes(id)?);
        }
        if edits.is_empty() {
            self.commit_inventory(batch)?;
        } else {
            self.commit_item_edits(edits, batch)?;
        }
        self.remember_ids(&TopVal::Container(body.inventory.clone()));
        if let Some(id) = player {
            self.tops.remove(&TopKey::Player(id));
        }
        Ok(())
    }

    fn corpse_records(square: CorpseSquare, body: &DeadBody<'_>) -> [StoreWrite; 3] {
        [
            StoreWrite::put(Key::CorpseAppearance(square), body.encode_appearance()),
            StoreWrite::put(Key::CorpseInventory(square), body.inventory.encode()),
            StoreWrite::put(Key::Meta(CORPSE_ID_KEY.to_owned()), body.object_id.0.to_be_bytes().to_vec()),
        ]
    }

    /// Only for an ordinary death without player edits. Install IDs after
    /// the receipt succeeds, before another action can allocate an item.
    pub fn queue_zombie_corpse(
        &mut self, square: CorpseSquare, body: &DeadBody<'_>, mut batch: Vec<StoreWrite>,
    ) -> Result<Option<nec_persist::CommitResult>, Reject> {
        batch.extend(Self::corpse_records(square, body));
        batch.push(self.allocator_write());
        self.store.queue_refresh(batch).map_err(|e| Reject::Storage(e.to_string()))
    }

    pub fn install_committed_corpse(&mut self, inventory: ItemContainerData) {
        self.remember_ids(&TopVal::Container(inventory));
    }

    pub fn add_encoded_corpse(
        &mut self,
        square: CorpseSquare,
        appearance: Vec<u8>,
        id: i16,
        inventory: &ItemContainerData,
        batch: Vec<StoreWrite>,
    ) -> Result<(), Reject> {
        self.add_encoded_corpse_with_edits(square, appearance, id, inventory, batch, &[])
    }

    /// Restore a carried animal body and remove its inventory representation
    /// in one commit, preserving IDs allocated since the body was picked up.
    pub fn add_encoded_corpse_with_edits(
        &mut self,
        square: CorpseSquare,
        appearance: Vec<u8>,
        id: i16,
        inventory: &ItemContainerData,
        mut batch: Vec<StoreWrite>,
        edits: &[ItemEdit],
    ) -> Result<(), Reject> {
        let last = self
            .store
            .meta(CORPSE_ID_KEY)
            .and_then(|bytes| bytes.try_into().ok())
            .map(u16::from_be_bytes)
            .unwrap_or(0);
        let cursor = last.max(id as u16);
        batch.extend([
            StoreWrite::put(Key::CorpseAppearance(square), appearance),
            StoreWrite::put(Key::CorpseInventory(square), inventory.encode()),
            StoreWrite::put(
                Key::Meta(CORPSE_ID_KEY.to_owned()),
                cursor.to_be_bytes().to_vec(),
            ),
        ]);
        if edits.is_empty() {
            self.commit_inventory(batch)?;
        } else {
            self.commit_item_edits(edits, batch)?;
        }
        self.remember_ids(&TopVal::Container(inventory.clone()));
        Ok(())
    }

    /// Return a detached human corpse to the ground in the same commit
    /// that removes the record tracking its temporary state.
    pub fn restore_human_corpse(
        &mut self,
        position: [f32; 3],
        appearance: Vec<u8>,
        inventory: &ItemContainerData,
        batch: Vec<StoreWrite>,
    ) -> Result<((i16, u8), Vec<u8>), Reject> {
        let [x, y, z] = position.map(|coordinate| coordinate.floor() as i32);
        if !position.iter().all(|coordinate| coordinate.is_finite()) || !(-32..=31).contains(&z) {
            return Err(Reject::Unsupported("invalid corpse destination"));
        }
        let index = i16::try_from(self.corpses_on(x, y, z))
            .map_err(|_| Reject::Unsupported("too many corpses"))?;
        let id = self
            .next_corpse_id()
            .ok_or(Reject::Unsupported("no corpse ID available"))?;
        let appearance = DeadBody::relocate_saved_human(appearance, position, id)
            .map_err(|_| Reject::Unsupported("invalid saved human corpse"))?;
        let encoded = DeadBody::encode_saved(&appearance, inventory)
            .map_err(|_| Reject::Unsupported("invalid saved corpse inventory links"))?;
        self.add_encoded_corpse(CorpseSquare { x, y, z, index }, appearance, id, inventory, batch)?;
        Ok(((id, nec_proto::lifecycle::DEAD_BODY_TYPE), encoded))
    }

    pub fn corpse_at(
        &self,
        x: i32,
        y: i32,
        z: i32,
        id: (i16, u8),
    ) -> Option<(
        CorpseSquare,
        ItemContainerData,
        nec_proto::lifecycle::CorpseLinks<i32>,
    )> {
        let corpse = self
            .store
            .corpses_in_chunk(x.div_euclid(8), y.div_euclid(8))
            .into_iter()
            .find(|record| {
                (record.square.x, record.square.y, record.square.z) == (x, y, z)
                    && DeadBody::saved_id(&record.appearance) == Ok(id)
            })?;
        let mut inventory = decode_corpse_inventory(&corpse.inventory).ok()?;
        for item in &mut inventory.items {
            self.catalog.normalize_saved_item(item, 32);
        }
        let links = DeadBody::saved_links(&corpse.appearance).ok()?;
        Some((corpse.square, inventory, links))
    }

    pub fn retire_corpse(
        &mut self,
        square: CorpseSquare,
        batch: Vec<StoreWrite>,
    ) -> Result<(), Reject> {
        self.retire_corpse_with_edits(square, &[], batch)
    }

    pub fn retire_corpse_with_edits(
        &mut self,
        square: CorpseSquare,
        edits: &[ItemEdit],
        mut batch: Vec<StoreWrite>,
    ) -> Result<(), Reject> {
        let records = self
            .store
            .corpses_in_chunk(square.x.div_euclid(8), square.y.div_euclid(8));
        let mut records: Vec<_> = records
            .into_iter()
            .filter(|record| {
                let key = record.square;
                (key.x, key.y, key.z) == (square.x, square.y, square.z) && key.index >= square.index
            })
            .collect();
        records.sort_unstable_by_key(|record| record.square.index);
        if records.first().is_none_or(|record| record.square != square) {
            return Err(Reject::NoSuchContainer("no such body".into()));
        }
        for record in &records {
            batch.push(StoreWrite::delete(Key::CorpseInventory(record.square)));
            batch.push(StoreWrite::delete(Key::CorpseAppearance(record.square)));
        }
        for record in records.iter().skip(1) {
            let key = CorpseSquare {
                index: record.square.index - 1,
                ..record.square
            };
            batch.push(StoreWrite::put(
                Key::CorpseAppearance(key),
                record.appearance.clone(),
            ));
            batch.push(StoreWrite::put(
                Key::CorpseInventory(key),
                record.inventory.clone(),
            ));
        }
        self.apply_item_edits(edits, batch)?;
        for record in records {
            self.tops.remove(&TopKey::Corpse(record.square));
        }
        Ok(())
    }

    pub fn reserve_item_ids(&mut self, inventory: &ItemContainerData) {
        self.remember_ids(&TopVal::Container(inventory.clone()));
    }

    pub fn allocate_container_id(&mut self) -> i32 {
        let id = fresh_id(&mut self.id_rng, &self.known_ids, &[], &[]);
        self.known_ids.insert(id);
        id
    }

    /// RandomizedBuildingBase.addRandomRangedWeapon uses the installed
    /// WeaponUpgrades table only for the additional inventory entries.
    pub fn story_upgrades(&mut self, item: ItemRecord, seed: u64) -> ItemRecord {
        self.loot.add_upgrades(&self.catalog, item, seed, true, || {
            let id = fresh_id(&mut self.id_rng, &self.known_ids, &[], &[]);
            self.known_ids.insert(id);
            id
        })
    }

    /// How many bodies lie on a square.
    pub fn corpses_on(&self, x: i32, y: i32, z: i32) -> usize {
        self.store.corpse_count(x, y, z)
    }

    pub fn corpses_in_chunk(&self, wx: i32, wy: i32) -> Vec<nec_proto::chunk::SquareCorpses> {
        let mut squares: BTreeMap<_, Vec<_>> = BTreeMap::new();
        for record in self.store.corpses_in_chunk(wx, wy) {
            let square = record.square;
            let decoded = decode_corpse_inventory(&record.inventory).and_then(|mut inventory| {
                for item in &mut inventory.items {
                    self.catalog.normalize_saved_item(item, 32);
                }
                let appearance =
                    DeadBody::resolve_saved_zombie_hair(&record.appearance, |female, model| {
                        self.hair_models.saved_replacement(female, model)
                    });
                DeadBody::encode_saved(&appearance, &inventory)
            });
            let bodies = squares
                .entry((
                    square.x.rem_euclid(8) as u8,
                    square.y.rem_euclid(8) as u8,
                    square.z,
                ))
                .or_default();
            match decoded {
                Ok(body) if square.index as usize == bodies.len() => bodies.push(body),
                _ => {
                    // Never shift another corpse into the broken record's loot slot.
                    eprintln!("could not load corpse at {square:?}");
                }
            }
        }
        squares.into_iter().collect()
    }

    /// A character is being created for player `id`: the inventory and worn list the
    /// `CreatePlayer` reply carries (`M5-ZOMBIES.md` 6d, defect 2).
    ///
    /// A living character already on file (its worn list is kept beside its inventory)
    /// comes back as it was. Otherwise this is a **new character**: its inventory is
    /// built from the request's `WornItems` descriptions, each garment a real item of
    /// the inventory, and the worn list names them by their index in the inventory **as
    /// saved**. An index with no item is dropped silently by the client, so a
    /// description the server cannot build is skipped and counted in the result.
    pub fn start_character(
        &mut self,
        id: i16,
        worn: &[WornItemDesc],
    ) -> Result<CharacterStart, Reject> {
        self.start_character_with_items(id, worn, "")
    }

    pub fn start_character_with_items(
        &mut self,
        id: i16,
        worn: &[WornItemDesc],
        spawn_items: &str,
    ) -> Result<CharacterStart, Reject> {
        self.start_character_with_grants(id, worn, spawn_items, None)
    }

    pub fn start_character_with_grants(
        &mut self,
        id: i16,
        worn: &[WornItemDesc],
        spawn_items: &str,
        grants: Option<CharacterGrants<'_>>,
    ) -> Result<CharacterStart, Reject> {
        let key = self.player_inventory_key(id)?;
        if self.store.get(&key).is_some() {
            let inventory = self.refresh_carried_food(id)?;
            return Ok(CharacterStart {
                inventory,
                worn: self.saved_worn(id).unwrap_or_default(),
                returning: true,
                skipped: 0,
            });
        }
        let (mut inventory, mut worn, skipped) = self.dress_with_items(worn, spawn_items);
        let mut writes = Vec::new();
        if let Some(grants) = grants {
            self.grant_new_character(&mut inventory, &mut worn, grants, &mut writes)?;
        }
        let worn_name = self.worn_key(id).expect("player slot exists");
        writes.extend([
            StoreWrite::put(key, inventory.encode()),
            Self::worn_write(worn_name, &worn),
        ]);
        self.commit_inventory(writes)?;
        let top = TopVal::Container(inventory.clone());
        self.remember_ids(&top);
        self.tops.insert(TopKey::Player(id), top);
        Ok(CharacterStart {
            inventory,
            worn,
            returning: false,
            skipped,
        })
    }

    fn character_death_writes(&self, id: i16) -> Result<[StoreWrite; 4], Reject> {
        Ok([
            StoreWrite::delete(self.player_inventory_key(id)?),
            StoreWrite::delete(Key::Meta(self.worn_key(id).expect("player slot exists"))),
            StoreWrite::delete(
                self.loaded_player_profile_key(id)
                    .expect("player slot exists"),
            ),
            StoreWrite::delete(
                self.loaded_player_preferences_key(id)
                    .expect("player slot exists"),
            ),
        ])
    }

    #[cfg(test)]
    pub fn end_character(&mut self, id: i16) {
        self.store
            .commit(&self.character_death_writes(id).unwrap())
            .unwrap();
        self.tops.remove(&TopKey::Player(id));
    }

    /// The worn garments of player `id` as the bite model reads them (`M5-ZOMBIES.md` 6c2):
    /// each worn item's `BloodLocation` types expanded to the parts they cover, with its
    /// scratch and bite defence and neck modifier. An item that is not clothing, or whose
    /// index names nothing, is left out.
    pub fn garments(
        &mut self,
        id: i16,
        worn: &[(String, i16)],
    ) -> Vec<crate::body_damage::Garment> {
        let Some(inventory) = self.player_inventory(id) else {
            return Vec::new();
        };
        let order = nec_proto::item::saved_order(&inventory.items);
        worn.iter()
            .filter_map(|(_, index)| {
                let record = order.get(usize::try_from(*index).ok()?)?;
                let info = self.catalog.info(record.registry_id())?;
                let script = &info.script;
                let mut parts: Vec<crate::body_damage::Part> = Vec::new();
                for kind in &script.blood_location {
                    for part in crate::body_damage::coverage(kind) {
                        if !parts.contains(&part) {
                            parts.push(part);
                        }
                    }
                }
                Some(crate::body_damage::Garment {
                    parts,
                    scratch_defense: script.scratch_defense,
                    bullet_defense: script.bullet_defense,
                    bite_defense: script.bite_defense,
                    neck_protection: script.neck_protection,
                    holes: record.visual().map_or_else(Vec::new, |visual| {
                        crate::body_damage::Part::ALL
                            .iter()
                            .copied()
                            .filter(|part| {
                                visual.arrays[2]
                                    .get(*part as usize)
                                    .is_some_and(|&hole| hole != 0)
                            })
                            .collect()
                    }),
                })
            })
            .collect()
    }

    fn worn_key(&self, id: i16) -> Option<String> {
        let slot = self.players.get(&id)?;
        Some(format!("worn:{}:{}", slot.username, slot.slot))
    }

    fn player_inventory_key(&self, id: i16) -> Result<Key, Reject> {
        let slot = self
            .players
            .get(&id)
            .ok_or_else(|| Reject::NoSuchContainer(format!("no player {id}")))?;
        Ok(Key::PlayerInventory {
            username: slot.username.clone(),
            slot: slot.slot,
        })
    }

    fn saved_worn(&self, id: i16) -> Option<Vec<(String, i16)>> {
        let bytes = self.store.meta(&self.worn_key(id)?)?;
        Self::decode_worn(&bytes)
    }

    pub fn stored_worn(&self, username: &str, slot: u8) -> Option<Vec<(String, i16)>> {
        let bytes = self.store.meta(&format!("worn:{username}:{slot}"))?;
        Self::decode_worn(&bytes)
    }

    fn decode_worn(bytes: &[u8]) -> Option<Vec<(String, i16)>> {
        let count = i16::from_be_bytes(bytes.get(..2)?.try_into().ok()?);
        if count < 0 {
            return None;
        }
        let mut at = 2;
        let mut out = Vec::new();
        for _ in 0..count {
            let len = i16::from_be_bytes(bytes.get(at..at + 2)?.try_into().ok()?) as usize;
            let text = String::from_utf8(bytes.get(at + 2..at + 2 + len)?.to_vec()).ok()?;
            at += 2 + len;
            let index = i16::from_be_bytes(bytes.get(at..at + 2)?.try_into().ok()?);
            at += 2;
            out.push((text, index));
        }
        Some(out)
    }

    fn worn_write(name: String, worn: &[(String, i16)]) -> StoreWrite {
        let mut bytes = (worn.len() as i16).to_be_bytes().to_vec();
        for (location, index) in worn {
            bytes.extend((location.len() as i16).to_be_bytes());
            bytes.extend(location.as_bytes());
            bytes.extend(index.to_be_bytes());
        }
        StoreWrite::put(Key::Meta(name), bytes)
    }

    pub fn save_worn(&mut self, id: i16, worn: &[(String, i16)]) -> Result<(), Reject> {
        let name = self
            .worn_key(id)
            .ok_or_else(|| Reject::NoSuchContainer(format!("no player {id}")))?;
        self.store
            .commit(&[Self::worn_write(name, worn)])
            .map_err(|error| Reject::Storage(error.to_string()))
    }

    /// Commit the prepared owned clothes, worn links and health profile together.
    pub fn set_player_wear(
        &mut self,
        id: i16,
        data: ItemContainerData,
        worn: &[(String, i16)],
        mut records: Vec<StoreWrite>,
    ) -> Result<(), Reject> {
        let name = self
            .worn_key(id)
            .ok_or_else(|| Reject::NoSuchContainer(format!("no player {id}")))?;
        records.push(Self::worn_write(name, worn));
        self.write_tops_with(vec![(TopKey::Player(id), TopVal::Container(data))], records)
    }

    /// Stage a stain-only update. The caller supplies the complete worn
    /// indices for this serialized inventory, superseding automatic reindexing.
    /// Install the staged top only after the ordered writer acknowledges it.
    pub fn queue_wear_refresh(
        &mut self,
        id: i16,
        data: &ItemContainerData,
        worn: &[(String, i16)],
    ) -> Result<Option<nec_persist::CommitResult>, Reject> {
        let key = self.player_inventory_key(id)?;
        let name = self.worn_key(id).expect("player slot exists");
        let batch = vec![
            self.container_write(&TopKey::Player(id), key, data),
            Self::worn_write(name, worn),
            self.allocator_write(),
        ];
        self.store.queue_refresh(batch).map_err(|e| Reject::Storage(e.to_string()))
    }

    pub fn install_committed_wear(&mut self, id: i16, data: ItemContainerData) {
        self.install_tops(vec![(TopKey::Player(id), TopVal::Container(data))]);
    }

    /// Worn indices refer to the serialized inventory order. Keep the same items
    /// worn after a transfer changes that order, and clear items that have left.
    fn reindex_saved_worn(
        &mut self,
        id: i16,
        items: &[ItemRecord],
    ) -> Result<Option<StoreWrite>, Reject> {
        let Some(worn) = self.saved_worn(id).filter(|worn| !worn.is_empty()) else {
            return Ok(None);
        };
        let previous = self
            .player_inventory(id)
            .ok_or_else(|| Reject::Storage("unreadable inventory".into()))?;
        let previous = nec_proto::item::saved_order(&previous.items);
        let current = nec_proto::item::saved_order(items);
        let reindexed: Vec<_> = worn
            .iter()
            .filter_map(|(location, index)| {
                let before = previous.get(usize::try_from(*index).ok()?)?;
                let index = current.iter().position(|item| {
                    item.id() == before.id()
                        && !(before.condition() != Some(0)
                            && item.condition() == Some(0)
                            && self.catalog.info(item.registry_id())
                                .is_some_and(|info| info.script.remove_on_broken))
                })?;
                Some((location.clone(), i16::try_from(index).ok()?))
            })
            .collect();
        Ok((reindexed != worn)
            .then(|| Self::worn_write(self.worn_key(id).expect("player slot exists"), &reindexed)))
    }

    /// Replace a player's inventory wholesale (a new character, an admin).
    pub fn set_player_inventory(&mut self, id: i16, data: ItemContainerData) -> Result<(), Reject> {
        let key = TopKey::Player(id);
        self.write_tops(vec![(key, TopVal::Container(data))])
    }

    // ---- reading -------------------------------------------------------

    /// What is in a container right now, for tests and for the server's replies.
    pub fn items_in(&mut self, id: &ContainerId) -> Result<Vec<ItemRecord>, Reject> {
        let loc = self.resolve(id)?;
        self.list(&loc)
    }

    pub fn item_infection_power(&self, item_id: i32) -> Option<f32> {
        self.item_infection_power.get(&item_id).copied()
    }

    pub fn set_item_infection_power(&mut self, item_id: i32, power: Option<f32>) {
        if let Some(power) = power {
            self.item_infection_power.insert(item_id, power);
        } else {
            self.item_infection_power.remove(&item_id);
        }
    }

    pub fn item_runtime_weight(&self, item_id: i32) -> Option<f32> {
        self.item_runtime_weight.get(&item_id).copied()
    }

    pub fn set_item_runtime_weight(&mut self, item_id: i32, weight: f32) {
        self.item_runtime_weight.insert(item_id, weight);
    }

    /// The containers of the object at `(x, y, z, object)` in index order, as
    /// `ObjectChange` `CONTAINERS` sends them.
    pub fn object_containers(
        &mut self,
        x: i32,
        y: i32,
        z: i32,
        object: i16,
    ) -> Result<Vec<ItemContainerData>, Reject> {
        let keys = if let Some(built) = self.built_at(x, y, z, object) {
            if built.container.is_none() {
                return Err(Reject::NoSuchContainer("constructed object container".into()));
            }
            vec![TopKey::Built {
                durable: built.durable,
            }]
        } else {
            (0..self.container_specs(x, y, z, object)?.len())
                .map(|container| TopKey::Object {
                    x,
                    y,
                    z,
                    object,
                    container: container as i16,
                })
                .collect()
        };
        let mut rows = keys
            .into_iter()
            .map(|key| self.load_top(&key).map(|data| (key, data)))
            .collect::<Result<Vec<_>, _>>()?;
        let (changed, writes) = self.stage_static_food_snapshot(&mut rows)?;
        self.write_tops_with(changed, writes)?;
        Ok(rows
            .into_iter()
            .filter_map(|(_, value)| match value {
                TopVal::Container(data) => Some(data),
                TopVal::Square(_) => None,
            })
            .collect())
    }

    fn stage_static_food_snapshot(
        &self,
        rows: &mut [(TopKey, TopVal)],
    ) -> Result<(Vec<(TopKey, TopVal)>, Vec<StoreWrite>), Reject> {
        let Some(clock) = self.food_clock else {
            return Ok((Vec::new(), Vec::new()));
        };
        let mut aging = food_aging::Batch::new(clock, &self.catalog, self.store.as_ref());
        let mut changed = Vec::new();
        for (key, data) in rows {
            let location = self.top_food_storage(key);
            if location.at(0).is_some()
                && data.age_food(
                    &mut aging,
                    &mut |_, depth| Some(location.source_at(depth)),
                    location,
                    &mut |_| {},
                )?
            {
                changed.push((key.clone(), data.clone()));
            }
        }
        Ok((changed, aging.writes()))
    }

    /// ClientCommands.object.clearContainerExplore follows separate, authorized
    /// item removals. Never delete or duplicate items if a removal failed.
    pub fn clear_container_explore(&mut self, id: &ContainerId) -> Result<bool, Reject> {
        let ContainerId::ObjectContainer { x, y, z, .. } = *id else { return Ok(false) };
        let Loc::Container { top, .. } = self.resolve(id)? else { return Ok(false) };
        let TopVal::Container(mut data) = self.load_top(&top)? else { return Ok(false) };
        if !data.explored || !data.items.is_empty() {
            return Ok(false);
        }
        data.explored = false;
        self.write_tops(vec![(top.clone(), TopVal::Container(data))])?;
        self.refill_pending.insert(top);
        if let Some(room) = self.world.authored_map().and_then(|m| m.room_id_at(x, y, i32::from(z))) {
            self.room_rolls.remove(&room);
        }
        Ok(true)
    }

    pub fn is_explored(&mut self, id: &ContainerId) -> Result<bool, Reject> {
        match self.resolve(id)? {
            Loc::Container { top, path } if path.is_empty() => match self.load_top(&top)? {
                TopVal::Container(data) => Ok(data.explored),
                TopVal::Square(_) => Ok(true),
            },
            _ => Ok(true),
        }
    }

    /// IsoGridSquare.load tests the full script name and the part before
    /// the first underscore independently. Only the full-name branch has
    /// the positive-hours guard in 42.23. Never infer an age for old saves.
    pub fn expire_world_items(
        &mut self,
        wx: i32,
        wy: i32,
        sandbox: &crate::population::Sandbox,
    ) -> Result<(), Reject> {
        let squares = self.store.floor_squares(wx, wy);
        if squares.is_empty() {
            return Ok(());
        }
        let names: String = sandbox.world_item_removal_list.chars()
            .filter(|c| !c.is_ascii_whitespace()).collect();
        let list: HashSet<_> = names.split(',').collect();
        let selected = |name: &str| list.contains(name) != sandbox.item_removal_list_blacklist_toggle;
        let hours = sandbox.hours_for_world_item_removal;
        let now = self.world_hours();
        let mut changed = Vec::new();
        for (x, y, z, _) in squares {
            let key = TopKey::Square { x, y, z };
            let TopVal::Square(mut floor) = self.load_top(&key)? else { unreachable!() };
            let count = floor.len();
            floor.retain(|item| {
                let Some(dropped) = item.drop_time else { return true };
                if item.ignore_remove_sandbox || !(now > dropped + hours) {
                    return true;
                }
                let Some(info) = self.catalog.info(item.record.registry_id()) else { return true };
                let name = info.full_type.as_str();
                let prefix = name.split_once('_').map_or(name, |(prefix, _)| prefix);
                !((hours > 0.0 && selected(name)) || selected(prefix))
            });
            if floor.len() != count {
                changed.push((key, TopVal::Square(floor)));
            }
        }
        if !changed.is_empty() {
            self.write_tops(changed)?;
        }
        Ok(())
    }

    /// The items lying on the ground in chunk `(wx, wy)`, per square, for the chunk
    /// blob. Read from the store, which is current (every change is written
    /// through before it is visible).
    pub fn floor_items_in_chunk(&self, wx: i32, wy: i32) -> Vec<SquareFloor> {
        let mut out = Vec::new();
        for (x, y, z, bytes) in self.store.floor_squares(wx, wy) {
            if let Some(mut items) = decode_floor(&bytes) {
                if !items.is_empty() {
                    for item in &mut items {
                        self.catalog.normalize_saved_item(&mut item.record, 32);
                        self.catalog.materialize_ground_fluid(&mut item.record);
                    }
                    out.push(((x.rem_euclid(8) as u8, y.rem_euclid(8) as u8, z), items));
                }
            }
        }
        out
    }

    /// A new item of this registry type with the given id, as the loot roll
    /// would build it, or `None` if the server cannot build that type.
    pub fn item_visual(&self, item: &ItemRecord) -> Option<nec_proto::classes::ItemVisual> {
        item.visual().or_else(|| {
            let info = self.catalog.info(item.registry_id())?;
            self.catalog.initialized_visual(info, item.id(), self.seed)
        })
    }

    pub fn build_item(&self, registry_id: i16, id: i32) -> Option<ItemRecord> {
        self.catalog.build(registry_id, id, self.seed)
    }

    pub fn story_item_allowed(&self, sandbox: &crate::population::Sandbox, name: &str) -> bool {
        // getLootModifier already checks the live removal list after resolving
        // synthetic Empty names. Checking the original name again blocks aliases.
        !sandbox.remove_story_loot || self.loot_policy.story_modifier(&self.catalog, name) != 0.
    }

    /// InventoryItemFactory tries the literal script before resolving a fluid
    /// container's synthetic Empty suffix. Preserve the underlying registry ID.
    pub fn story_prop(&self, name: &str, id: i32) -> Option<ItemRecord> {
        if let Some(reg) = self.catalog.lookup(name) {
            return self.build_table_item(reg, id);
        }
        let reg = self.catalog.lookup(name.strip_suffix("Empty")?)?;
        let item = self.build_table_item(reg, id)?;
        let mut fluid = item_fluid(&item, Some(&self.catalog.info(reg)?.script))?;
        fluid.adjust_amount(0.)?;
        fluid.write_item(&item)
    }

    /// Apply the RDS scene's item state to both floor and corpse inventory records.
    pub fn household_prop(&self, name: &str, id: i32) -> Option<ItemRecord> {
        let item = self.story_prop(name, id)?;
        let info = self.catalog.info(item.registry_id())?;
        match name {
            "Base.Bleach" => {
                let mut fluid = item_fluid(&item, Some(&info.script))?;
                fluid.adjust_amount(0.)?;
                fluid.write_item(&item)
            }
            "Base.RatPoison" => {
                let uses = item_build::full_uses(info.script.use_delta) / 2;
                self.catalog.with_item_uses(&item, uses)
            }
            _ => Some(item),
        }
    }

    /// RandomizedWorldBase.addWorldItem sets auto age before placing table food.
    pub fn build_table_item(&self, registry_id: i16, id: i32) -> Option<ItemRecord> {
        let item = self.build_item(registry_id, id)?;
        let info = self.catalog.info(registry_id)?;
        Some(match self.food_clock {
            Some(clock) if info.script.kind == "food" => clock.auto_age_food(
                item,
                "floor",
                FoodLocation::new(self.floor_food.storage()),
                !info.script.food.cant_be_frozen,
            ),
            _ => item,
        })
    }

    /// Reposition an existing loose world item without removing it from its
    /// square. Its order relative to gates and other floor items must survive.
    pub fn reposition_floor_item(
        &mut self,
        (x, y, z): (i32, i32, i32),
        id: i32,
        offset: [f32; 3],
        rotation: [f32; 3],
    ) -> Result<(), Reject> {
        if !offset.iter().all(|v| (0.0..=1.0).contains(v))
            || !rotation.iter().all(|v| (0.0..=360.0).contains(v))
            || self.ground_objects(x, y, z).is_none()
        {
            return Err(Reject::NotOnTheFloor);
        }
        let key = TopKey::Square { x, y, z };
        let TopVal::Square(mut floor) = self.load_top(&key)? else {
            return Err(Reject::NotOnTheFloor);
        };
        let item = floor.iter_mut().find(|f| f.record.id() == id).ok_or(Reject::NotOnTheFloor)?;
        item.record.set_world_rotation(rotation).ok_or(Reject::Unsupported("world rotation"))?;
        item.offset = offset.into();
        self.write_tops(vec![(key, TopVal::Square(floor))])
    }

    /// Put an item on the ground of square `(x, y, z)` without a transaction (a
    /// script, an admin command, a test): persisted, and the object index it takes
    /// in the square is returned so the clients can be told (`AddItemToMap`).
    pub fn drop_on_ground(
        &mut self,
        x: i32,
        y: i32,
        z: i32,
        record: ItemRecord,
        offset: (f32, f32, f32),
    ) -> Result<i32, Reject> {
        let objects = self
            .ground_objects(x, y, z)
            .ok_or_else(|| Reject::NoSuchContainer(format!("no map square ({x},{y},{z})")))?;
        let loc = Loc::Ground {
            z,
            squares: vec![(x, y)],
        };
        let mut work = Work::default();
        self.stage(&mut work, &loc)?;
        let index = objects + work.items_on_square(x, y, z);
        work.put(false, self.world_hours(), &self.catalog, &loc, record, offset)?;
        let changed = work.changed();
        self.write_tops(changed)?;
        Ok(index as i32)
    }

    /// Move root inventory items to one square in the same commit as profile
    /// writes. Returns the committed item records and their ground indices.
    pub fn drop_player_items(
        &mut self,
        player: i16,
        ids: &[i32],
        at: (i32, i32, i8),
        offset: impl Fn(i32) -> (f32, f32, f32),
        records: Vec<StoreWrite>,
    ) -> Result<Vec<(i32, FloorItem)>, Reject> {
        self.drop_player_items_with_edits(player, ids, at, offset, Vec::new(), records)
    }

    pub fn drop_player_items_with_edits(
        &mut self,
        player: i16,
        ids: &[i32],
        at: (i32, i32, i8),
        offset: impl Fn(i32) -> (f32, f32, f32),
        mut edits: Vec<ItemEdit>,
        records: Vec<StoreWrite>,
    ) -> Result<Vec<(i32, FloorItem)>, Reject> {
        let (x, y, z) = at;
        let source = ContainerId::PlayerInventory { player };
        let destination = ContainerId::Floor { x, y, z, squares: Vec::new() };
        let objects = self.ground_objects(x, y, i32::from(z))
            .ok_or_else(|| Reject::NoSuchContainer(format!("no map square ({x},{y},{z})")))?;
        let first_index = objects + self.items_in(&destination)?.len();
        let items = self.items_in(&source)?;
        let mut seen = HashSet::new();
        for &id in ids {
            if !seen.insert(id) {
                return Err(Reject::NoSuchContainer(format!("duplicate item {id}")));
            }
            let item = items.iter().find(|item| item.id() == id).cloned()
                .ok_or_else(|| Reject::NoSuchContainer(format!("no player item {id}")))?;
            edits.push(ItemEdit { container: source.clone(), remove: Some(id), insert: None });
            edits.push(ItemEdit { container: destination.clone(), remove: None, insert: Some(item) });
        }
        let committed = self.commit_item_edits_with_power(false, &edits, records, None, &offset)?;
        Ok(committed.into_iter().filter_map(|edit| {
            (edit.container == destination).then_some(edit.insert).flatten()
        }).enumerate().map(|(i, record)| {
            let offset = offset(record.id());
            ((first_index + i) as i32, FloorItem { record, offset, drop_time: Some(self.world_hours()), ignore_remove_sandbox: false })
        }).collect())
    }

    /// Atomically move an owned item into a durable in-flight record.
    pub fn begin_player_throw(
        &mut self,
        player: i16,
        flight: &crate::thrown::FlightRecord,
        mut records: Vec<StoreWrite>,
    ) -> Result<(), Reject> {
        let Some(slot) = self.players.get(&player) else {
            return Err(Reject::NoSuchContainer("player not joined".into()));
        };
        if slot.username != flight.owner || i16::from(slot.slot) != flight.slot
            || flight.owner.is_empty() || flight.owner.len() > i16::MAX as usize
            || self.store.get(&flight.key()).is_some()
            || !flight.projectile.position.into_iter().chain(flight.projectile.velocity).all(f32::is_finite)
        { return Err(Reject::Unsupported("invalid or duplicate flight")); }
        let source = ContainerId::PlayerInventory { player };
        let items = self.items_in(&source)?;
        if !items.iter().any(|item| item == &flight.item) { return Err(Reject::NotInSource); }
        records.push(StoreWrite::put(flight.key(), flight.encode()));
        self.apply_item_edits(&[ItemEdit { container: source, remove: Some(flight.item.id()), insert: None }], records)
    }

    /// Put an item into a container without a transaction (what a script or an
    /// admin command does; the loot fill uses its own path). Persisted.
    pub fn insert_item(&mut self, id: &ContainerId, record: ItemRecord) -> Result<(), Reject> {
        self.apply_item_edits(
            &[ItemEdit {
                container: id.clone(),
                remove: None,
                insert: Some(record),
            }],
            Vec::new(),
        )
    }

    /// Take an item out of a container without a transaction. Persisted.
    pub fn remove_item(&mut self, id: &ContainerId, item_id: i32) -> Result<ItemRecord, Reject> {
        let loc = self.resolve(id)?;
        let mut work = Work::default();
        self.stage(&mut work, &loc)?;
        let mut taken = work.take(&self.catalog, &loc, item_id)?;
        let writes = if let Some(clock) = self.food_clock {
            let mut aging = food_aging::Batch::new(clock, &self.catalog, self.store.as_ref());
            let source = self.loc_food_storage(&loc);
            aging.apply(
                &mut taken.record,
                &mut |_, depth| Some(source.source_at(depth)),
                FoodLocation::default(),
                &mut |_| {},
            )?;
            aging.writes()
        } else {
            Vec::new()
        };
        let changed = work.changed();
        self.write_tops_with(changed, writes)?;
        self.item_runtime_weight.remove(&item_id);
        Ok(taken.record)
    }

    /// Commit item-backed condition changes in the same write as the item edits.
    pub fn apply_item_edits(
        &mut self,
        edits: &[ItemEdit],
        records: Vec<StoreWrite>,
    ) -> Result<(), Reject> {
        self.commit_item_edits(edits, records).map(|_| ())
    }

    /// Encoders that publish inventory changes use the exact committed records.
    pub fn commit_item_edits(
        &mut self,
        edits: &[ItemEdit],
        records: Vec<StoreWrite>,
    ) -> Result<Vec<ItemEdit>, Reject> {
        self.commit_item_edits_with_floor_offset(edits, records, (0.5, 0.5, 0.0))
    }

    /// Commit item edits and use `offset` for any new world item in this batch.
    pub fn commit_item_edits_with_floor_offset(
        &mut self,
        edits: &[ItemEdit],
        records: Vec<StoreWrite>,
        offset: (f32, f32, f32),
    ) -> Result<Vec<ItemEdit>, Reject> {
        self.commit_item_edits_with_power(false, edits, records, None, |_| offset)
    }

    /// Intentional placement (including a drop through a vehicle door)
    /// sets IsoWorldInventoryObject.ignoreRemoveSandbox on the floor entry.
    pub fn commit_placed_item(
        &mut self,
        edits: &[ItemEdit],
        offset: (f32, f32, f32),
    ) -> Result<Vec<ItemEdit>, Reject> {
        self.commit_item_edits_with_power(true, edits, Vec::new(), None, |_| offset)
    }

    /// Atomic tool edits and floor drops, each with its own sub-tile position.
    pub fn commit_item_edits_with_floor_offsets(
        &mut self,
        edits: &[ItemEdit],
        records: Vec<StoreWrite>,
        offsets: &HashMap<i32, (f32, f32, f32)>,
    ) -> Result<Vec<ItemEdit>, Reject> {
        for edit in edits {
            if matches!(edit.container, ContainerId::Floor { .. })
                && edit.insert.as_ref().is_some_and(|item| !offsets.contains_key(&item.id()))
            {
                return Err(Reject::Unsupported("missing floor item offset"));
            }
        }
        self.commit_item_edits_with_power(false, edits, records, None, |id| {
            offsets.get(&id).copied().unwrap_or((0.5, 0.5, 0.0))
        })
    }

    /// MapObjects.OnNewWithSprite fills an unexplored map fixture once.
    /// Even an empty roll and its fixture metadata must survive together.
    pub fn initialize_map_fixture(
        &mut self,
        container: ContainerId,
        contents: &[(&str, u32)],
        marker: StoreWrite,
    ) -> Result<bool, Reject> {
        let Loc::Container { top: top @ TopKey::Object { .. }, .. } = self.resolve(&container)? else {
            return Err(Reject::Unsupported("expected authored fixture"));
        };
        // Loading first also reconciles records saved at old object indices.
        let TopVal::Container(data) = self.load_top(&top)? else { unreachable!() };
        if data.explored || !data.items.is_empty() || self.store.get(&store_key(&top)).is_some() {
            return Ok(false);
        }
        let mut edits = Vec::new();
        for &(name, count) in contents {
            if count == 0 {
                continue;
            }
            let registry = self.catalog.lookup(name).ok_or(Reject::Unsupported("missing fixture item"))?;
            for _ in 0..count {
                let id = self.allocate_container_id();
                let item = self.build_item(registry, id).ok_or(Reject::Unsupported("invalid fixture item"))?;
                edits.push(ItemEdit { container: container.clone(), remove: None, insert: Some(item) });
            }
        }
        self.commit_storage_edits(false, &edits, vec![marker], None, &[container], |_| (0., 0., 0.))?;
        Ok(true)
    }

    /// Commit the emptied cupboards and floor items together. Even an empty
    /// secondary compartment must not roll fresh loot when first opened.
    pub fn commit_debris(
        &mut self,
        explored: &[ContainerId],
        edits: &[ItemEdit],
        records: Vec<StoreWrite>,
        offsets: &HashMap<i32, (f32, f32, f32)>,
    ) -> Result<(), Reject> {
        if edits.iter().filter_map(|edit| edit.insert.as_ref()).any(|item| !offsets.contains_key(&item.id())) {
            return Err(Reject::Unsupported("missing debris offset"));
        }
        self.commit_storage_edits(false, edits, records, None, explored, |id| offsets[&id]).map(drop)
    }

    /// Replace contents without suppressing a later ordinary first fill.
    pub fn commit_story_storage(
        &mut self,
        edits: &[ItemEdit],
        records: Vec<StoreWrite>,
    ) -> Result<Vec<ItemEdit>, Reject> {
        if edits.iter().any(|e| !matches!(e.container, ContainerId::ObjectContainer { .. })) {
            return Err(Reject::Unsupported("expected story storage"));
        }
        self.commit_storage_edits(true, edits, records, None, &[], |_| (0., 0., 0.))
    }

    /// Persist generated items with individual table offsets and a shared visit marker.
    pub fn commit_story_items(
        &mut self,
        edits: &[ItemEdit],
        marker: StoreWrite,
        offsets: &HashMap<i32, (f32, f32, f32)>,
    ) -> Result<(), Reject> {
        self.commit_story_batch(edits, vec![marker], offsets)
    }

    /// Keep all building and read markers atomic with the resulting floor items.
    pub fn commit_story_batch(
        &mut self,
        edits: &[ItemEdit],
        records: Vec<StoreWrite>,
        offsets: &HashMap<i32, (f32, f32, f32)>,
    ) -> Result<(), Reject> {
        if edits.iter().filter_map(|edit| edit.insert.as_ref()).any(|item| !offsets.contains_key(&item.id())) {
            return Err(Reject::Unsupported("missing story item offset"));
        }
        self.commit_item_edits_with_power(true, edits, records, None, |id| offsets[&id]).map(drop)
    }

    /// The primary slot carries the same switch state as any freezer slot.
    pub fn appliance_unplugged(&self, at: [i32; 3], legacy: i16, sprite: i32) -> bool {
        let site = ApplianceSite { at, object: legacy, slot: 0, sprite };
        self.store.get(&site.key()).as_deref().and_then(GeneratorProof::decode)
            .is_some_and(|p| p.unplugged)
    }

    pub fn set_appliance_unplugged(
        &mut self, appliances: &[([i32; 3], i16)], unplugged: bool,
    ) -> Result<(), Reject> {
        let mut targets = Vec::new();
        for &([x, y, z], object) in appliances {
            let count = self.container_specs(x, y, z, object)?.len();
            let before = targets.len();
            for container in 0..count as i16 {
                let key = TopKey::Object { x, y, z, object, container };
                if let Some(appliance) = self.cold_appliance(&key) {
                    targets.push(appliance.site);
                }
            }
            if targets.len() == before {
                return Err(Reject::Unsupported("not cold storage"));
            }
        }
        let coverage = self.generator_coverage.clone();
        let change = GeneratorPowerChange {
            plugs: Some((&targets, unplugged)),
            coverage: &coverage,
            settle_previous: true,
            food_epoch: self.floor_food.epoch(),
            destination_clock: self.food_clock,
        };
        self.commit_item_edits_with_power(false, &[], Vec::new(), Some(change), |_| (0.5, 0.5, 0.0))?;
        Ok(())
    }

    /// Settle affected cold storage under its previous source and commit the
    /// next coverage, fixture records and item edits in the same durable batch.
    pub fn commit_item_edits_with_generator_power(
        &mut self,
        edits: &[ItemEdit],
        records: Vec<StoreWrite>,
        coverage: &Coverage,
    ) -> Result<(), Reject> {
        let change = GeneratorPowerChange {
            plugs: None,
            coverage,
            settle_previous: true,
            food_epoch: self.floor_food.epoch(),
            destination_clock: self.food_clock,
        };
        self.commit_item_edits_with_power(false, edits, records, Some(change), |_| (0.5, 0.5, 0.0))?;
        self.generator_coverage = coverage.clone();
        Ok(())
    }

    /// Restore coverage from durable sources on startup. A mismatched old
    /// proof does not establish any elapsed time before this observation.
    pub fn rebuild_generator_food_power(&mut self, coverage: &Coverage) -> Result<(), Reject> {
        let change = GeneratorPowerChange {
            plugs: None,
            coverage,
            settle_previous: false,
            food_epoch: self.floor_food.epoch(),
            destination_clock: self.food_clock,
        };
        self.commit_item_edits_with_power(false, &[], Vec::new(), Some(change), |_| (0.5, 0.5, 0.0))?;
        self.generator_coverage = coverage.clone();
        Ok(())
    }

    fn commit_item_edits_with_power(
        &mut self,
        story: bool,
        edits: &[ItemEdit],
        records: Vec<StoreWrite>,
        power: Option<GeneratorPowerChange<'_>>,
        floor_offset: impl Fn(i32) -> (f32, f32, f32),
    ) -> Result<Vec<ItemEdit>, Reject> {
        self.commit_storage_edits(story, edits, records, power, &[], floor_offset)
    }

    fn commit_storage_edits(
        &mut self,
        story: bool,
        edits: &[ItemEdit],
        records: Vec<StoreWrite>,
        power: Option<GeneratorPowerChange<'_>>,
        explored: &[ContainerId],
        floor_offset: impl Fn(i32) -> (f32, f32, f32),
    ) -> Result<Vec<ItemEdit>, Reject> {
        self.commit_storage_with_gloves(story, edits, records, power, explored, Vec::new(), floor_offset)
    }

    fn commit_storage_with_gloves(
        &mut self,
        story: bool,
        edits: &[ItemEdit],
        mut records: Vec<StoreWrite>,
        power: Option<GeneratorPowerChange<'_>>,
        explored: &[ContainerId],
        gloves: Vec<(TopKey, TopVal)>,
        floor_offset: impl Fn(i32) -> (f32, f32, f32),
    ) -> Result<Vec<ItemEdit>, Reject> {
        let mut work = Work::default();
        for container in explored {
            let location = self.resolve(container)?;
            self.stage(&mut work, &location)?;
            let Loc::Container { top: top @ TopKey::Object { .. }, .. } = location else {
                return Err(Reject::Unsupported("expected map storage"));
            };
            let TopVal::Container(data) = work.top_mut(&top)? else {
                return Err(Reject::NotInSource);
            };
            data.explored = true;
        }
        let transitions = if let Some(change) = power {
            self.stage_generator_food_changes(change, &mut work, &mut records)?
        } else {
            HashMap::new()
        };
        let mut resolved = Vec::new();
        for edit in edits {
            let location = self.resolve(&edit.container)?;
            self.stage(&mut work, &location)?;
            resolved.push(location);
        }
        let clock = self.food_clock;
        let mut touched = HashSet::new();
        for (edit, location) in edits.iter().zip(resolved) {
            // A world-object address can name the loose item itself or a
            // bag holding the edited item. Only the former replaces the
            // wrapper record. Contents use the staged bag take/put below.
            if let (Loc::WorldItem { x, y, z, id }, Some(old), Some(item)) =
                (&location, edit.remove.filter(|old| {
                    matches!(&location, Loc::WorldItem { id, .. } if id == old)
                }), &edit.insert)
            {
                if item.id() != *id {
                    return Err(Reject::NotOnTheFloor);
                }
                let top = TopKey::Square {
                    x: *x,
                    y: *y,
                    z: *z,
                };
                let Some(TopVal::Square(items)) = work.tops.get_mut(&top) else {
                    return Err(Reject::NotOnTheFloor);
                };
                let found = items
                    .iter_mut()
                    .find(|existing| existing.record.id() == old)
                    .ok_or(Reject::NotOnTheFloor)?;
                if clock.is_some() {
                    for record in [&found.record, item] {
                        food_aging::collect_food_ids(
                            &self.catalog,
                            std::slice::from_ref(record),
                            &mut touched,
                        );
                    }
                }
                found.record = item.clone();
                work.dirty.insert(top);
                continue;
            }
            // Milk All and trough visits both search from the first slot.
            // Keep a partially used item there across same-ID updates.
            let slot = match (&location, edit.remove, &edit.insert) {
                (Loc::Container { top: top @ (TopKey::Player(_) | TopKey::Object { .. } | TopKey::Built { .. }), path }, Some(id), Some(item))
                    if path.is_empty() && item.id() == id =>
                {
                    let TopVal::Container(data) = work.top(top)? else {
                        return Err(Reject::NotInSource);
                    };
                    data.items.iter().position(|old| old.id() == id).map(|i| (top, i))
                }
                _ => None,
            };
            if let Some(id) = edit.remove {
                let taken = work.take(&self.catalog, &location, id)?;
                if clock.is_some() {
                    food_aging::collect_food_ids(
                        &self.catalog,
                        std::slice::from_ref(&taken.record),
                        &mut touched,
                    );
                }
            }
            if let Some(item) = &edit.insert {
                work.put(story, self.world_hours(), &self.catalog, &location, item.clone(), floor_offset(item.id()))?;
                if let Some((top, index)) = slot {
                    let TopVal::Container(data) = work.top_mut(top)? else {
                        return Err(Reject::NotInSource);
                    };
                    data.items[index..].rotate_right(1);
                }
                if clock.is_some() {
                    food_aging::collect_food_ids(
                        &self.catalog,
                        std::slice::from_ref(item),
                        &mut touched,
                    );
                }
            }
        }
        for key in transitions.keys() {
            let data = work.top(key)?;
            if clock.is_some() {
                data.visit_food(&self.catalog, |id, _| {
                    touched.insert(id);
                });
            }
            work.dirty.insert(key.clone());
        }
        let mut changed = work.changed();
        let mut updated = HashMap::new();
        if let Some(clock) = clock.filter(|_| !touched.is_empty()) {
            // `self.tops` still contains the originals. Observe membership there,
            // so removal and insertion order cannot reset a same-ID interval.
            let mut prior_storage = HashMap::new();
            for (key, _) in &changed {
                let source = transitions
                    .get(key)
                    .map_or_else(|| self.top_food_storage(key), |&(before, _)| before);
                if let Some(original) = self.tops.get(key).filter(|_| source.source_at(0).is_some())
                {
                    original.visit_food(&self.catalog, |id, depth| {
                        if let Some(storage) = source.source_at(depth) {
                            prior_storage.insert(id, storage);
                        }
                    });
                }
            }
            let next_clock = power
                .and_then(|change| change.destination_clock)
                .unwrap_or(clock);
            let mut aging = food_aging::Batch::new(clock, &self.catalog, self.store.as_ref())
                .with_destination_clock(next_clock);
            let mut source = |id, _| touched.remove(&id).then(|| prior_storage.get(&id).copied());
            let mut record_updated = |item: &ItemRecord| {
                updated.insert(item.id(), item.clone());
            };
            for (key, value) in &mut changed {
                let destination = transitions.get(key).map_or_else(
                    || match power {
                        Some(change) => {
                            self.top_food_storage_with(key, change.coverage, change.food_epoch)
                        }
                        None => self.top_food_storage(key),
                    },
                    |&(_, after)| after,
                );
                value.age_food(&mut aging, &mut source, destination, &mut record_updated)?;
            }
            for id in touched {
                aging.forget(id);
            }
            food_aging::append_sample_writes(&mut records, aging.writes());
        }
        // A reciprocal key changes no food state. Include its glovebox
        // in the same commit, after aging the edited map containers.
        changed.extend(gloves);
        self.write_tops_with(changed, records)?;
        // An item that reached its previous temperature may have left the
        // process list. Wake loaded food only after the power edit commits.
        for key in transitions.keys() {
            if let Some(items) = self.appliance_queue.get_mut(key) {
                for state in items.values_mut().filter(|state| !state.queued) {
                    *state = food_aging::ProcessHeat::default();
                }
            }
        }
        for id in edits.iter().filter_map(|edit| edit.remove) {
            if self.item_runtime_weight.contains_key(&id)
                && !edits
                    .iter()
                    .any(|edit| edit.insert.as_ref().is_some_and(|item| item.id() == id))
            {
                self.item_runtime_weight.remove(&id);
            }
        }
        let mut edits = edits.to_vec();
        for edit in &mut edits {
            if let Some(item) = &mut edit.insert {
                if let Some(committed) = updated.get(&item.id()) {
                    *item = committed.clone();
                }
            }
        }
        Ok(edits)
    }

    /// Transaction.getDuration uses the carried bag's current load before
    /// any entry in the incoming group is applied. Use its raw capacity.
    pub(crate) fn bag_fill_fraction(&mut self, destination: &ContainerId) -> Option<f32> {
        let loc = self.resolve(destination).ok()?;
        let Loc::Container { top, path } = &loc else { return None };
        let mut work = Work::default();
        self.stage(&mut work, &loc).ok()?;
        let TopVal::Container(data) = work.top(top).ok()? else { return None };
        let mut fill = None;
        walk_bags(&data.items, path, &mut |bag| {
            let capacity = bag.contents.capacity;
            if capacity > 0 {
                fill = Some(self.catalog.contents_weight(&bag.contents.items) / capacity as f32);
            }
        });
        fill
    }

    /// Transaction.getDuration looks up the world object itself for the
    /// light-item shortcut. Its entry ID (-1) is not an inventory item ID.
    pub(crate) fn light_world_type(&mut self, entry: &Move) -> Option<i16> {
        let loc = self.resolve(&entry.source).ok()?;
        let mut work = Work::default();
        self.stage(&mut work, &loc).ok()?;
        let record = work.take(&self.catalog, &loc, entry.item_id).ok()?.record;
        let registry = record.registry_id();
        let weight = self.item_runtime_weight(record.id())
            .or_else(|| self.catalog.info(registry).map(|info| info.script.weight))?;
        (weight <= 0.1).then_some(registry)
    }

    /// The weight of the item a move names, for sizing its duration. `1.0` when it
    /// cannot be found: the validation, not this, decides whether it exists.
    pub fn moved_weight(&mut self, entry: &Move) -> f32 {
        let Ok(loc) = self.resolve(&entry.source) else {
            return 1.0;
        };
        let mut work = Work::default();
        if self.stage(&mut work, &loc).is_err() {
            return 1.0;
        }
        work.peek_weight(&self.catalog, &loc, entry.item_id)
    }

    // ---- opening a container -------------------------------------------

    /// `RequestItemsForContainer`: the contents, filling the container first if
    /// this is the first time it is opened. `explored` is what gates the fill
    /// (the reference's `isExplored`); it is persisted with the contents, so a
    /// reopening alone never rerolls the contents.
    pub fn open_container(&mut self, id: &ContainerId) -> Result<Vec<ItemRecord>, Reject> {
        self.open_container_with_outfits(id, None)
    }

    pub fn open_container_with_outfits(
        &mut self,
        id: &ContainerId,
        outfits: Option<&crate::outfit_table::OutfitTable>,
    ) -> Result<Vec<ItemRecord>, Reject> {
        match self.begin_open_container(id, outfits, false)? {
            ContainerOpen::Ready(items) => Ok(items),
            ContainerOpen::Pending(..) => unreachable!("inline open"),
        }
    }

    fn publish_rolls(&mut self, batch: replenishment::LootBatch) {
        self.room_rolls.extend(batch.room_rolls);
        self.spawned_keys.extend(batch.keys.counts);
        self.stats = batch.stats;
    }

    pub fn begin_open_container(
        &mut self,
        id: &ContainerId,
        outfits: Option<&crate::outfit_table::OutfitTable>,
        queue: bool,
    ) -> Result<ContainerOpen, Reject> {
        self.begin_open_with_cars(id, outfits, queue, &mut |_, _| Ok(None))
    }

    pub fn begin_open_with_cars(
        &mut self,
        id: &ContainerId,
        outfits: Option<&crate::outfit_table::OutfitTable>,
        queue: bool,
        pick: &mut CarPicker<'_>,
    ) -> Result<ContainerOpen, Reject> {
        let loc = self.resolve(id)?;
        if let Loc::Container { top, path } = &loc {
            if let TopKey::Player(player) = top {
                self.refresh_carried_food(*player)?;
            }
            if path.is_empty() {
                let source = match top {
                    TopKey::Object { x, y, z, object, container } =>
                        Some((*x, *y, *z, *object, *container)),
                    TopKey::Built { .. } => match id {
                        ContainerId::ObjectContainer { x, y, z, index, container_index: 0 }
                            if self.refill_pending.contains(top) || self.built_at(*x, *y, i32::from(*z), *index)
                                .is_some_and(|b| b.scene_loot || b.container.as_ref()
                                    .is_some_and(|(kind, _)| matches!(kind.as_str(), "plankstash" | "freezer"))) =>
                            Some((*x, *y, i32::from(*z), *index, 0)),
                        ContainerId::ObjectContainer { x, y, z, index, container_index: 0 } => {
                            // Refresh saved food on open without rolling a loot
                            // distribution for an ordinary player-built container.
                            let items = self.object_containers(*x, *y, i32::from(*z), *index)?
                                .pop().ok_or_else(|| Reject::NoSuchContainer("built storage".into()))?;
                            return Ok(ContainerOpen::Ready(items.items));
                        }
                        _ => None,
                    },
                    TopKey::Corpse(s) => Some((s.x, s.y, s.z, s.index, 0)),
                    _ => None,
                };
                if let Some(at) = source {
                    let mut data = match self.load_top(top)? {
                        TopVal::Container(data) => data,
                        TopVal::Square(_) => return Ok(ContainerOpen::Ready(Vec::new())),
                    };
                    let fill = if !data.explored {
                        data.explored = true;
                        let mut batch = self.loot_batch();
                        if let TopKey::Corpse(square) = top {
                            if !matches!(data.kind.as_str(), MALE_CORPSE_INVENTORY | FEMALE_CORPSE_INVENTORY) {
                                return Ok(ContainerOpen::Ready(data.items));
                            }
                            let appearance = self.store.get(&Key::CorpseAppearance(*square));
                            let body = appearance.as_deref().and_then(|bytes| DeadBody::saved_human(bytes).ok().flatten());
                            let Some(body) = body.filter(|b| b.was_zombie) else {
                                return Ok(ContainerOpen::Ready(data.items));
                            };
                            let outfit = outfits.filter(|_| body.persistent_outfit_id != 0)
                                .and_then(|t| t.name_at(crate::outfit_table::unpack(body.persistent_outfit_id).1 as usize));
                            self.fill_corpse_bags(&mut data, outfit, [at.0 as f32, at.1 as f32, at.2 as f32], &mut batch, pick)?;
                            self.fill_from(&mut data, at, body.persistent_outfit_id, &mut batch, outfit, pick)?;
                        } else {
                            let marker = self.refill_marker(top, &mut batch);
                            self.fill_from(&mut data, at, marker, &mut batch, None, pick)?;
                        }
                        Some(batch)
                    } else {
                        None
                    };
                    let mut rows = [(top.clone(), TopVal::Container(data))];
                    let (mut changed, mut writes) = self.stage_static_food_snapshot(&mut rows)?;
                    if let Some(mut batch) = fill {
                        if changed.is_empty() {
                            changed.extend(rows.iter().cloned());
                        }
                        writes.append(&mut batch.keys.writes);
                        writes.append(&mut batch.maps);
                        writes.append(&mut batch.media);
                        // Linked vehicle state must publish with this roll. Only
                        // independent corpse fills use the deferred refresh path.
                        let linked = !batch.car_writes.is_empty();
                        writes.append(&mut batch.car_writes);
                        changed.append(&mut batch.gloves);
                        if queue && !linked && matches!(top, TopKey::Corpse(_)) {
                            let [(_, TopVal::Container(data))] = &rows else { unreachable!() };
                            let mut records = vec![self.container_write(top, store_key(top), data)];
                            records.extend(writes.iter().cloned());
                            records.push(StoreWrite::put(
                                Key::Meta(ITEM_ID_RNG_KEY.to_owned()), batch.rng.state().to_vec(),
                            ));
                            if let Some(result) = self.store.queue_refresh(records)
                                .map_err(|error| Reject::Storage(error.to_string()))?
                            {
                                let loot = PendingLoot { changed, batch, items: data.items.clone() };
                                return Ok(ContainerOpen::Pending(result, Box::new(loot)));
                            }
                        }
                        let previous = std::mem::replace(&mut self.id_rng, batch.rng.clone());
                        if let Err(error) = self.write_tops_with(changed, writes) {
                            self.id_rng = previous;
                            return Err(error);
                        }
                        self.publish_rolls(batch);
                    } else {
                        self.write_tops_with(changed, writes)?;
                    }
                    let [(_, TopVal::Container(data))] = rows else {
                        unreachable!("one map container");
                    };
                    return Ok(ContainerOpen::Ready(data.items));
                }
            }
        }
        self.list(&loc).map(ContainerOpen::Ready)
    }

    fn refill_marker(&self, top: &TopKey, batch: &mut replenishment::LootBatch) -> i32 {
        if self.refill_pending.contains(top) {
            (batch.rng.next_u64() as i32) | 1
        } else {
            0
        }
    }

    /// Roll loot into `data` (`ItemPickerJava.fillContainer`), seeded by the
    /// container's identity so the result does not depend on who opens it first.
    #[cfg(test)]
    fn fill(
        &mut self,
        data: &mut ItemContainerData,
        at: (i32, i32, i32, i16, i16),
        marker: i32,
        batch: &mut replenishment::LootBatch,
    ) -> Result<(), Reject> {
        self.fill_from(data, at, marker, batch, None, &mut |_, _| Ok(None))
    }

    fn fill_from(
        &mut self,
        data: &mut ItemContainerData,
        at: (i32, i32, i32, i16, i16),
        marker: i32,
        batch: &mut replenishment::LootBatch,
        table: Option<&str>,
        pick: &mut CarPicker<'_>,
    ) -> Result<(), Reject> {
        let mut failure = None;
        let mut reciprocal = None;
        let (x, y, z, object, container) = at;
        let square = self.world.square(x, y, z);
        let room = square.as_ref().and_then(|s| s.room.as_deref());
        let location = |kind, names: &[String]| self.loot_location((x, y, z), square.as_ref(), kind, names);
        let seed = self.seed
            ^ (x as u64).wrapping_mul(0x9e37_79b1)
            ^ (y as u64).wrapping_mul(0x85eb_ca6b)
            ^ (z as u64).wrapping_mul(0xc2b2_ae35)
            ^ (object as u64).wrapping_mul(0x27d4_eb2f)
            ^ (container as u64).wrapping_mul(0x1656_67b1);
        let mut rng = Rng::new(seed ^ (marker as u64).wrapping_mul(0x9e37_79b9_7f4a_7c15));
        let capacity = data.capacity.min(100) as f32;
        let kind = data.kind.clone();
        let top = TopKey::Object {
            x,
            y,
            z,
            object,
            container,
        };
        // Initial temperature is independent of the later food-history gate.
        let food_location = self.top_food_storage_with(&top, &self.generator_coverage, Some(0));
        // Use the thermal classification only for aging. Loot still looks up
        // the actual container name (for instance displaycasebutcher).
        let age_kind = if matches!(food_location.at(0), Some(FoodStorage::Fridge(_))) {
            "fridge"
        } else {
            &kind
        };
        let mut used = self.catalog.contents_weight(&data.items);
        let world_seed = self.seed;
        {
            let catalog = &self.catalog;
            let known = &self.known_ids;
            let items = &mut data.items;
            let corpse = matches!(kind.as_str(), MALE_CORPSE_INVENTORY | FEMALE_CORPSE_INVENTORY);
            let room_id = if !corpse && table.is_none() && room.is_some() {
                self.world.authored_map().and_then(|map| map.room_id_at(x, y, z))
            } else {
                None
            };
            let mut rolls = room_id.map(|id| {
                batch.room_rolls.remove(&id)
                    .or_else(|| self.room_rolls.get(&id).cloned())
                    .unwrap_or_default()
            });
            self.loot
                .fill_room(if corpse { table } else { table.or(room) }, &kind, &mut rng, self.loot_roll(x, y, &location), rolls.as_mut(), &mut |name, dist| {
                    let Some(registry) = catalog.lookup(name) else {
                        batch.stats.unknown_names += 1;
                        return Spawn::Unsupported;
                    };
                    let Some(info) = catalog.info(registry) else {
                        return Spawn::Unsupported;
                    };
                    if info.script.obsolete {
                        return Spawn::Unsupported;
                    }
                    // Only classes the server can write exactly are built; the
                    // rest are counted by class, never silently dropped.
                    if let Err(label) = catalog.can_build(registry) {
                        *batch.stats.unsupported.entry(label).or_insert(0) += 1;
                        return Spawn::Unsupported;
                    }
                    if used + info.script.weight > capacity {
                        return Spawn::NoRoom;
                    }
                    let id = fresh_id(&mut batch.rng, known, &batch.minted, items);
                    let item = if info.script.kind == "key"
                        && info.script.tags.iter().any(|tag| tag == "base:buildingkey")
                    {
                        if corpse {
                            return Spawn::Unsupported;
                        }
                        match batch.keys.roll(self, (x, y, z), items, registry, id, room.as_deref()) {
                            Ok(Some(key)) => key,
                            Ok(None) => return Spawn::Unsupported,
                            Err(e) => {
                                failure = Some(e);
                                return Spawn::NoRoom;
                            }
                        }
                    } else {
                        catalog.build(registry, id, world_seed).expect("checked by can_build")
                    };
                    let item = if info.script.kind == "map" && self.loot.allows_stash(room, dist, corpse) {
                        match self.annotate_loot(item, &info.full_type, dist.stash_chance, corpse, &mut batch.maps) {
                            Ok(value) => value,
                            Err(e) => {
                                failure = Some(e);
                                return Spawn::NoRoom;
                            }
                        }
                    } else { item };
                    let item = catalog.recorded_loot(item, world_seed, Some((self.store.as_ref(), &mut batch.media)));
                    batch.minted.push(id);
                    let item = self.loot.populate_children(catalog, item, dist, world_seed, || {
                        let child = fresh_id(&mut batch.rng, known, &batch.minted, items);
                        batch.minted.push(child);
                        child
                    });
                    let item = if catalog.is_bag(&item) {
                        let free = if corpse { f32::INFINITY } else { capacity - used - catalog.weight(&item) };
                        let repeat = self.loot.allows_stash(room, dist, corpse);
                        match self.fill_loot_bag(item, [x as f32, y as f32, z as f32], free,
                            repeat, dist.bags.as_deref(), items, batch, pick) {
                            Ok(value) => value,
                            Err(e) => {
                                failure = Some(e);
                                return Spawn::NoRoom;
                            }
                        }
                    } else { item };
                    // Stock removes a rejected key during this draw. Do not
                    // let its weight crowd out later items in a full container.
                    let item = if self.is_car_key(&item) {
                        if self.contains_car_key(items) {
                            return Spawn::Added;
                        }
                        let building = self.world.authored_map().and_then(|map| map.building_id_at(x,y,z));
                        let result = pick(&mut batch.rng, building.is_some()).and_then(|choice| {
                            let Some(car) = choice else { return Ok(None) };
                            let key = self.label_loot_key(item, &car)?;
                            reciprocal = car.glove.zip(building);
                            batch.car_writes.push(car.record);
                            Ok(Some(key))
                        });
                        match result {
                            Ok(Some(key)) => key,
                            Ok(None) => return Spawn::Added,
                            Err(e) => {
                                failure = Some(e);
                                return Spawn::NoRoom;
                            }
                        }
                    } else { item };
                    let shop = !corpse && (dist.is_shop || room.is_some_and(|r| self.loot.is_shop(r)));
                    let item = catalog.loot_quality(item, world_seed, dist, shop, false);
                    // ItemPicker checks the incoming script weight, but existing loot
                    // occupies its actual capacity, including any initialized fluid.
                    let shell = if catalog.is_bag(&item) {
                        catalog.weight(&item)
                    } else if info.script.kind == "drainable" {
                        catalog.drainable_actual_weight(info, &item)
                    } else if info.script.kind == "weapon" {
                        catalog.weapon_actual_weight(&info.script, &item)
                    } else {
                        info.script.weight
                    };
                    used += shell + fluid_encumbrance(&item, Some(&info.script));
                    let item = info.prepare_loot_food(item, dist, world_seed);
                    let item = match self.food_clock {
                        Some(clock) if info.script.kind == "food" && !dist.no_auto_age => clock
                            .auto_age_food(
                                item,
                                age_kind,
                                food_location,
                                !info.script.food.cant_be_frozen,
                            ),
                        _ => item,
                    };
                    items.push(item);
                    batch.stats.items_spawned += 1;
                    if let Some(info) = catalog.info(registry) {
                        if info.script.on_create && crate::printouts::pool(&info.full_type).is_none() {
                            batch.stats.built_without_on_create += 1;
                        }
                        for component in &info.script.components {
                            *batch.stats
                                .components_not_emitted
                                .entry(component.clone())
                                .or_insert(0) += 1;
                        }
                        *batch.stats.built.entry(info.script.kind.clone()).or_insert(0) += 1;
                    }
                    Spawn::Added
                });
            if let (Some(id), Some(counts)) = (room_id, rolls.filter(|m| !m.is_empty())) {
                batch.room_rolls.insert(id, counts);
            }
        }
        if let Some(err) = failure { return Err(err); }
        if let Some(((durable, ring), building)) = reciprocal {
            self.stage_reciprocal_key(batch, durable, ring, building, (x, y, z))?;
        }
        batch.stats.containers_filled += 1;
        Ok(())
    }

    // ---- resolving container ids ---------------------------------------

    /// The appliance pass discovers stored slots on cell entry. New deposits
    /// use the same container lookup, without scanning every loaded square.
    pub fn loaded_composters(&self) -> Vec<ObjectAt> {
        let built = self.built_composters.iter().filter_map(|(&(x, y, z), &local)| {
            if !self.appliance_chunks.contains(&(x.div_euclid(8), y.div_euclid(8))) {
                return None;
            }
            let base = self.world.square(x, y, z)?.sprites.len();
            Some((x, y, z, i16::try_from(base + local).ok()?))
        });
        self.composters.iter().copied().filter(|&(x, y, _, _)| {
            self.appliance_chunks.contains(&(x.div_euclid(8), y.div_euclid(8)))
        }).chain(built).collect()
    }

    fn container_specs(
        &mut self,
        x: i32,
        y: i32,
        z: i32,
        object: i16,
    ) -> Result<Vec<(String, i32)>, Reject> {
        if self.burnt_map_objects.contains(&(x, y, z, object)) {
            return Err(Reject::NoSuchContainer("burnt object".into()));
        }
        if let Some(found) = self.object_containers.get(&(x, y, z, object)) {
            return Ok(found.clone());
        }
        let square = self
            .world
            .square(x, y, z)
            .ok_or_else(|| Reject::NoSuchContainer(format!("no square ({x},{y},{z})")))?;
        let sprite = usize::try_from(object)
            .ok()
            .and_then(|index| square.sprites.get(index))
            .ok_or_else(|| {
                Reject::NoSuchContainer(format!("no object {object} on ({x},{y},{z})"))
            })?;
        let mut specs = Vec::new();
        if let Some(tile) = self.world.tile_containers(*sprite) {
            if tile.is_fridge {
                self.fridge_sprites.insert(*sprite);
            }
            if let Some(kind) = &tile.primary {
                if !NOT_CONTAINERS.contains(&kind.as_str()) {
                    specs.push((
                        kind.clone(),
                        tile.primary_capacity.unwrap_or(DEFAULT_CAPACITY),
                    ));
                }
            }
            if tile.freezer {
                specs.push(("freezer".to_owned(), tile.freezer_capacity.unwrap_or(15)));
            }
        }
        if specs.first().is_some_and(|(kind, _)| kind == "composter") {
            self.composters.insert((x, y, z, object));
        }
        self.object_containers.insert((x, y, z, object), specs.clone());
        Ok(specs)
    }

    fn resolve(&mut self, id: &ContainerId) -> Result<Loc, Reject> {
        match id {
            ContainerId::Undefined => Err(Reject::NoSuchContainer("undefined".into())),
            ContainerId::ObjectContainer {
                x,
                y,
                z,
                index,
                container_index,
            } => {
                if let Some(row) = self.built_at(*x, *y, i32::from(*z), *index) {
                    if *container_index != 0 || row.container.is_none() {
                        return Err(Reject::NoSuchContainer(
                            "constructed object container".into(),
                        ));
                    }
                    return Ok(Loc::Container {
                        top: TopKey::Built {
                            durable: row.durable,
                        },
                        path: Vec::new(),
                    });
                }
                let specs = self.container_specs(*x, *y, *z as i32, *index)?;
                let valid = usize::try_from(*container_index)
                    .ok()
                    .is_some_and(|slot| slot < specs.len());
                if !valid {
                    return Err(Reject::NoSuchContainer(format!(
                        "object {index} has no container {container_index}"
                    )));
                }
                Ok(Loc::Container {
                    top: TopKey::Object {
                        x: *x,
                        y: *y,
                        z: i32::from(*z),
                        object: *index,
                        container: *container_index,
                    },
                    path: Vec::new(),
                })
            }
            ContainerId::PlayerInventory { player } => {
                if !self.players.contains_key(player) {
                    return Err(Reject::NoSuchContainer(format!("no player {player}")));
                }
                Ok(Loc::Container {
                    top: TopKey::Player(*player),
                    path: Vec::new(),
                })
            }
            ContainerId::InventoryContainer {
                player,
                world_item_id,
            } => {
                if !self.players.contains_key(player) {
                    return Err(Reject::NoSuchContainer(format!("no player {player}")));
                }
                let top = TopKey::Player(*player);
                let TopVal::Container(data) = self.load_top(&top)? else {
                    return Err(Reject::NoSuchContainer("player".into()));
                };
                let path = find_bag_path(&self.catalog, &data.items, *world_item_id)
                    .ok_or_else(|| Reject::NoSuchContainer(format!("no bag {world_item_id}")))?;
                Ok(Loc::Container { top, path })
            }
            ContainerId::Floor { x, y, z, squares } => {
                if !self.ground_enabled {
                    return Err(Reject::Unsupported("the ground"));
                }
                let squares = if squares.is_empty() {
                    vec![(*x, *y)]
                } else {
                    squares.clone()
                };
                Ok(Loc::Ground {
                    z: i32::from(*z),
                    squares,
                })
            }
            ContainerId::WorldObject {
                x,
                y,
                z,
                world_item_id,
            } => {
                if !self.ground_enabled {
                    return Err(Reject::Unsupported("the ground"));
                }
                Ok(Loc::WorldItem {
                    x: *x,
                    y: *y,
                    z: i32::from(*z),
                    id: *world_item_id,
                })
            }
            ContainerId::IsoObject { .. } => Err(Reject::Unsupported("moveable objects")),
            ContainerId::DeadBody { x, y, z, index } => Ok(Loc::Container {
                top: TopKey::Corpse(CorpseSquare {
                    x: *x,
                    y: *y,
                    z: i32::from(*z),
                    index: *index,
                }),
                path: Vec::new(),
            }),
            ContainerId::Vehicle {
                x,
                y,
                z,
                vehicle,
                part,
            }
            | ContainerId::ObjectInVehicle {
                x,
                y,
                z,
                vehicle,
                part,
                ..
            } => {
                let current = self
                    .vehicles
                    .get(vehicle)
                    .filter(|current| current.square == [*x, *y, i32::from(*z)])
                    .ok_or_else(|| Reject::NoSuchContainer("vehicle moved or missing".into()))?;
                let (name, _) = current
                    .parts
                    .get(*part as usize)
                    .filter(|(_, spec)| spec.is_some())
                    .ok_or_else(|| Reject::NoSuchContainer("vehicle part container".into()))?;
                let top = TopKey::Vehicle {
                    durable: current.durable,
                    part: name.clone(),
                };
                let path = if let ContainerId::ObjectInVehicle { world_item_id, .. } = id {
                    let TopVal::Container(data) = self.load_top(&top)? else {
                        return Err(Reject::NoSuchContainer("vehicle part".into()));
                    };
                    find_bag_path(&self.catalog, &data.items, *world_item_id)
                        .ok_or_else(|| Reject::NoSuchContainer("vehicle bag".into()))?
                } else {
                    Vec::new()
                };
                Ok(Loc::Container { top, path })
            }
        }
    }

    // ---- loading and writing -------------------------------------------

    fn load_top(&mut self, key: &TopKey) -> Result<TopVal, Reject> {
        if let Some(found) = self.tops.get(key) {
            return Ok(found.clone());
        }
        let mut loaded = match key {
            TopKey::Object {
                x,
                y,
                z,
                object,
                container,
            } => {
                let specs = self.container_specs(*x, *y, *z, *object)?;
                let (kind, capacity) = specs
                    .get(*container as usize)
                    .cloned()
                    .ok_or_else(|| Reject::NoSuchContainer("container index".into()))?;
                self.reconcile_container(key);
                let stored = self.store.get(&store_key(key));
                let data = match stored.as_deref().map(ItemContainerData::decode) {
                    Some(Ok(data)) => data,
                    Some(Err(_)) => {
                        return Err(Reject::Storage(format!("unreadable container {key:?}")))
                    }
                    None => ItemContainerData::new(&kind, capacity),
                };
                TopVal::Container(data)
            }
            TopKey::Built { durable } => {
                let (kind, capacity, scene_loot) = self
                    .built_storage
                    .get(durable)
                    .and_then(|(at, index)| self.built.get(at)?.get(*index))
                    .and_then(|row| row.container.as_ref().map(|(k, c)| (k, c, row.scene_loot)))
                    .ok_or_else(|| {
                        Reject::NoSuchContainer("constructed object container".into())
                    })?;
                let record = self.store.get(&store_key(key));
                let mut data = match record {
                    Some(bytes) => ItemContainerData::decode(&bytes).map_err(|_| {
                        Reject::Storage(format!("unreadable built container {key:?}"))
                    })?,
                    None => ItemContainerData::new(kind, *capacity),
                };
                if matches!(
                    kind.as_str(),
                    "campfire" | "barbecue" | "freezer" | "composter" | "shelter" | "shelves" | "desk"
                        | "counter" | "crate" | "coffin" | "militarylocker" | "locker" | "metal_shelves"
                ) {
                    data.capacity = *capacity;
                    data.explored |= !scene_loot;
                }
                TopVal::Container(data)
            }
            TopKey::Vehicle { durable, part } => {
                let (kind, capacity) = self
                    .vehicles
                    .values()
                    .find(|vehicle| vehicle.durable == *durable)
                    .and_then(|vehicle| vehicle.parts.iter().find(|(name, _)| name == part))
                    .and_then(|(_, spec)| spec.as_ref())
                    .ok_or_else(|| Reject::NoSuchContainer("vehicle part".into()))?;
                let record = self.store.get(&store_key(key));
                let mut data = match record {
                    Some(bytes) => ItemContainerData::decode(&bytes).map_err(|_| {
                        Reject::Storage(format!("unreadable vehicle container {key:?}"))
                    })?,
                    None => ItemContainerData::new(kind, *capacity),
                };
                // Capacity belongs to the current vehicle part. The stored container
                // keeps its contents when a part is damaged or an old save is loaded.
                data.capacity = *capacity;
                TopVal::Container(data)
            }
            TopKey::Player(id) => {
                let stored = self.store.get(&self.player_inventory_key(*id)?);
                let data = match stored.as_deref().map(ItemContainerData::decode) {
                    Some(Ok(data)) => data,
                    Some(Err(_)) => return Err(Reject::Storage("unreadable inventory".into())),
                    None => ItemContainerData::new(PLAYER_INVENTORY_KIND, DEFAULT_CAPACITY),
                };
                TopVal::Container(data)
            }
            TopKey::Corpse(square) => {
                let bytes = self
                    .store
                    .get(&Key::CorpseInventory(*square))
                    .ok_or_else(|| Reject::NoSuchContainer("no such body".into()))?;
                let data = decode_corpse_inventory(&bytes).map_err(|_| {
                    Reject::Storage(format!("unreadable corpse inventory at {square:?}"))
                })?;
                TopVal::Container(data)
            }
            TopKey::Square { x, y, z } => {
                let stored = self.store.get(&Key::FloorItems {
                    x: *x,
                    y: *y,
                    z: *z,
                });
                let items = match stored.as_deref().map(decode_floor) {
                    Some(Some(items)) => items,
                    Some(None) => return Err(Reject::Storage("unreadable floor items".into())),
                    None => Vec::new(),
                };
                TopVal::Square(items)
            }
        };
        match &mut loaded {
            TopVal::Container(container) => container
                .items
                .iter_mut()
                .for_each(|item| self.catalog.normalize_saved_item(item, 32)),
            TopVal::Square(items) => items
                .iter_mut()
                .for_each(|item| self.catalog.normalize_saved_item(&mut item.record, 32)),
        }
        self.remember_ids(&loaded);
        self.index_wet_items_and_alarms(key, &loaded);
        self.tops.insert(key.clone(), loaded.clone());
        Ok(loaded)
    }

    fn sprite_at(&self, x: i32, y: i32, z: i32, object: i16) -> Option<i32> {
        if self.burnt_map_objects.contains(&(x, y, z, object)) {
            return None;
        }
        let square = self.world.square(x, y, z)?;
        usize::try_from(object)
            .ok()
            .and_then(|index| square.sprites.get(index).copied())
    }

    /// A stored container remembers the sprite of the object it was written for.
    /// If the object at that index is now a different one (a game update or a
    /// mod reordered the square's tiles), the items must not silently end up in
    /// the wrong crate: move the record to the object that still has that sprite,
    /// or set it aside in quarantine. **Nothing is deleted.**
    fn reconcile_container(&mut self, key: &TopKey) {
        let TopKey::Object {
            x,
            y,
            z,
            object,
            container,
        } = key
        else {
            return;
        };
        let stored_key = store_key(key);
        let Some(stored_sprite) = self.store.sprite_id(&stored_key) else {
            // No record here. A record written for this very sprite may be
            // sitting under another index of the square, if the tiles were
            // reordered: bring it home.
            self.adopt_stray_container(key);
            return;
        };
        let current = self.sprite_at(*x, *y, *z, *object);
        if current == Some(stored_sprite) {
            return;
        }
        let elsewhere = self.world.square(*x, *y, *z).and_then(|square| {
            square
                .sprites
                .iter()
                .enumerate()
                .map(|(index, sprite)| (index as i16, *sprite))
                .find(|(index, sprite)| *sprite == stored_sprite && index != object)
        });
        if let (Some((index, sprite)), Some(payload)) = (elsewhere, self.store.get(&stored_key)) {
            let target = Key::ObjectContainer {
                x: *x,
                y: *y,
                z: *z,
                object: index,
                container: *container,
            };
            if self.store.get(&target).is_none() {
                let moved = self.store.commit(&[
                    StoreWrite::delete(stored_key.clone()),
                    StoreWrite::put_container(target, payload, sprite),
                ]);
                if moved.is_ok() {
                    eprintln!(
                        "m4: container at ({x},{y},{z}) object {object} moved to object {index}:                          its sprite {stored_sprite} is there now"
                    );
                    return;
                }
            }
        }
        let reason = format!(
            "written for sprite {stored_sprite}; object {object} on ({x},{y},{z}) is now {current:?}"
        );
        eprintln!("m4: quarantining a container: {reason}");
        let _ = self.store.quarantine(&stored_key, &reason);
    }

    fn adopt_stray_container(&mut self, key: &TopKey) {
        let TopKey::Object {
            x,
            y,
            z,
            object,
            container,
        } = key
        else {
            return;
        };
        if self.store.get(&store_key(key)).is_some() {
            return;
        }
        let Some(wanted) = self.sprite_at(*x, *y, *z, *object) else {
            return;
        };
        let Some(square) = self.world.square(*x, *y, *z) else {
            return;
        };
        for index in 0..square.sprites.len() as i16 {
            if index == *object {
                continue;
            }
            let other = Key::ObjectContainer {
                x: *x,
                y: *y,
                z: *z,
                object: index,
                container: *container,
            };
            if self.store.sprite_id(&other) == Some(wanted)
                && square.sprites[index as usize] != wanted
            {
                if let Some(payload) = self.store.get(&other) {
                    let moved = self.store.commit(&[
                        StoreWrite::delete(other),
                        StoreWrite::put_container(store_key(key), payload, wanted),
                    ]);
                    if moved.is_ok() {
                        eprintln!(
                            "m4: container at ({x},{y},{z}) object {index} moved to object {object}:                              its sprite {wanted} is there now"
                        );
                    }
                }
                return;
            }
        }
    }

    fn remember_ids(&mut self, top: &TopVal) {
        let mut ids = Vec::new();
        match top {
            TopVal::Container(data) => collect_ids(&self.catalog, &data.items, &mut ids),
            TopVal::Square(items) => {
                for item in items {
                    collect_ids(&self.catalog, std::slice::from_ref(&item.record), &mut ids);
                }
            }
        }
        self.known_ids.extend(ids);
    }

    fn forget_ids(&mut self, top: &TopVal) {
        let mut ids = Vec::new();
        match top {
            TopVal::Container(data) => collect_ids(&self.catalog, &data.items, &mut ids),
            TopVal::Square(items) => {
                for item in items {
                    collect_ids(&self.catalog, std::slice::from_ref(&item.record), &mut ids);
                }
            }
        }
        for id in ids {
            self.known_ids.remove(&id);
            self.item_infection_power.remove(&id);
            self.item_runtime_weight.remove(&id);
        }
    }

    /// Write `changed` as one batch, then make it the in-memory truth.
    fn write_tops(&mut self, changed: Vec<(TopKey, TopVal)>) -> Result<(), Reject> {
        self.write_tops_with(changed, Vec::new())
    }

    fn container_write(&self, key: &TopKey, disk: Key, data: &ItemContainerData) -> StoreWrite {
        let sprite = match key {
            TopKey::Object { x, y, z, object, .. } => self.sprite_at(*x, *y, *z, *object),
            _ => None,
        };
        match sprite {
            Some(sprite) => StoreWrite::put_container(disk, data.encode(), sprite),
            None => StoreWrite::put(disk, data.encode()),
        }
    }

    fn write_tops_with(
        &mut self,
        changed: Vec<(TopKey, TopVal)>,
        records: Vec<StoreWrite>,
    ) -> Result<(), Reject> {
        let mut batch = Vec::new();
        let mut floor_sites = Vec::new();
        for (key, value) in &changed {
            let store_key = match key {
                TopKey::Player(id) => self.player_inventory_key(*id)?,
                other => store_key(other),
            };
            match value {
                TopVal::Container(data) => {
                    if let TopKey::Player(id) = key {
                        batch.extend(self.reindex_saved_worn(*id, &data.items)?);
                    }
                    batch.push(self.container_write(key, store_key, data));
                }
                TopVal::Square(items) => {
                    let &TopKey::Square { x, y, z } = key else {
                        unreachable!("floor value must have a square key");
                    };
                    let at = (x, y, z);
                    let old = self.floor_items_at(at);
                    let mut layout = self.gate_layout(at);
                    if !layout.is_empty() {
                        let mut changed = false;
                        for (_, _, _, before) in &mut layout {
                            let len = before.len();
                            before.retain(|id| items.iter().any(|item| item.record.id() == *id));
                            changed |= before.len() != len;
                        }
                        if changed {
                            let bytes = serde_json::to_vec(&layout).map_err(|e| Reject::Storage(e.to_string()))?;
                            batch.push(StoreWrite::put(Key::Meta(format!("gate-order/{x}/{y}/{z}")), bytes));
                        }
                    }
                    let has_eggs = self.floor_incubation.stage_square(
                        at,
                        &old,
                        items,
                        &self.catalog,
                        &mut batch,
                    );
                    floor_sites.push((at, has_eggs));
                    batch.push(if items.is_empty() {
                        StoreWrite::delete(store_key)
                    } else {
                        StoreWrite::put(store_key, encode_floor(items))
                    });
                }
            }
        }
        // Explicit model changes, such as a garment unwear, supersede any
        // automatic reindex derived from the old inventory links.
        batch.extend(records);
        self.commit_inventory(batch)?;
        for (at, has_eggs) in floor_sites {
            self.floor_incubation.schedule(at, has_eggs);
        }
        self.install_tops(changed);
        Ok(())
    }

    fn install_tops(&mut self, changed: Vec<(TopKey, TopVal)>) {
        for (key, value) in changed {
            if matches!(&value, TopVal::Container(data) if data.explored) {
                self.refill_pending.remove(&key);
            }
            self.remember_ids(&value);
            if let (TopKey::Player(_), TopVal::Container(data)) = (&key, &value) {
                Self::enqueue_carried_spoilage(
                    &self.catalog,
                    self.floor_food.removal_days(),
                    &mut self.appliance_queue,
                    &key,
                    data,
                );
            }
            if self
                .appliance_food_chunk(&key)
                .is_some_and(|chunk| self.appliance_chunks.contains(&chunk))
            {
                let previous = self.tops.remove(&key);
                self.enqueue_map_food(&key, previous.as_ref(), &value);
            } else {
                if let TopKey::Square { x, y, .. } = &key {
                    if let TopVal::Square(floor) = &value {
                        let old = match self.tops.get(&key) {
                            Some(TopVal::Square(items)) => items.as_slice(),
                            _ => &[],
                        };
                        if self
                            .appliance_chunks
                            .contains(&(x.div_euclid(8), y.div_euclid(8)))
                        {
                            let previous = self.ground_process_food_ids(old);
                            let current = self.ground_process_food_ids(floor);
                            for &id in current.difference(&previous) {
                                self.appliance_queue
                                    .entry(key.clone())
                                    .or_default()
                                    .entry(id)
                                    .or_default();
                            }
                        }
                    }
                }
                if let Some(states) = self.appliance_queue.get_mut(&key) {
                    let mut present = HashSet::new();
                    value.visit_food(&self.catalog, |id, _| {
                        present.insert(id);
                    });
                    states.retain(|id, _| present.contains(id));
                }
            }
            self.index_wet_items_and_alarms(&key, &value);
            self.tops.insert(key, value);
        }
    }

    fn allocator_write(&self) -> StoreWrite {
        StoreWrite::put(Key::Meta(ITEM_ID_RNG_KEY.to_owned()), self.id_rng.state().to_vec())
    }

    fn commit_inventory(&mut self, mut batch: Vec<StoreWrite>) -> Result<(), Reject> {
        if batch.is_empty() {
            return Ok(());
        }
        // Save the allocator alongside the items it minted so a restart does
        // not start allocating from the same sequence again.
        batch.push(self.allocator_write());
        self.store
            .commit(&batch)
            .map_err(|error| Reject::Storage(error.to_string()))
    }

    // ---- listing and moving --------------------------------------------

    fn list(&mut self, loc: &Loc) -> Result<Vec<ItemRecord>, Reject> {
        let mut work = Work::default();
        self.stage(&mut work, loc)?;
        work.items(&self.catalog, loc)
    }

    /// Load the tops `loc` touches into `work`.
    fn stage(&mut self, work: &mut Work, loc: &Loc) -> Result<(), Reject> {
        let keys: Vec<TopKey> = match loc {
            Loc::Container { top, .. } => vec![top.clone()],
            Loc::Ground { z, squares } => squares
                .iter()
                .map(|(x, y)| TopKey::Square {
                    x: *x,
                    y: *y,
                    z: *z,
                })
                .collect(),
            Loc::WorldItem { x, y, z, .. } => vec![TopKey::Square {
                x: *x,
                y: *y,
                z: *z,
            }],
        };
        for key in keys {
            if let std::collections::hash_map::Entry::Vacant(slot) = work.tops.entry(key.clone()) {
                slot.insert(self.load_top(&key)?);
            }
        }
        Ok(())
    }

    /// Check and apply `entries` to copies of the containers they touch. With
    /// `commit` the copies are written and become the model; without it this is a
    /// dry run that says whether the move would succeed.
    ///
    /// `pending` is what other accepted transactions are already moving.
    pub fn apply(
        &mut self,
        entries: &[Move],
        pending: &[Move],
        commit: bool,
    ) -> Result<Vec<Notice>, Reject> {
        self.apply_moves(entries, pending, commit, Vec::new(), |_, _, _, _| Ok(()))
    }

    /// Commit a validated move batch and its dependent records in one store write.
    pub(crate) fn commit_moves(
        &mut self,
        entries: &[Move],
        pending: &[Move],
        records: Vec<StoreWrite>,
        update_item: impl FnMut(
            &Move,
            &mut ItemRecord,
            &ItemCatalog,
            Option<[i32; 3]>,
        ) -> Result<(), Reject>,
    ) -> Result<Vec<Notice>, Reject> {
        self.apply_moves(entries, pending, true, records, update_item)
    }

    fn apply_moves(
        &mut self,
        entries: &[Move],
        pending: &[Move],
        commit: bool,
        mut records: Vec<StoreWrite>,
        mut update_item: impl FnMut(
            &Move,
            &mut ItemRecord,
            &ItemCatalog,
            Option<[i32; 3]>,
        ) -> Result<(), Reject>,
    ) -> Result<Vec<Notice>, Reject> {
        let mut work = Work::default();
        let mut notices = Vec::new();
        // Resolve everything first: a bad container rejects the whole transaction.
        let mut resolved = Vec::new();
        for entry in entries {
            let source = self.resolve(&entry.source)?;
            let destination = self.resolve(&entry.destination)?;
            self.stage(&mut work, &source)?;
            self.stage(&mut work, &destination)?;
            resolved.push((entry, source, destination));
        }
        let mut pending_resolved = Vec::new();
        for entry in pending {
            if let (Ok(source), Ok(destination)) = (
                self.resolve(&entry.source),
                self.resolve(&entry.destination),
            ) {
                pending_resolved.push((entry, source, destination));
            }
        }
        let mut aging = self
            .food_clock
            .filter(|_| commit)
            .map(|clock| food_aging::Batch::new(clock, &self.catalog, self.store.as_ref()));
        let mut moved_heat: HashMap<i32, (Option<TopKey>, food_aging::ProcessHeat)> =
            HashMap::new();
        for (entry, source, destination) in &resolved {
            let mut moved = work.take_for_check(&self.catalog, source, entry.item_id)?;
            // The cycle: a bag cannot go into itself or anything inside it.
            if self.catalog.is_bag(&moved.record) && destination.inside(moved.record.id()) {
                return Err(Reject::ContainerInsideItself);
            }
            if matches!(source, Loc::Ground { .. })
                && moved.floor_offset.is_none()
                && entry.item_id != -1
            {
                return Err(Reject::NotOnTheFloor);
            }
            // Another transaction is already moving it, or its bag, or filling
            // what it would go into.
            let id = moved.record.id();
            for (other, other_source, other_destination) in &pending_resolved {
                if other.item_id != -1 && other.item_id == id {
                    return Err(Reject::Busy);
                }
                if source.inside(other.item_id) && other.item_id != -1 {
                    return Err(Reject::Busy);
                }
                if destination.inside(other.item_id) && other.item_id != -1 {
                    return Err(Reject::Busy);
                }
                if other_source.inside(id) || other_destination.inside(id) {
                    return Err(Reject::Busy);
                }
            }
            let floor = moved.floor_at.map(|(x, y, z, _)| [x, y, z]);
            update_item(entry, &mut moved.record, &self.catalog, floor)?;
            // DrainableComboItem.update switches a light off when it leaves
            // the hand or attachment. Commit that state with the transfer.
            if matches!(entry.source, ContainerId::PlayerInventory { .. })
                && entry.source != entry.destination
                && moved.record.activated()
                && self.catalog.info(moved.record.registry_id()).is_some_and(|info| {
                    info.script.kind == "drainable" && info.script.activated_item
                })
            {
                moved.record = moved.record.with_activated_state(false).ok_or(Reject::NotInSource)?;
            }
            let weight = self.catalog.weight(&moved.record);
            let queued: f32 = pending_resolved
                .iter()
                .filter(|(_, _, other_destination)| other_destination == destination)
                .map(|(other, other_source, _)| {
                    work.peek_weight(&self.catalog, other_source, other.item_id)
                })
                .sum();
            work.check_room(&self.catalog, destination, weight + queued, &moved.record)?;
            work.take(&self.catalog, source, entry.item_id)?;
            // Transaction.process marks the source, never the destination.
            if let Loc::Container { top: top @ TopKey::Object { .. }, path } = source {
                if path.is_empty() {
                    if let TopVal::Container(data) = work.top_mut(top)? {
                        data.explored = true;
                        data.has_been_looted = true;
                    }
                }
            }
            // Hotbar metadata is for the former owner's top-level inventory.
            if source != destination
                && moved.record.attachment().is_some_and(|attachment| {
                    attachment != nec_proto::item::ItemAttachment::default()
                })
            {
                moved.record = moved
                    .record
                    .with_attachment(&nec_proto::item::ItemAttachment::default())
                    .ok_or_else(|| Reject::Unsupported("unreadable hotbar item".into()))?;
            }
            if let Some(aging) = &mut aging {
                let source_storage = self.loc_food_storage(source);
                let destination_storage = self.loc_food_storage(destination);
                let source_top = self.food_process_root(source);
                let destination_top = self.food_process_root(destination);
                let previous = moved_heat.get(&id).map(|(_, heat)| *heat).or_else(|| {
                    source_top
                        .as_ref()
                        .and_then(|top| self.appliance_queue.get(top)?.get(&id).copied())
                });
                let cooking = (previous.is_some_and(|state| state.cooking)
                    || food_aging::has_cooking_heat(&moved.record)
                    || source_top.as_ref().is_some_and(|top| self.map_cooking_container(top).is_some())
                    || destination_top.as_ref().is_some_and(|top| self.map_cooking_container(top).is_some()))
                    && food_aging::can_process_cooking(&self.catalog, &moved.record);
                if (source_top.is_some() || destination_top.is_some())
                    && (cooking || food_aging::can_process_appliance(&self.catalog, &moved.record))
                {
                    let mut heat = previous.unwrap_or_else(|| {
                        let mut state = food_aging::ProcessHeat::default();
                        state.queued = false;
                        state
                    });
                    if cooking {
                        heat.cooking = true;
                        aging.move_cooking_food(&mut moved.record, source_storage, destination_storage)?;
                    } else if let Some(now) = self.appliance_transfer_time {
                        aging.move_appliance_food(
                            &mut moved.record,
                            source_storage,
                            destination_storage,
                            &mut heat,
                            now,
                        )?;
                    } else {
                        aging.set_move_appliance_source(
                            self.active_map_food_container(source).map(|_| heat.queued),
                        );
                        aging.apply(
                            &mut moved.record,
                            &mut |_, depth| Some(source_storage.source_at(depth)),
                            destination_storage,
                            &mut |_| {},
                        )?;
                    }
                    heat.queued = destination_top.is_some()
                        && (cooking || !matches!(destination, Loc::Ground { .. })
                            || food_aging::active_spoilage_food(
                                &self.catalog,
                                &moved.record,
                                self.floor_food.removal_days(),
                            ));
                    moved_heat.insert(id, (destination_top, heat));
                } else {
                    // A bag's removal hook samples its children without
                    // invoking each child's real-time temperature update.
                    aging.set_move_appliance_source(
                        self.active_map_food_container(source)
                            .filter(|_| self.catalog.is_bag(&moved.record))
                            .map(|_| false),
                    );
                    if self.catalog.is_bag(&moved.record) {
                        let left_world = moved.floor_at.is_some();
                        let enters_world = matches!(destination, Loc::Ground { .. });
                        food_aging::visit_food(
                            &self.catalog,
                            std::slice::from_ref(&moved.record),
                            0,
                            &mut |record, depth| {
                                let food = record.id();
                                let state =
                                    moved_heat.get(&food).map(|(_, heat)| *heat).or_else(|| {
                                        source_top.as_ref().and_then(|top| {
                                            self.appliance_queue.get(top)?.get(&food).copied()
                                        })
                                    });
                                if let Some(mut heat) = state.or_else(|| {
                                    (depth == 1 && enters_world && destination_top.is_some())
                                        .then(food_aging::ProcessHeat::default)
                                }) {
                                    if heat.queued {
                                        aging.keep_queued_child(food);
                                    }
                                    if depth == 1 && (left_world || enters_world) {
                                        heat.queued = enters_world;
                                    }
                                    if matches!(destination_top, Some(TopKey::Player(_))) {
                                        heat.queued |= food_aging::active_spoilage_food(
                                            &self.catalog,
                                            record,
                                            self.floor_food.removal_days(),
                                        );
                                    }
                                    moved_heat.insert(food, (destination_top.clone(), heat));
                                }
                            },
                        );
                    }
                    aging.apply(
                        &mut moved.record,
                        &mut |_, depth| Some(source_storage.source_at(depth)),
                        destination_storage,
                        &mut |_| {},
                    )?;
                    moved_heat.remove(&id);
                }
            }
            let offset = entry.offset.unwrap_or((0.5, 0.5, 0.0));
            // Where on the ground the item is about to go, if it goes there.
            let landing = match destination {
                Loc::Ground { z, squares } => {
                    let (x, y) = squares[0];
                    let objects = self.ground_objects(x, y, *z).ok_or_else(|| {
                        Reject::NoSuchContainer(format!("no map square ({x},{y},{z})"))
                    })?;
                    self.catalog.materialize_ground_fluid(&mut moved.record);
                    let panels = self.gate_layout((x, y, *z)).len();
                    Some((x, y, *z, objects + panels + work.items_on_square(x, y, *z)))
                }
                _ => None,
            };
            work.put(false, self.world_hours(), &self.catalog, destination, moved.record.clone(), offset)?;
            match moved.floor_at {
                // It was lying on the ground: the clients lose that object.
                Some((x, y, z, position)) => {
                    let panels = self.gate_layout((x, y, z)).iter()
                        .filter(|(_, _, _, before)| !before.contains(&moved.record.id())).count();
                    let objects = self.ground_objects(x, y, z).unwrap_or(0) + panels;
                    notices.push(Notice {
                        audience: Audience::Near { x, y },
                        change: Change::GroundRemove {
                            x,
                            y,
                            z,
                            index: (objects + position) as i16,
                        },
                    });
                }
                None => notices.push(Notice {
                    audience: audience_of(&entry.source),
                    change: Change::Remove {
                        container: entry.source.clone(),
                        ids: vec![moved.record.id()],
                    },
                }),
            }
            match landing {
                Some((x, y, z, index)) => notices.push(Notice {
                    audience: Audience::Near { x, y },
                    change: Change::GroundAdd {
                        x,
                        y,
                        z,
                        index: index as i32,
                        offset,
                        item: moved.record,
                    },
                }),
                None => notices.push(Notice {
                    audience: audience_of(&entry.destination),
                    change: Change::Add {
                        container: entry.destination.clone(),
                        items: vec![moved.record],
                    },
                }),
            }
        }
        if commit {
            let changed: Vec<(TopKey, TopVal)> = work.changed();
            if let Some(aging) = aging {
                records.extend(aging.writes());
            }
            self.write_tops_with(changed, records)?;
            for (id, (top, state)) in moved_heat {
                if let Some(top) = top.filter(|top| {
                    let mut found = false;
                    if let Some(value) = self.tops.get(top) {
                        value.visit_food(&self.catalog, |food, _| found |= food == id);
                    }
                    found
                }) {
                    self.appliance_queue
                        .entry(top)
                        .or_default()
                        .insert(id, state);
                }
            }
        }
        Ok(notices)
    }
}

/// The world's loot seed, written **before** any container is filled: if the
/// store has one it wins; otherwise `wanted` is stored (durably) and returned. A
/// crash can therefore never leave filled containers whose seed is not on disk.
pub fn persisted_seed(store: &mut dyn Store, wanted: u64) -> io::Result<u64> {
    if let Some(stored) = store.meta("loot_seed") {
        if let Ok(bytes) = <[u8; 8]>::try_from(stored.as_slice()) {
            return Ok(u64::from_be_bytes(bytes));
        }
    }
    store.set_meta("loot_seed", &wanted.to_be_bytes())?;
    Ok(wanted)
}

/// One item moving between two containers.
#[derive(Debug, Clone, PartialEq)]
pub struct Move {
    /// `-1` moves the world item the source names.
    pub item_id: i32,
    pub source: ContainerId,
    pub destination: ContainerId,
    pub offset: Option<(f32, f32, f32)>,
}

fn copy_replacement_condition(source: &ItemRecord, origin: &ItemInfo, item: &mut ItemRecord, target: &ItemInfo) {
    let from_max = origin.script.condition_max.max(1);
    let condition = source.condition().unwrap_or(from_max);
    let to_max = target.script.condition_max;
    let condition = (f32::from(condition) / f32::from(from_max) * f32::from(to_max)) as u8;
    if condition != to_max {
        item.set_condition(condition).expect("new item accepts its condition");
    }
    if source.favorite() {
        *item = item.with_favorite().expect("new item accepts its favorite flag");
    }
}

fn audience_of(id: &ContainerId) -> Audience {
    match id {
        ContainerId::PlayerInventory { player }
        | ContainerId::InventoryContainer { player, .. } => Audience::Player(*player),
        ContainerId::DeadBody { x, y, .. }
        | ContainerId::WorldObject { x, y, .. }
        | ContainerId::IsoObject { x, y, .. }
        | ContainerId::ObjectContainer { x, y, .. }
        | ContainerId::ObjectInVehicle { x, y, .. }
        | ContainerId::Vehicle { x, y, .. }
        | ContainerId::Floor { x, y, .. } => Audience::Near { x: *x, y: *y },
        ContainerId::Undefined => Audience::Near { x: 0, y: 0 },
    }
}

impl TopVal {
    fn process_food(
        &mut self,
        batch: &mut food_aging::Batch<'_>,
        location: FoodLocation,
        states: &mut HashMap<i32, food_aging::ProcessHeat>,
        now: u64,
        container: Option<&ContainerId>,
    ) -> Result<bool, Reject> {
        let mut changed = false;
        match self {
            Self::Container(data) => {
                for item in &mut data.items {
                    changed |= batch.process_tree(item, location, states, now, 0, container)?;
                }
            }
            Self::Square(items) => {
                for item in items {
                    changed |= batch.process_tree(&mut item.record, location, states, now, 0, container)?;
                }
            }
        }
        Ok(changed)
    }

    fn visit_food(&self, catalog: &ItemCatalog, mut visit: impl FnMut(i32, usize)) {
        let mut visit = |item: &ItemRecord, depth| visit(item.id(), depth);
        match self {
            Self::Container(data) => food_aging::visit_food(catalog, &data.items, 0, &mut visit),
            Self::Square(items) => {
                for item in items {
                    food_aging::visit_food(
                        catalog,
                        std::slice::from_ref(&item.record),
                        0,
                        &mut visit,
                    );
                }
            }
        }
    }

    fn age_food(
        &mut self,
        batch: &mut food_aging::Batch<'_>,
        source: &mut impl FnMut(i32, usize) -> Option<Option<FoodStorage>>,
        destination: FoodLocation,
        updated: &mut impl FnMut(&ItemRecord),
    ) -> Result<bool, Reject> {
        let mut changed = false;
        match self {
            Self::Container(data) => {
                for item in &mut data.items {
                    changed |= batch.apply(item, source, destination, updated)?;
                }
            }
            Self::Square(items) => {
                for item in items {
                    changed |= batch.apply(&mut item.record, source, destination, updated)?;
                }
            }
        }
        Ok(changed)
    }
}

impl Loc {
    fn is_carried(&self) -> bool {
        matches!(
            self,
            Self::Container {
                top: TopKey::Player(_),
                ..
            }
        )
    }

    /// Whether this container is the bag `id` or inside it.
    fn inside(&self, id: i32) -> bool {
        match self {
            Loc::Container { path, .. } => path.contains(&id),
            Loc::WorldItem { id: world_id, .. } => *world_id == id,
            Loc::Ground { .. } => false,
        }
    }
}

struct Taken {
    record: ItemRecord,
    /// Set when the item came off the ground.
    floor_offset: Option<(f32, f32, f32)>,
    /// Where on the ground it was: the square and its position in the square's
    /// list of items.
    floor_at: Option<(i32, i32, i32, usize)>,
}

/// Copies of the containers a transaction touches.
#[derive(Default)]
struct Work {
    tops: HashMap<TopKey, TopVal>,
    dirty: HashSet<TopKey>,
}

impl Work {
    fn changed(&self) -> Vec<(TopKey, TopVal)> {
        self.dirty
            .iter()
            .filter_map(|key| self.tops.get(key).map(|value| (key.clone(), value.clone())))
            .collect()
    }

    fn items(&self, catalog: &ItemCatalog, loc: &Loc) -> Result<Vec<ItemRecord>, Reject> {
        match loc {
            Loc::Container { top, path } => {
                let TopVal::Container(data) = self.top(top)? else {
                    return Err(Reject::NoSuchContainer("container".into()));
                };
                let mut found = None;
                nested(catalog, &data.items, path, &mut |items| {
                    found = Some(items.to_vec());
                });
                found.ok_or_else(|| Reject::NoSuchContainer("bag".into()))
            }
            Loc::Ground { z, squares } => {
                let mut out = Vec::new();
                for (x, y) in squares {
                    if let TopVal::Square(items) = self.top(&TopKey::Square {
                        x: *x,
                        y: *y,
                        z: *z,
                    })? {
                        out.extend(items.iter().map(|item| item.record.clone()));
                    }
                }
                Ok(out)
            }
            Loc::WorldItem { x, y, z, id } => {
                let TopVal::Square(items) = self.top(&TopKey::Square {
                    x: *x,
                    y: *y,
                    z: *z,
                })?
                else {
                    return Err(Reject::NoSuchContainer("square".into()));
                };
                let item = items
                    .iter()
                    .find(|item| item.record.id() == *id)
                    .ok_or_else(|| Reject::NoSuchContainer(format!("no world item {id}")))?;
                match item.record.bag() {
                    Some(tail) if catalog.is_bag(&item.record) => Ok(tail.contents.items),
                    _ => Ok(vec![item.record.clone()]),
                }
            }
        }
    }

    /// How many items lie on square `(x, y, z)` in this working set.
    fn items_on_square(&self, x: i32, y: i32, z: i32) -> usize {
        match self.tops.get(&TopKey::Square { x, y, z }) {
            Some(TopVal::Square(items)) => items.len(),
            _ => 0,
        }
    }

    fn top(&self, key: &TopKey) -> Result<&TopVal, Reject> {
        self.tops
            .get(key)
            .ok_or_else(|| Reject::NoSuchContainer(format!("{key:?}")))
    }

    fn top_mut(&mut self, key: &TopKey) -> Result<&mut TopVal, Reject> {
        self.dirty.insert(key.clone());
        self.tops
            .get_mut(key)
            .ok_or_else(|| Reject::NoSuchContainer(format!("{key:?}")))
    }

    /// Find the item without removing it.
    fn take_for_check(
        &self,
        catalog: &ItemCatalog,
        loc: &Loc,
        item_id: i32,
    ) -> Result<Taken, Reject> {
        let mut scratch = Work {
            tops: self.tops.clone(),
            dirty: HashSet::new(),
        };
        scratch.take(catalog, loc, item_id)
    }

    fn peek_weight(&self, catalog: &ItemCatalog, loc: &Loc, item_id: i32) -> f32 {
        self.take_for_check(catalog, loc, item_id)
            .map_or(0.0, |taken| catalog.weight(&taken.record))
    }

    fn take(&mut self, catalog: &ItemCatalog, loc: &Loc, item_id: i32) -> Result<Taken, Reject> {
        match loc {
            Loc::Container { top, path } => {
                let TopVal::Container(data) = self.top_mut(top)? else {
                    return Err(Reject::NoSuchContainer("container".into()));
                };
                let mut taken = None;
                let mut records = std::mem::take(&mut data.items);
                nested_mut(catalog, &mut records, path, &mut |items| {
                    if let Some(position) = items.iter().position(|item| item.id() == item_id) {
                        taken = Some(items.remove(position));
                    }
                })
                .ok_or_else(|| Reject::NoSuchContainer("bag".into()))?;
                let TopVal::Container(data) = self.top_mut(top)? else {
                    unreachable!("checked above")
                };
                data.items = records;
                taken
                    .map(|record| Taken {
                        record,
                        floor_offset: None,
                        floor_at: None,
                    })
                    .ok_or(Reject::NotInSource)
            }
            Loc::Ground { z, squares } => {
                for (x, y) in squares {
                    let key = TopKey::Square {
                        x: *x,
                        y: *y,
                        z: *z,
                    };
                    let TopVal::Square(items) = self.top(&key)? else {
                        continue;
                    };
                    if let Some(position) =
                        items.iter().position(|item| item.record.id() == item_id)
                    {
                        let TopVal::Square(items) = self.top_mut(&key)? else {
                            unreachable!("checked above")
                        };
                        let item = items.remove(position);
                        return Ok(Taken {
                            record: item.record,
                            floor_offset: Some(item.offset),
                            floor_at: Some((*x, *y, *z, position)),
                        });
                    }
                }
                Err(Reject::NotOnTheFloor)
            }
            Loc::WorldItem { x, y, z, id } => {
                let key = TopKey::Square {
                    x: *x,
                    y: *y,
                    z: *z,
                };
                let TopVal::Square(items) = self.top(&key)? else {
                    return Err(Reject::NotOnTheFloor);
                };
                let position = items
                    .iter()
                    .position(|item| item.record.id() == *id)
                    .ok_or(Reject::NotOnTheFloor)?;
                let is_bag = catalog.is_bag(&items[position].record);
                if !is_bag && item_id != -1 && item_id != *id {
                    return Err(Reject::NotOnTheFloor);
                }
                if item_id == -1 || (!is_bag && item_id == *id) {
                    let TopVal::Square(items) = self.top_mut(&key)? else {
                        unreachable!("checked above")
                    };
                    let item = items.remove(position);
                    return Ok(Taken {
                        record: item.record,
                        floor_offset: Some(item.offset),
                        floor_at: Some((*x, *y, *z, position)),
                    });
                }
                // An item inside a bag that lies on the ground.
                let TopVal::Square(items) = self.top_mut(&key)? else {
                    unreachable!("checked above")
                };
                let bag_record = items[position].record.clone();
                let mut tail = bag_record.bag().ok_or(Reject::NotInSource)?;
                let at = tail
                    .contents
                    .items
                    .iter()
                    .position(|item| item.id() == item_id)
                    .ok_or(Reject::NotInSource)?;
                let record = tail.contents.items.remove(at);
                items[position].record = bag_record.with_bag(&tail).ok_or(Reject::NotInSource)?;
                Ok(Taken {
                    record,
                    floor_offset: None,
                    floor_at: None,
                })
            }
        }
    }

    /// Whether `weight` more fits in `loc`: the capacity rule of
    /// `TransactionManager.isConsistent`. A character's own inventory has no
    /// limit here (the reference limits it by carry weight, not by capacity).
    fn check_room(
        &self,
        catalog: &ItemCatalog,
        loc: &Loc,
        weight: f32,
        moved: &ItemRecord,
    ) -> Result<(), Reject> {
        // The stock transaction checks the bag's Lua predicate separately
        // from the weight limit, including for bags dropped on the floor.
        let bag_registry = match loc {
            Loc::Container { top, path } if !path.is_empty() => {
                let TopVal::Container(data) = self.top(top)? else {
                    return Err(Reject::NoSuchContainer("container".into()));
                };
                let (id, parents) = path.split_last().unwrap();
                let mut registry = None;
                nested(catalog, &data.items, parents, &mut |items| {
                    registry = items.iter().find(|i| i.id() == *id).map(ItemRecord::registry_id);
                });
                registry
            }
            Loc::WorldItem { x, y, z, id } => {
                let TopVal::Square(items) = self.top(&TopKey::Square { x: *x, y: *y, z: *z })? else {
                    return Err(Reject::NoSuchContainer("square".into()));
                };
                items.iter().find(|i| i.record.id() == *id).map(|i| i.record.registry_id())
            }
            _ => None,
        };
        let filter = bag_registry.and_then(|id| catalog.info(id))
            .and_then(|bag| bag.script.accept_item_function.as_deref());
        let tagged = |tag: &str| catalog.info(moved.registry_id())
            .is_some_and(|item| item.script.tags.iter().any(|t| t == tag));
        let allowed = match filter {
            Some("AcceptItemFunction.HolsterShoulder") => {
                tagged("base:pistolmagazine") && self.items(catalog, loc)?.len() < 2
            }
            Some("AcceptItemFunction.AmmoStrap_Bullets") => {
                tagged("base:ammo") && !tagged("base:shotgunshell")
            }
            Some("AcceptItemFunction.AmmoStrap_Shells") => tagged("base:shotgunshell"),
            _ => true,
        };
        if !allowed {
            return Err(Reject::Unsupported("item rejected by bag filter"));
        }
        let (capacity, used, duplicate) = match loc {
            Loc::Container { top, path } => {
                if matches!(top, TopKey::Player(_)) && path.is_empty() {
                    let items = self.items(catalog, loc)?;
                    let duplicate = items.iter().any(|item| item.id() == moved.id());
                    return if duplicate {
                        Err(Reject::DuplicateId)
                    } else {
                        Ok(())
                    };
                }
                let items = self.items(catalog, loc)?;
                let capacity = self.capacity_of(loc)?;
                (
                    capacity,
                    catalog.contents_weight(&items),
                    items.iter().any(|item| item.id() == moved.id()),
                )
            }
            Loc::Ground { .. } => {
                let items = self.items(catalog, loc)?;
                (
                    FLOOR_CAPACITY,
                    catalog.contents_weight(&items),
                    items.iter().any(|item| item.id() == moved.id()),
                )
            }
            Loc::WorldItem { .. } => {
                let items = self.items(catalog, loc)?;
                let capacity = self.capacity_of(loc)?;
                (
                    capacity,
                    catalog.contents_weight(&items),
                    items.iter().any(|item| item.id() == moved.id()),
                )
            }
        };
        if duplicate {
            return Err(Reject::DuplicateId);
        }
        if used + weight > capacity {
            return Err(Reject::NoRoom);
        }
        Ok(())
    }

    /// `ItemContainer.getCapacity`: a bag's capacity is capped at 50, anything
    /// else at 100.
    fn capacity_of(&self, loc: &Loc) -> Result<f32, Reject> {
        let capacity = match loc {
            Loc::Container { top, path } => {
                let TopVal::Container(data) = self.top(top)? else {
                    return Err(Reject::NoSuchContainer("container".into()));
                };
                if path.is_empty() {
                    data.capacity.min(100)
                } else {
                    let mut found = 0;
                    walk_bags(&data.items, path, &mut |tail| {
                        found = tail.contents.capacity
                    });
                    found.min(50)
                }
            }
            Loc::WorldItem { x, y, z, id } => {
                let TopVal::Square(items) = self.top(&TopKey::Square {
                    x: *x,
                    y: *y,
                    z: *z,
                })?
                else {
                    return Err(Reject::NoSuchContainer("square".into()));
                };
                let tail = items
                    .iter()
                    .find(|item| item.record.id() == *id)
                    .and_then(|item| item.record.bag())
                    .ok_or(Reject::Unsupported("a loose world item as a container"))?;
                tail.contents.capacity.min(50)
            }
            Loc::Ground { .. } => FLOOR_CAPACITY as i32,
        };
        Ok(capacity as f32)
    }

    fn put(
        &mut self,
        ignore_remove_sandbox: bool,
        world_hours: f64,
        catalog: &ItemCatalog,
        loc: &Loc,
        record: ItemRecord,
        offset: (f32, f32, f32),
    ) -> Result<(), Reject> {
        match loc {
            Loc::Container { top, path } => {
                let TopVal::Container(data) = self.top_mut(top)? else {
                    return Err(Reject::NoSuchContainer("container".into()));
                };
                let mut records = std::mem::take(&mut data.items);
                let mut done = false;
                let result = nested_mut(catalog, &mut records, path, &mut |items| {
                    if items.iter().all(|item| item.id() != record.id()) {
                        items.push(record.clone());
                        done = true;
                    }
                });
                let TopVal::Container(data) = self.top_mut(top)? else {
                    unreachable!("checked above")
                };
                data.items = records;
                result.ok_or_else(|| Reject::NoSuchContainer("bag".into()))?;
                done.then_some(()).ok_or(Reject::DuplicateId)
            }
            Loc::Ground { z, squares } => {
                let (x, y) = squares[0];
                let key = TopKey::Square { x, y, z: *z };
                let TopVal::Square(items) = self.top_mut(&key)? else {
                    return Err(Reject::NoSuchContainer("square".into()));
                };
                items.push(FloorItem { record, offset, drop_time: Some(world_hours), ignore_remove_sandbox });
                Ok(())
            }
            Loc::WorldItem { x, y, z, id } => {
                let key = TopKey::Square {
                    x: *x,
                    y: *y,
                    z: *z,
                };
                let TopVal::Square(items) = self.top_mut(&key)? else {
                    return Err(Reject::NoSuchContainer("square".into()));
                };
                let item = items
                    .iter_mut()
                    .find(|item| item.record.id() == *id)
                    .ok_or(Reject::NotOnTheFloor)?;
                let mut tail = item
                    .record
                    .bag()
                    .ok_or(Reject::Unsupported("a loose world item as a container"))?;
                tail.contents.items.push(record);
                item.record = item.record.with_bag(&tail).ok_or(Reject::NotInSource)?;
                Ok(())
            }
        }
    }
}

/// Run `f` on the item list reached by opening the bags in `path`, read-only.
fn nested(
    catalog: &ItemCatalog,
    records: &[ItemRecord],
    path: &[i32],
    f: &mut dyn FnMut(&[ItemRecord]),
) -> Option<()> {
    match path.split_first() {
        None => {
            f(records);
            Some(())
        }
        Some((bag_id, rest)) => {
            let record = records.iter().find(|item| item.id() == *bag_id)?;
            if !catalog.is_bag(record) {
                return None;
            }
            let tail = record.bag()?;
            nested(catalog, &tail.contents.items, rest, f)
        }
    }
}

/// Run `f` on the item list reached by opening the bags in `path`, and write the
/// changed bags back into their parents.
fn nested_mut(
    catalog: &ItemCatalog,
    records: &mut Vec<ItemRecord>,
    path: &[i32],
    f: &mut dyn FnMut(&mut Vec<ItemRecord>),
) -> Option<()> {
    match path.split_first() {
        None => {
            f(records);
            Some(())
        }
        Some((bag_id, rest)) => {
            let position = records.iter().position(|item| item.id() == *bag_id)?;
            if !catalog.is_bag(&records[position]) {
                return None;
            }
            let mut tail: BagTail = records[position].bag()?;
            nested_mut(catalog, &mut tail.contents.items, rest, f)?;
            records[position] = records[position].with_bag(&tail)?;
            Some(())
        }
    }
}

fn walk_bags(records: &[ItemRecord], path: &[i32], f: &mut dyn FnMut(&BagTail)) {
    let Some((bag_id, rest)) = path.split_first() else {
        return;
    };
    let Some(tail) = records
        .iter()
        .find(|item| item.id() == *bag_id)
        .and_then(ItemRecord::bag)
    else {
        return;
    };
    if rest.is_empty() {
        f(&tail);
    } else {
        walk_bags(&tail.contents.items, rest, f);
    }
}

/// The ids of the bags to open to reach the bag `target` (itself included last),
/// searching depth first: `ItemContainer.getItemWithIDRecursiv`.
fn find_bag_path(catalog: &ItemCatalog, records: &[ItemRecord], target: i32) -> Option<Vec<i32>> {
    for record in records {
        if record.id() == target {
            return catalog.is_bag(record).then(|| vec![target]);
        }
        if catalog.is_bag(record) {
            if let Some(tail) = record.bag() {
                if let Some(mut path) = find_bag_path(catalog, &tail.contents.items, target) {
                    path.insert(0, record.id());
                    return Some(path);
                }
            }
        }
    }
    None
}

fn collect_ids(catalog: &ItemCatalog, records: &[ItemRecord], out: &mut Vec<i32>) {
    for record in records {
        out.push(record.id());
        match catalog
            .info(record.registry_id())
            .map(|info| info.script.kind.as_str())
        {
            Some("weapon") => {
                if let Some(weapon) = record.weapon() {
                    out.extend(weapon.attachments.iter().map(ItemRecord::id));
                }
            }
            Some("container") | None => {
                if let Some(tail) = record.bag() {
                    collect_ids(catalog, &tail.contents.items, out);
                }
            }
            _ => {}
        }
    }
}

/// `InventoryItemFactory`: `Rand.Next(2146250223) + 1233423`, retried until the id
/// is not one the server already knows or has just minted for this container. A
/// collision with an item in a container that is not loaded cannot be seen; a
/// collision *inside one container* is what the client merges, and that cannot
/// happen here.
fn fresh_id(rng: &mut Rng, known: &HashSet<i32>, minted: &[i32], local: &[ItemRecord]) -> i32 {
    loop {
        let id = (rng.next_u64() % 2_146_250_223) as i32 + 1_233_423;
        if !known.contains(&id) && !minted.contains(&id) && local.iter().all(|item| item.id() != id)
        {
            return id;
        }
    }
}

fn store_key(key: &TopKey) -> Key {
    match key {
        TopKey::Object {
            x,
            y,
            z,
            object,
            container,
        } => Key::ObjectContainer {
            x: *x,
            y: *y,
            z: *z,
            object: *object,
            container: *container,
        },
        TopKey::Square { x, y, z } => Key::FloorItems {
            x: *x,
            y: *y,
            z: *z,
        },
        TopKey::Player(_) => unreachable!("a player's key needs the player's name"),
        TopKey::Corpse(square) => Key::CorpseInventory(*square),
        TopKey::Built { durable } => Key::Meta(format!("m8:built-container:{durable}")),
        TopKey::Vehicle { durable, part } => {
            Key::Meta(format!("m8:vehicle-container:{durable}:{part}"))
        }
    }
}

/// Per square: u16 count, then three f32 offsets, flagged length,
/// optional f64 world age and the item bytes. Legacy lengths may have
/// just the story bit. Item records are bounded far below 1 GiB.
const HAS_DROP_TIME: u32 = 1 << 30;
const IGNORE_REMOVE_SANDBOX: u32 = 1 << 31;

fn encode_floor(items: &[FloorItem]) -> Vec<u8> {
    let mut out = (items.len() as u16).to_be_bytes().to_vec();
    for item in items {
        for part in [item.offset.0, item.offset.1, item.offset.2] {
            out.extend_from_slice(&part.to_be_bytes());
        }
        let mut flag = if item.ignore_remove_sandbox { IGNORE_REMOVE_SANDBOX } else { 0 };
        if item.drop_time.is_some() {
            flag |= HAS_DROP_TIME;
        }
        out.extend_from_slice(&((item.record.as_bytes().len() as u32) | flag).to_be_bytes());
        if let Some(hours) = item.drop_time {
            out.extend_from_slice(&hours.to_be_bytes());
        }
        out.extend_from_slice(item.record.as_bytes());
    }
    out
}

fn decode_floor(bytes: &[u8]) -> Option<Vec<FloorItem>> {
    let count = u16::from_be_bytes(bytes.get(..2)?.try_into().ok()?) as usize;
    let mut at = 2;
    let mut items = Vec::new();
    for _ in 0..count {
        let mut offset = [0f32; 3];
        for part in &mut offset {
            *part = f32::from_be_bytes(bytes.get(at..at + 4)?.try_into().ok()?);
            at += 4;
        }
        let header = u32::from_be_bytes(bytes.get(at..at + 4)?.try_into().ok()?);
        let length = (header & !(IGNORE_REMOVE_SANDBOX | HAS_DROP_TIME)) as usize;
        at += 4;
        let drop_time = if header & HAS_DROP_TIME != 0 {
            let hours = f64::from_be_bytes(bytes.get(at..at + 8)?.try_into().ok()?);
            at += 8;
            Some(hours)
        } else {
            None
        };
        let record =
            ItemRecord::from_bytes(bytes.get(at..at.checked_add(length)?)?.to_vec()).ok()?;
        at += length;
        items.push(FloorItem {
            drop_time,
            ignore_remove_sandbox: header & IGNORE_REMOVE_SANDBOX != 0,
            record,
            offset: (offset[0], offset[1], offset[2]),
        });
    }
    (at == bytes.len()).then_some(items)
}
/// A mutation to an item within one container, committed with the affected profiles.
#[derive(Debug, Clone)]
pub struct ItemEdit {
    pub container: ContainerId,
    pub remove: Option<i32>,
    pub insert: Option<ItemRecord>,
}

fn organized_capacity(capacity: f32, organized: Option<bool>) -> f32 {
    match organized {
        Some(true) => (capacity * 1.3).max(capacity + 1.0).floor(),
        Some(false) => (capacity * 0.7).max(1.0).floor(),
        None => capacity,
    }
}

#[cfg(test)]
mod carry_tests {
    use super::*;

    #[test]
    fn story_flag_round_trips_alongside_legacy_floor_records() {
        let ordinary = FloorItem {
            drop_time: None,
            record: crate::fixtures::bag_item(1, 10),
            offset: (0.25, 0.5, 0.75),
            ignore_remove_sandbox: false,
        };
        let mut legacy = vec![0, 1];
        for value in [0.25_f32, 0.5, 0.75] {
            legacy.extend(value.to_be_bytes());
        }
        let bytes = ordinary.record.as_bytes();
        legacy.extend((bytes.len() as u32).to_be_bytes());
        legacy.extend(bytes);
        assert_eq!(encode_floor(std::slice::from_ref(&ordinary)), legacy);
        let mut floor = decode_floor(&legacy).unwrap();
        assert_eq!(floor[0], ordinary);
        floor.push(FloorItem {
            record: crate::fixtures::bag_item(2, 20),
            ignore_remove_sandbox: true,
            ..ordinary
        });
        for i in 0..2 {
            floor.push(FloorItem { drop_time: Some(23.125 + i as f64), ..floor[i].clone() });
        }
        let bytes = encode_floor(&floor);
        assert_eq!(decode_floor(&bytes).unwrap(), floor);
        assert!(decode_floor(&bytes[..bytes.len() - 1]).is_none());
    }

    #[test]
    fn corpse_storage_uses_actor_capacity_and_existing_contents() {
        let mut world = crate::fixtures::World::new();
        let fridge = crate::fixtures::crate_id(0);
        assert!(world.inventory.corpse_storage_fits(&fridge, None, false).unwrap());
        assert!(!world.inventory.corpse_storage_fits(&fridge, Some(false), false).unwrap());
        world.put_in_crate(0, crate::fixtures::bag_item(1, 10).with_custom_weight(12.0).unwrap());
        assert!(!world.inventory.corpse_storage_fits(&fridge, None, false).unwrap());
        assert!(world.inventory.corpse_storage_fits(&fridge, Some(true), false).unwrap());
        world.put_in_crate(0, crate::fixtures::bag_item(1, 10).with_custom_weight(0.25).unwrap());
        assert!(!world.inventory.corpse_storage_fits(&fridge, Some(true), false).unwrap());
    }

    #[test]
    fn foraging_collection_commits_overflow_to_the_players_square() {
        let assets = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
        let data = crate::GameData::load(&assets, "Muldraugh, KY").unwrap();
        let mut inventory = data.inventory(Box::new(nec_persist::MemoryStore::new()), 19);
        inventory.player_joined(1, "forager", 0);
        let root = ContainerId::PlayerInventory { player: 1 };
        let (x, y) = (10699, 10270);
        let floor = ContainerId::Floor {
            x,
            y,
            z: 0,
            squares: Vec::new(),
        };
        let registry = inventory.catalog().lookup("Base.Soap2").unwrap();
        let first = inventory.build_item(registry, 100).unwrap();
        let second = inventory.build_item(registry, 101).unwrap();
        let limit = inventory.catalog().carried_item_weight(&first, false, false, true, 1.0);
        let edits = inventory
            .plan_collection(1, &root, &floor, vec![first, second], Some(limit), (|_| false, 1.0), None)
            .unwrap();
        assert_eq!(edits[0].container, root);
        assert_eq!(edits[1].container, floor);
        inventory
            .commit_item_edits_with_floor_offset(&edits, Vec::new(), (0.0, 0.0, 0.0))
            .unwrap();
        assert_eq!(inventory.items_in(&root).unwrap()[0].id(), 100);
        let loose = inventory.floor_items_in_chunk(x.div_euclid(8), y.div_euclid(8));
        let local = (x.rem_euclid(8) as u8, y.rem_euclid(8) as u8, 0);
        let items = &loose.iter().find(|(at, _)| *at == local).unwrap().1;
        assert_eq!(items[0].record.id(), 101);
        assert_eq!(items[0].offset, (0.0, 0.0, 0.0));
    }

    #[test]
    fn food_weight_uses_stock_portions_packaging_and_factory_extras() {
        use std::path::Path;

        let assets = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
        let data = crate::GameData::load(&assets, "Muldraugh, KY").unwrap();
        let inventory = data.inventory(Box::new(nec_persist::MemoryStore::new()), 19);
        let catalog = inventory.catalog();
        let build = |name| inventory.build_item(catalog.lookup(name).unwrap(), 18).unwrap();
        let check = |item: &ItemRecord, expected: f32| {
            let script = &catalog.info(item.registry_id()).unwrap().script;
            for weight in [
                catalog.food_actual_weight(item, script).unwrap(),
                catalog.weight(item),
                catalog.carried_item_weight(item, false, false, true, 0.3),
            ] {
                assert!((weight - expected).abs() < 1e-5, "{weight} vs {expected}");
            }
        };
        let portion = |item: &ItemRecord, ratio: f32| {
            let mut food = item.food().unwrap();
            food.hunger_change = food.hunger_change.map(|value| value * ratio);
            food.thirst_change = food.thirst_change.map(|value| value * ratio);
            item.with_food(&food).unwrap()
        };

        let melon = portion(&build("Base.WatermelonSliced"), 0.75);
        check(&melon, 0.225);
        let named = melon.with_custom_name(Some("Base.WatermelonSliced")).unwrap();
        check(&named, 0.225); // This script-scaled branch does not call the base getter.

        let carrots = portion(&build("Base.CannedCarrotsOpen"), 0.5);
        check(&carrots, 0.5);
        let custom = carrots.with_custom_weight(1.7).unwrap();
        check(&custom, 1.7);
        let named = custom.with_custom_name(Some("Base.CannedCarrotsOpen")).unwrap();
        check(&named, 0.0);
        assert_eq!(named.base_fields().unwrap().weight, Some(1.7));

        let drink = portion(&build("Base.HotDrink"), 0.5);
        check(&drink, 0.35);
        let mut cooked = drink.food().unwrap();
        cooked.cooked = true;
        check(&drink.with_food(&cooked).unwrap(), 0.275);
        cooked.burnt = true;
        check(&drink.with_food(&cooked).unwrap(), 0.23);
        assert!(catalog.lookup("Base.MugRed").is_none());
        check(&portion(&build("Base.HotDrinkRed"), 0.5), 0.5);

        // A saved extra ID supplies its constructed actual weight. LighterBBQ
        // starts at 66 uses, whose actual weight is 0.29965 instead of 0.3.
        let ingredients = [catalog.lookup("Base.Cabbage").unwrap(),
            catalog.lookup("Base.LighterBBQ").unwrap(), -1];
        let soup = portion(&build("Base.SoupBowl"), 0.5)
            .with_appended_extra_items(&ingredients).unwrap();
        check(&soup, 0.899895);
        let named_soup = soup.with_custom_name(Some("Base.SoupBowl")).unwrap();
        check(&named_soup, 0.399895);
        let mut no_base = soup.food().unwrap();
        no_base.base_hunger = None;
        check(&soup.with_food(&no_base).unwrap(), 0.5);
    }

    #[test]
    fn wet_storage_follows_shifted_objects_and_reordered_builds() {
        let assets = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
        let data = crate::GameData::load(&assets, "Muldraugh, KY").unwrap();
        let mut inv = data.inventory(Box::new(nec_persist::MemoryStore::new()), 19);
        let (x, y, z) = (10745, 9412, 0);
        let cells = HashSet::from([(x / 64, y / 64)]);
        let wet = inv.catalog().lookup("Base.DishClothWet").unwrap();
        let mut cache = |key: TopKey, id| {
            let mut bin = ItemContainerData::new("crate", 50);
            bin.items.push(inv.build_item(wet, id).unwrap());
            let top = TopVal::Container(bin);
            inv.index_wet_items_and_alarms(&key, &top);
            inv.tops.insert(key, top);
        };
        // Adjacent old and new keys overlap, regardless of hash iteration order.
        for object in 0..16 {
            cache(TopKey::Object { x, y, z, object, container: 0 }, 100 + i32::from(object));
        }
        cache(TopKey::Built { durable: 25 }, 200);
        let locations = |inv: &Inventory| {
            let mut pairs: Vec<_> = inv.wet_storage_items(&cells).into_iter().map(|(loc, items)| {
                let ContainerId::ObjectContainer { index, .. } = loc else { panic!() };
                (index, items[0].id())
            }).collect();
            pairs.sort_unstable();
            pairs
        };
        for removed in 1..=16 {
            inv.map_object_removed((x, y, z), 0);
            let expected: Vec<_> = (removed..16).map(|i| (i - removed, 100 + i32::from(i))).collect();
            assert_eq!(locations(&inv), expected);
        }
        let base = inv.world.square(x, y, z).unwrap().sprites.len() as i16;
        let row = BuiltContainer {
            scene_loot: false, durable: 25, sprite: 1, container: Some(("crate".into(), 50)),
        };
        let wall = BuiltContainer { durable: 26, container: None, ..row.clone() };
        inv.update_built_square((x, y, z), vec![wall, row.clone()]);
        assert_eq!(locations(&inv), [(base + 1, 200)]);
        assert!(inv.wet_storage_items(&HashSet::new()).is_empty());
        inv.update_built_square((x, y, z), vec![row]);
        assert_eq!(locations(&inv), [(base, 200)]);
        inv.update_built_square((x, y, z), vec![]);
        assert!(locations(&inv).is_empty());
    }

    #[test]
    fn stock_item_factory_copies_the_dry_timer_across_classes() {
        let assets = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
        let data = crate::GameData::load(&assets, "Muldraugh, KY").unwrap();
        let inventory = data.inventory(Box::new(nec_persist::MemoryStore::new()), 19);
        for (name, value) in [
            ("Base.Dung_Turkey", 0.0), ("Base.Worm", 0.0), ("Base.Apple", 0.0),
            ("Base.Nails", 0.0), ("Base.Plank", 0.0), ("Base.Hammer", 0.0),
            ("Base.Bag_Schoolbag", 0.0), ("Base.Tshirt_DefaultTEXTURE_TINT", 0.0),
            ("Base.BathTowelWet", 10000.0), ("Base.DishClothWet", 8000.0),
        ] {
            let reg = inventory.catalog().lookup(name).unwrap_or_else(|| panic!("{name}"));
            let item = inventory.build_item(reg, 123).unwrap_or_else(|| panic!("{name}"));
            assert_eq!(item.item_stats_fields().unwrap().wet_cooldown, Some(value), "{name}");
            if name == "Base.Dung_Turkey" {
                // Stock 42.23 AddInventoryItemToContainer, frame 4539.
                // Use the observed transfer clocks and chef, normalizing the two IDs.
                let mut food = item.food().unwrap();
                food.age = f32::from_bits(0x3c8c416b);
                food.last_aged = f32::from_bits(0x401a572c);
                food.last_frozen_update = Some(food.last_aged);
                food.chef = Some("peer".into());
                let slot = nec_proto::inventory::ContainerId::ObjectContainer {
                    x: 10636, y: 9466, z: 0, index: 3, container_index: 0,
                };
                let payload = nec_proto::inventory::encode_add_items(&slot, &[item.with_food(&food).unwrap()]);
                let mut expected = [
                    4, 0, 0, 0x29, 0x8c, 0, 0, 0x24, 0xfa, 0, 0, 3, 0, 0, 0, 1,
                    0, 0, 0, 1, 0, 0, 0, 39, 0x0a, 0x0f, 0xff, 0x76, 0x7c, 0x56, 0xd2,
                    0x40, 2, 0, 0x20, 0, 0, 0, 0, 0, 0x3c, 0x8c, 0x41, 0x6b, 0x40, 0x1a,
                    0x57, 0x2c, 0x40, 0, 0x10, 4, 0, 0, 4, b'p', b'e', b'e', b'r', 0x40, 0x1a, 0x57, 0x2c,
                ];
                expected[24..26].copy_from_slice(&reg.to_be_bytes());
                expected[27..31].copy_from_slice(&item.id().to_be_bytes());
                assert_eq!(payload, expected);
            }
        }
    }

    #[test]
    fn drainable_uses_retain_the_stock_tooltip_and_dry_timer() {
        let assets = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
        let data = crate::GameData::load(&assets, "Muldraugh, KY").unwrap();
        let inventory = data.inventory(Box::new(nec_persist::MemoryStore::new()), 19);
        let catalog = inventory.catalog();
        for name in ["Base.CompostBag", "Base.Fertilizer"] {
            let full = inventory.build_item(catalog.lookup(name).unwrap(), 19).unwrap();
            let partial = catalog.with_item_uses(&full, 2).unwrap();
            let refill = catalog.with_item_uses(&partial, 4).unwrap();
            for item in [&full, &partial, &refill] {
                assert_eq!(item.mod_data().unwrap().get_str("Tooltip"), Some("Tooltip_Fertilizer"));
                assert_eq!(item.item_stats_fields().unwrap().wet_cooldown, Some(0.0));
            }
            if name == "Base.CompostBag" {
                // Stock 42.23 add frame 16640, excluding the registry and item IDs.
                assert_eq!(&partial.as_bytes()[7..],
                    b"\x41\0\0\0\x02\x02\0\x20\x81\0\0\0\x01\0\0\x07Tooltip\0\0\x12Tooltip_Fertilizer\x40\x30\0\0\0\0\0\0");
                let fields = refill.base_field_sync(0,
                    &nec_proto::inventory::ContainerId::PlayerInventory { player: 0 }, 1, 5.).unwrap();
                assert_eq!(fields.len(), 118);
                assert!(fields.ends_with(b"\x01\0\0\0\x01\0\0\x07Tooltip\0\0\x12Tooltip_Fertilizer\0\0\0\0"));
            }
        }
    }

    #[test]
    fn drainable_weights_follow_stock_charge_and_saved_overrides() {
        use std::path::Path;

        let assets = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
        let data = crate::GameData::load(&assets, "Muldraugh, KY").unwrap();
        let inventory = data.inventory(Box::new(nec_persist::MemoryStore::new()), 19);
        let catalog = inventory.catalog();
        let close = |actual: f32, expected: f32| {
            assert!((actual - expected).abs() < 1e-5, "{actual} vs {expected}");
        };
        let weight = |item: &ItemRecord| item.base_fields().unwrap().weight;
        let build = |name, id| inventory.build_item(catalog.lookup(name).unwrap(), id).unwrap();
        for (name, full, uses, partial) in [
            ("Base.BlowTorch", 1.0, 0, 0.3),
            ("Base.PropaneTank", 10.0, 2500, 7.5),
            ("Base.PaintBlack", 5.0, 5, 3.0),
            ("Base.LighterBBQ", 0.29965, 33, 0.199825),
        ] {
            let item = build(name, 19);
            close(weight(&item).unwrap(), full);
            let item = catalog.with_item_uses(&item, uses).unwrap();
            close(weight(&item).unwrap(), partial);
            close(catalog.weight(&item), partial);
            close(catalog.carried_item_weight(&item, true, false, true, 0.3), partial * 0.3);
        }

        let fixed = build("Base.Battery", 20);
        let changed = catalog.with_item_uses(&fixed, 30).unwrap();
        assert_eq!(weight(&changed), None);
        close(catalog.weight(&changed), 0.1);
        let custom = changed.with_custom_weight(1.25).unwrap();
        let changed = catalog.with_item_uses(&custom, 5).unwrap();
        assert_eq!(weight(&changed), Some(1.25));
        close(catalog.weight(&changed), 1.25);

        let registry = catalog.lookup("Base.PaintBlack").unwrap();
        let legacy = ItemRecord::fresh_drainable(registry, 21, 5);
        close(catalog.weight(&legacy), 3.0);
        assert_eq!(weight(&legacy), None);
        let legacy = legacy.with_custom_weight(2.0).unwrap();
        close(catalog.weight(&legacy), 2.0);
        let named = legacy.with_custom_name(Some("Base.PaintBlack")).unwrap();
        close(catalog.weight(&named), 0.0);
        close(catalog.carried_item_weight(&named, false, false, true, 0.3), 0.0);
        assert_eq!(weight(&named), Some(2.0));
        assert_eq!(weight(&catalog.with_item_uses(&named, 2).unwrap()), Some(0.0));
        close(weight(&catalog.with_item_uses(&legacy, 2).unwrap()).unwrap(), 1.8);
    }

    #[test]
    fn drainable_charge_changes_transfer_capacity_and_survives_reload() {
        use crate::transaction::Transactions;
        use nec_proto::inventory::{ItemTransaction, TransactionEntry, TransactionState};
        use std::path::Path;

        let assets = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
        let data = crate::GameData::load(&assets, "Muldraugh, KY").unwrap();
        let mut inventory = data.inventory(Box::new(nec_persist::MemoryStore::new()), 19);
        inventory.player_joined(1, "painter", 0);
        let lookup = |inventory: &Inventory, name| inventory.catalog().lookup(name).unwrap();
        let registry = lookup(&inventory, "Base.PaintBlack");
        let paint = inventory.build_item(registry, 15).unwrap();
        let bag = inventory.build_item(lookup(&inventory, "Base.Bag_DuffelBag"), 16).unwrap();
        let mut tail = bag.bag().unwrap();
        tail.contents.capacity = 3;
        let bag = bag.with_bag(&tail).unwrap();
        let root = ContainerId::PlayerInventory { player: 1 };
        let target = ContainerId::InventoryContainer { player: 1, world_item_id: 16 };
        inventory.insert_item(&root, bag).unwrap();
        inventory.insert_item(&root, paint.clone()).unwrap();

        let request = |id| ItemTransaction {
            id,
            state: TransactionState::Request,
            player: 1,
            entries: vec![TransactionEntry {
                item_id: paint.id(),
                source: root.clone(),
                destination: target.clone(),
            }],
            extra: None,
            direction: None,
            duration: None,
            offset: None,
        };
        let mut transactions = Transactions::new();
        assert_eq!(transactions.request(&mut inventory, 1, 0, request(1)).state, TransactionState::Reject);
        let before = inventory.player_carry_weight(1, |_| false, 0.3);
        let partial = inventory.catalog().with_item_uses(&paint, 4).unwrap();
        inventory.apply_item_edits(&[ItemEdit {
            container: root.clone(),
            remove: Some(paint.id()),
            insert: Some(partial.clone()),
        }], Vec::new()).unwrap();
        let after = inventory.player_carry_weight(1, |_| false, 0.3);
        assert!((before - after - 2.4).abs() < 1e-5);
        assert_eq!(transactions.request(&mut inventory, 1, 0, request(2)).state, TransactionState::Accept);
        let done = transactions.due(&mut inventory, u64::MAX / 2);
        assert_eq!(done[0].reply.state, TransactionState::Done);
        assert_eq!(inventory.items_in(&target).unwrap(), [partial.clone()]);

        let key = Key::PlayerInventory { username: "painter".into(), slot: 0 };
        let saved = inventory.store().get(&key).unwrap();
        let mut reopened = data.inventory(Box::new(nec_persist::MemoryStore::new()), 18);
        reopened.store_mut().commit(&[StoreWrite::put(key, saved)]).unwrap();
        reopened.player_joined(1, "painter", 0);
        assert_eq!(reopened.items_in(&target).unwrap(), [partial]);
        assert!((reopened.player_carry_weight(1, |_| false, 0.3) - after).abs() < 1e-5);
    }

    #[test]
    fn shoulder_holster_and_ammo_straps_enforce_stock_item_filters() {
        use crate::transaction::Transactions;
        use nec_proto::inventory::{ItemTransaction, TransactionEntry, TransactionState};
        let assets = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
        let data = crate::GameData::load(&assets, "Muldraugh, KY").unwrap();
        let mut inventory = data.inventory(Box::new(nec_persist::MemoryStore::new()), 19);
        inventory.player_joined(1, "holster_owner", 0);
        let root = ContainerId::PlayerInventory { player: 1 };
        let mut transactions = Transactions::new();
        for (index, name) in [
            "HolsterShoulder", "AmmoStrap_Bullets", "AmmoStrap_Shells", "9mmClip",
            "45Clip", "44Clip", "556Clip", "Bullets9mm", "ShotgunShells",
        ].into_iter().enumerate() {
            let registry = inventory.catalog().lookup(&format!("Base.{name}")).unwrap();
            let item = inventory.build_item(registry, 100 + index as i32).unwrap();
            inventory.insert_item(&root, item).unwrap();
        }
        for (index, (item_id, bag, allowed)) in [
            (106, 100, false), (103, 100, true), (104, 100, true), (105, 100, false),
            (107, 102, false), (108, 101, false), (107, 101, true), (108, 102, true),
        ].into_iter().enumerate() {
            let request = ItemTransaction {
                id: index as _,
                state: TransactionState::Request,
                player: 1,
                entries: vec![TransactionEntry {
                    item_id,
                    source: root.clone(),
                    destination: ContainerId::InventoryContainer { player: 1, world_item_id: bag },
                }],
                extra: None,
                direction: None,
                duration: None,
                offset: None,
            };
            let state = transactions.request(&mut inventory, 1, 0, request).state;
            if allowed {
                assert_eq!(state, TransactionState::Accept, "case {index}");
                assert_eq!(transactions.due(&mut inventory, u64::MAX / 2)[0].reply.state, TransactionState::Done);
            } else {
                assert_eq!(state, TransactionState::Reject, "case {index}");
                assert!(inventory.items_in(&root).unwrap().iter().any(|i| i.id() == item_id));
            }
        }
    }

    #[test]
    fn fluid_load_controls_transfer_capacity_and_bag_carry_weight() {
        use crate::transaction::Transactions;
        use nec_proto::inventory::{ItemTransaction, TransactionEntry, TransactionState};
        use std::path::Path;

        let assets = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
        let data = crate::GameData::load(&assets, "Muldraugh, KY").unwrap();
        let mut inventory = data.inventory(Box::new(nec_persist::MemoryStore::new()), 19);
        inventory.player_joined(1, "fluid_owner", 0);
        let build = |inventory: &Inventory, name, id| {
            let registry = inventory.catalog().lookup(name).unwrap();
            inventory.build_item(registry, id).unwrap()
        };
        let bag = build(&inventory, "Base.Bag_HydrationBackpack", 601);
        let pop = build(&inventory, "Base.PopBottle", 602);
        let full = FluidContainer::from_item(&pop).unwrap();
        let empty = FluidContainer::filled(full.capacity(), "BottlePlastic", "Cola", 0.0)
            .unwrap().write_item(&pop).unwrap();
        let carry = |inventory: &Inventory, equipped| {
            inventory.player_carry_weight(1, |id| id == 601 && equipped, 0.3)
        };
        let close = |actual: f32, expected: f32| {
            assert!((actual - expected).abs() < 1e-6, "{actual} vs {expected}");
        };
        let mut bag_tail = bag.bag().unwrap();
        bag_tail.contents.capacity = 2;
        let bag = bag.with_bag(&bag_tail).unwrap();
        let root = ContainerId::PlayerInventory { player: 1 };
        let target = ContainerId::InventoryContainer { player: 1, world_item_id: 601 };
        inventory.insert_item(&root, bag.clone()).unwrap();
        let equipped_before = carry(&inventory, true);
        let equipped_weight_remainder = (100 - bag_tail.weight_reduction) as f32 / 100.0;
        let mut transactions = Transactions::new();
        let request = |id| ItemTransaction {
            id,
            state: TransactionState::Request,
            player: 1,
            entries: vec![TransactionEntry {
                item_id: pop.id(),
                source: root.clone(),
                destination: target.clone(),
            }],
            extra: None,
            direction: None,
            duration: None,
            offset: None,
        };

        inventory.insert_item(&root, pop.clone()).unwrap();
        assert_eq!(transactions.request(&mut inventory, 1, 0, request(1)).state, TransactionState::Reject);
        let before = carry(&inventory, false);
        assert_eq!(inventory.remove_item(&root, pop.id()).unwrap(), pop);
        inventory.insert_item(&root, empty.clone()).unwrap();
        close(before - carry(&inventory, false), 2.0);
        assert_eq!(transactions.request(&mut inventory, 1, 0, request(2)).state, TransactionState::Accept);
        let done = transactions.due(&mut inventory, u64::MAX / 2);
        assert_eq!(done[0].reply.state, TransactionState::Done);
        assert_eq!(inventory.items_in(&target).unwrap(), [empty.clone()]);
        close(carry(&inventory, true) - equipped_before, 0.1 * equipped_weight_remainder);

        // Unequipped bags count the full weight of their contents.
        close(inventory.catalog().weight(&bag.with_bag(&{
            let mut bag_tail = bag_tail.clone();
            bag_tail.contents.items = vec![pop.clone()];
            bag_tail
        }).unwrap()) - inventory.catalog().weight(&bag), 2.1);
        inventory.remove_item(&target, empty.id()).unwrap();
        inventory.insert_item(&target, pop).unwrap();
        close(carry(&inventory, true) - equipped_before, 2.1 * equipped_weight_remainder);
    }

    #[test]
    fn carry_ammo_mounts_and_key_rings_use_installed_stock_scripts() {
        let media = crate::find_media_dir().expect("installed stock content");
        let scripts = crate::scripts::scan(&media.join("scripts")).unwrap();
        let catalog = ItemCatalog::from_scripts(&scripts);
        let item = |name, id| {
            catalog
                .build(catalog.lookup(name).unwrap(), id, 42)
                .unwrap()
        };
        let weight = |item: &ItemRecord, equipped, hotbar, root| {
            catalog.carried_item_weight(item, equipped, hotbar, root, 0.3)
        };
        let assert_weight = |actual: f32, expected: f32| {
            assert!((actual - expected).abs() < 1e-6, "{actual} vs {expected}")
        };
        let clip = item("Base.9mmClip", 101)
            .with_current_ammo_count(5)
            .unwrap();
        assert_weight(weight(&clip, false, false, true), 0.30);
        assert_weight(catalog.weight(&clip), 0.30);
        let custom_clip = clip.with_custom_weight(0.7).unwrap();
        assert_weight(weight(&custom_clip, false, false, true), 0.80);
        assert_weight(catalog.weight(&custom_clip), 0.80);
        let gun = item("Base.Pistol", 102).with_current_ammo_count(5).unwrap();
        let mut tail = gun.weapon().unwrap();
        assert_weight(weight(&gun, false, false, true), 1.60);
        tail.contains_clip = true;
        tail.round_chambered = true;
        let sight = item("Base.TritiumSights", 103);
        assert_weight(weight(&sight, false, false, true), 0.1);
        tail.attachments.push(sight);
        let gun = gun.with_weapon(&tail).unwrap();
        assert_weight(weight(&gun, false, false, true), 1.82);
        assert_weight(catalog.weight(&gun), 1.82);
        assert_weight(weight(&gun, true, true, true), 1.82 * 0.3);
        assert_weight(weight(&gun, false, true, true), 1.82 * 0.7);
        let mut ids = Vec::new();
        collect_ids(&catalog, std::slice::from_ref(&gun), &mut ids);
        assert_eq!(ids, [102, 103]);

        let rifle = item("Base.AssaultRifle", 104);
        let mut rifle_tail = rifle.weapon().unwrap();
        rifle_tail
            .attachments
            .extend([item("Base.x8Scope", 105), item("Base.RedDot", 106)]);
        let rifle = rifle.with_weapon(&rifle_tail).unwrap();
        assert_weight(catalog.weight(&rifle), weight(&rifle, false, false, true));
        assert_weight(
            weight(&rifle, false, false, true),
            catalog.info(rifle.registry_id()).unwrap().script.weight + 0.2,
        );

        let ring = item("Base.KeyRing", 107);
        let mut bag = ring.bag().unwrap();
        bag.contents.items.push(clip);
        let ring = ring.with_bag(&bag).unwrap();
        assert_weight(weight(&ring, false, false, true), 0.05 * 0.3 + 0.30 * 0.15);
        assert_weight(weight(&ring, false, true, true), (0.05 + 0.30) * 0.7);
        assert_weight(weight(&ring, false, false, false), 0.05 + 0.30);
    }

    #[test]
    fn carry_ammo_competes_with_fluids_and_drainable_shell_uses_authored_fraction() {
        use crate::scripts::{FluidScript, ItemScript, ScriptName};
        let catalog = ItemCatalog::from_scripts(&ScriptCatalog {
            items: ["Bullets9mm", "Hybrid", "Full", "Empty"]
                .into_iter()
                .map(|name| ScriptName {
                    module: "Base".into(),
                    name: name.into(),
                })
                .collect(),
            item_scripts: vec![
                ItemScript {
                    weight: 0.02,
                    ..Default::default()
                },
                ItemScript {
                    weight: 0.2,
                    ammo_type: Some("base:bullets_9mm".into()),
                    fluid: Some(FluidScript {
                        capacity: 2.0,
                        name: "Water".into(),
                        initial: Some(("Water".into(), 1.5)),
                        ..Default::default()
                    }),
                    ..Default::default()
                },
                ItemScript {
                    kind: "drainable".into(),
                    weight: 2.0,
                    weight_empty: Some(0.4),
                    replace_on_deplete: Some("Base.Empty".into()),
                    use_delta: Some(0.25),
                    ..Default::default()
                },
                ItemScript {
                    weight: 0.2,
                    ..Default::default()
                },
            ],
            ..Default::default()
        });
        let weight = |item: &ItemRecord| catalog.carried_item_weight(item, false, false, true, 0.3);
        assert_eq!(weight(&ItemRecord::fresh(1, 10)), 0.2);
        let full = catalog.build(2, 11, 42).unwrap();
        assert_eq!(weight(&full), 2.0);
        assert!((weight(&catalog.with_item_uses(&full, 2).unwrap()) - 1.2).abs() < 1e-6);
    }
}
