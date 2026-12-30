use std::collections::BTreeSet;

mod reports;
pub(in crate::game) mod tailoring;

use nec_game::{
    body_damage::{coverage, covers_back, Part},
    inventory::{ItemCatalog, ItemEdit, ItemInfo, Reject},
    loot::Rng,
    scripts::ItemScript,
    thermal::{
        loose_clothing::{self, WetDry},
        Layer,
    },
};
use nec_persist::StoreWrite;
use nec_proto::{
    classes::{ClothingTail, ItemVisual},
    equip::{self, WornGarment, WornVisual},
    inventory::ContainerId,
    item::{ItemContainerData, ItemRecord},
    PacketType,
};

use super::super::{worn_indices, Game, Target};

pub(in crate::game) struct Armor {
    inventory: ItemContainerData,
    worn: Vec<WornGarment>,
    pub(in crate::game) skin: Vec<u8>,
    changed: BTreeSet<i32>,
    skin_changed: bool,
}

impl Armor {
    pub(in crate::game) fn forget_dropped_wear(&mut self, ids: &[i32]) {
        self.worn.retain(|garment| !ids.contains(&garment.item_id));
        self.changed.retain(|id| !ids.contains(id));
    }

    pub(in crate::game) fn landing_stain(
        &mut self,
        catalog: &ItemCatalog,
        part: Part,
        degradation: u8,
        splats: u32,
        rng: &mut Rng,
        dirt: bool,
    ) {
        let index = part as usize;
        let layer = self.worn.iter().rev().find_map(|garment| {
            let item_index = self.item_index(garment.item_id)?;
            let info = catalog.info(self.inventory.items[item_index].registry_id())?;
            let visual = wear_visual(&self.inventory.items[item_index], info)?;
            (covers(&info.script, part) && visual.arrays[2].get(index).copied().unwrap_or(0) == 0)
                .then_some((item_index, info, visual))
        });
        let Some((item_index, info, mut visual)) = layer else {
            for _ in 0..splats {
                if let Some(next) = nec_proto::lifecycle::with_human_visual_stain(&self.skin, index, dirt) {
                    self.skin_changed |= self.skin != next;
                    self.skin = next;
                }
            }
            return;
        };
        let (min, max) = match degradation {
            2 => (0.001, 0.01),
            3 => (0.05, 0.1),
            4 => (0.01, 0.05),
            _ => return,
        };
        let marks = &mut visual.arrays[usize::from(dirt)];
        marks.resize(marks.len().max(18), 0);
        for _ in 0..splats {
            let amount = min + nec_game::condition::random_unit(rng) * (max - min);
            let stain = f32::from(marks[index]) / 255.0;
            marks[index] = ((stain + amount).min(1.0) * 255.0) as u8;
        }
        let mut item = self.inventory.items[item_index].clone();
        if item.set_visual(&visual).is_none() {
            return;
        }
        if let Some(mut tail) = clothing(&item, &info.script) {
            let (total, count) = Part::ALL.into_iter()
                .filter(|&part| covers(&info.script, part))
                .fold((0.0, 0), |(sum, count), part| {
                    (sum + f32::from(visual.arrays[usize::from(dirt)][part as usize]), count + 1)
                });
            let level = Some(total * 100.0 / (255.0 * count as f32));
            if dirt {
                tail.dirtyness = level;
            } else {
                tail.blood_level = level;
            }
            if item.set_clothing_tail(&tail).is_none() {
                return;
            }
        }
        self.changed.insert(item.id());
        self.inventory.items[item_index] = item;
    }

    pub(in crate::game) fn read(game: &mut Game, target: i16) -> Option<Self> {
        let mut worn = game.worn_garments.get(&target)?.clone();
        let inventory = game.inventory.player_inventory(target)?;
        worn.retain(|garment| {
            inventory
                .items
                .iter()
                .any(|item| item.id() == garment.item_id)
        });
        let locations = game.inventory.catalog().body_locations();
        worn.sort_by_key(|garment| locations.order(&garment.location).unwrap_or(usize::MAX));
        let skin = game
            .visuals
            .get(&target)
            .cloned()
            .unwrap_or_else(nec_proto::player::default_human_visual);
        Some(Self {
            inventory,
            worn,
            skin,
            changed: BTreeSet::new(),
            skin_changed: false,
        })
    }

    fn item_index(&self, id: i32) -> Option<usize> {
        self.inventory.items.iter().position(|item| item.id() == id)
    }

    pub(super) fn item(&self, id: i32) -> Option<&ItemRecord> {
        self.item_index(id)
            .map(|index| &self.inventory.items[index])
    }

    pub(super) fn corpse_sickness_defense(
        &mut self,
        catalog: &ItemCatalog,
        rules: &nec_game::condition::Rules,
        rate: f32,
    ) -> f32 {
        use nec_game::item_build::{DEFAULT_USE_DELTA, FILTER_TYPE_KEY, TANK_TYPE_KEY, USED_DELTA_KEY};

        let mut defense: f32 = 0.0;
        for garment in &self.worn {
            let Some(index) = self.item_index(garment.item_id) else { continue };
            let item = &self.inventory.items[index];
            let Some(info) = catalog.info(item.registry_id()) else { continue };
            let script = &info.script;
            if !matches!(script.kind.as_str(), "clothing" | "alarmclockclothing") {
                continue;
            }
            let tagged = |tag| script.tags.iter().any(|value| value == tag);
            let mut data = item.mod_data().unwrap_or_default();
            let charge = data.get_num(USED_DELTA_KEY).unwrap_or_default() as f32;
            if tagged("base:scba") && item.activated() && charge > 0.0
                && data.get_str(TANK_TYPE_KEY).is_some_and(|tank| tank != "none")
            {
                return 100.0;
            }
            let intact = item.condition().unwrap_or(script.condition_max) > 0;
            if intact {
                defense = defense.max(script.corpse_sickness_defense);
            }
            if tagged("base:gasmask") || tagged("base:respirator") || tagged("base:improvisedgasmask") {
                if let Some(filter) = data.get_str(FILTER_TYPE_KEY).filter(|filter| *filter != "none") {
                    if charge > 0.0 {
                        defense = defense.max(if tagged("base:improvisedgasmask") { 85.0 } else { 100.0 });
                        let filter_id = catalog.lookup(filter)
                            .or_else(|| catalog.lookup(&format!("Base.{filter}")));
                        if let Some(filter) = filter_id.and_then(|id| catalog.info(id)) {
                            let drain = rules.corpse_filter_drain(rate, filter.script.use_delta.unwrap_or(DEFAULT_USE_DELTA));
                            data.insert_num(USED_DELTA_KEY, f64::from((charge - drain).max(0.0)));
                            if let Some(updated) = item.with_mod_data(&data) {
                                self.inventory.items[index] = updated;
                                self.changed.insert(garment.item_id);
                            }
                        }
                    } else if intact {
                        defense = defense.max(25.0);
                    }
                }
            }
            if defense >= 100.0 {
                return 100.0;
            }
        }
        defense
    }

    pub(super) fn publish_corpse_filters(&self, game: &mut Game, target: i16) {
        for &id in &self.changed {
            if let Some(item) = self.item(id) {
                game.send_respiration_charge(target, item);
            }
        }
    }

    pub(super) fn wound_clothing(
        &self,
        catalog: &ItemCatalog,
    ) -> nec_game::condition::WoundClothing {
        let mut result = nec_game::condition::WoundClothing::default();
        for garment in &self.worn {
            let Some(item) = self.item(garment.item_id) else {
                continue;
            };
            let Some(info) = catalog.info(item.registry_id()) else {
                continue;
            };
            if !matches!(info.script.kind.as_str(), "clothing" | "alarmclockclothing") {
                continue;
            }
            let Some(visual) = item.visual() else {
                continue;
            };
            for part in info
                .script
                .blood_location
                .iter()
                .flat_map(|kind| coverage(kind))
            {
                let index = part as usize;
                if visual.arrays[1].get(index).copied().unwrap_or(0) >= 39 {
                    result.dirty |= 1 << index;
                }
                if visual.arrays[0].get(index).copied().unwrap_or(0) >= 64 {
                    result.bloody |= 1 << index;
                }
            }
        }
        result
    }

    pub(super) fn apply_held_item_edit(&mut self, edit: &ItemEdit) {
        let id = edit.remove.expect("edit of a held item");
        let index = self.item_index(id).expect("prepared held item");
        if let Some(item) = &edit.insert {
            self.inventory.items[index] = item.clone();
        } else {
            self.inventory.items.remove(index);
        }
        if edit.insert.as_ref().is_none_or(|item| item.id() != id) {
            self.worn.retain(|worn| worn.item_id != id);
        }
    }

    pub(super) fn thermal_layers(&self, catalog: &ItemCatalog) -> (Vec<i32>, Vec<Layer>) {
        self.worn
            .iter()
            .filter_map(|garment| {
                let item = self.item(garment.item_id)?;
                let info = catalog.info(item.registry_id())?;
                let script = &info.script;
                let tail = clothing(item, script)?;
                let visual = wear_visual(item, info)?;
                let mut covered = 0;
                let mut rain_covered_parts = 0;
                for kind in &script.blood_location {
                    let parts = coverage(kind);
                    let back = nec_game::body_damage::covers_back(kind);
                    rain_covered_parts += parts.len() as u32 + u32::from(back);
                    for part in parts {
                        covered |= 1 << part as usize;
                    }
                    if kind == "Bag" {
                        covered |= 1 << nec_proto::player::BODY_PART_COUNT; // Back, no thermal node.
                    }
                }
                let holes = visual.arrays[2]
                    .iter()
                    .take(32)
                    .enumerate()
                    .fold(0, |mask, (index, hole)| {
                        mask | u32::from(*hole != 0) << index
                    });
                let location = script
                    .body_location
                    .as_deref()
                    .and_then(|name| name.rsplit(':').next());
                let condition = item.condition().unwrap_or(script.condition_max);
                Some((
                    item.id(),
                    Layer {
                        covered,
                        rain_covered_parts,
                        holes,
                        condition: (f32::from(condition) / f32::from(script.condition_max.max(1)))
                            .clamp(0.0, 1.0),
                        insulation: script.insulation,
                        wind_resistance: script.wind_resistance,
                        water_resistance: script.water_resistance,
                        wetness: wetness(&tail),
                        head_fallback: location.is_some_and(|name| {
                            name.eq_ignore_ascii_case("hat") || name.eq_ignore_ascii_case("mask")
                        }),
                        no_blood_coverage: script.blood_location.is_empty(),
                        break_when_wet: script.tags.iter().any(|tag| tag == "base:breakwhenwet"),
                        broken: condition == 0 && script.remove_on_broken,
                    },
                ))
            })
            .unzip()
    }

    pub(super) fn settle_clothing_wetness(
        &mut self,
        catalog: &ItemCatalog,
        world_hour: f32,
        equipped_state: WetDry,
        carried_state: WetDry,
        hands: (i32, i32),
    ) -> bool {
        let mut broke = false;
        for item in &mut self.inventory.items {
            let Some(info) = catalog.info(item.registry_id()) else {
                continue;
            };
            let script = &info.script;
            let Some(mut tail) = clothing(item, script) else {
                continue;
            };
            let id = item.id();
            let worn = self.worn.iter().any(|garment| garment.item_id == id);
            if !worn && (id == hands.0 || id == hands.1) {
                continue; // Clothing.updateWetness(false) skips hands as well as worn slots.
            }
            let mut wet_dry = carried_state;
            if worn {
                wet_dry = equipped_state;
                if tail.last_wetness_update == Some(-1.0) && !script.blood_location.is_empty() {
                    continue;
                }
            } else if tail.wetness.is_none() {
                continue;
            }
            let previous = tail.clone();
            let breaks = loose_clothing::update(
                &mut tail,
                world_hour,
                wet_dry,
                worn,
                !script.blood_location.is_empty(),
                script.tags.iter().any(|tag| tag == "base:breakwhenwet"),
            );
            if worn && !script.blood_location.is_empty() {
                tail.last_wetness_update = Some(-1.0);
            }
            if breaks
                && item.condition().unwrap_or(script.condition_max) > 0
                && item.set_condition(0).is_some()
            {
                self.changed.insert(id);
                broke = true;
                if script.remove_on_broken {
                    self.worn.retain(|garment| garment.item_id != id);
                }
            }
            if tail != previous && item.set_clothing_tail(&tail).is_some() {
                self.changed.insert(id);
            }
        }
        broke
    }

    pub(super) fn apply_thermal_layers(
        &mut self,
        catalog: &ItemCatalog,
        ids: &[i32],
        layers: &[Layer],
    ) -> bool {
        let mut broke_clothing = false;
        for (&id, layer) in ids.iter().zip(layers) {
            let Some(index) = self.item_index(id) else {
                continue;
            };
            let item = &mut self.inventory.items[index];
            let Some(info) = catalog.info(item.registry_id()) else {
                continue;
            };
            let script = &info.script;
            let Some(mut tail) = clothing(item, script) else {
                continue;
            };
            let condition = item.condition().unwrap_or(script.condition_max);
            if layer.broken && condition != 0 && item.set_condition(0).is_some() {
                broke_clothing = true;
                self.changed.insert(id);
                if script.remove_on_broken {
                    self.worn.retain(|garment| garment.item_id != id);
                }
            }
            if layer.wetness != wetness(&tail) {
                tail.wetness = (layer.wetness > 0.0).then_some(layer.wetness);
                if item.set_clothing_tail(&tail).is_some() {
                    self.changed.insert(id);
                }
            }
        }
        broke_clothing
    }

    pub(super) fn defense(&self, catalog: &ItemCatalog, part: Part) -> f32 {
        self.defense_for(catalog, part, Defense::Bullet)
    }

    pub(super) fn hit_sound<'a>(&self, catalog: &'a ItemCatalog, part: Part, bullet: bool) -> Option<&'a str> {
        self.worn.iter().rev().find_map(|garment| {
            let item = self.item(garment.item_id)?;
            let script = &catalog.info(item.registry_id())?.script;
            if !covers(script, part) {
                return None;
            }
            if bullet { script.bullet_hit_armour_sound.as_deref() }
            else { script.weapon_hit_armour_sound.as_deref() }
        })
    }

    pub(in crate::game) fn blade_defense(&self, catalog: &ItemCatalog, part: Part) -> f32 {
        self.defense_for(catalog, part, Defense::Bite)
    }

    pub(in crate::game) fn blunt_defense(&self, catalog: &ItemCatalog, part: Part) -> f32 {
        self.defense_for(catalog, part, Defense::Scratch)
    }

    pub(in crate::game) fn spiked(&self, catalog: &ItemCatalog, part: Part, behind: bool) -> bool {
        let tag = if behind { "base:spikedbehind" } else { "base:spiked" };
        self.worn.iter().any(|garment| {
            let Some(item) = self.item(garment.item_id) else { return false };
            let Some(info) = catalog.info(item.registry_id()) else { return false };
            covers(&info.script, part)
                && info.script.tags.iter().any(|item_tag| item_tag == tag)
                && clothing(item, &info.script).is_some()
                && wear_visual(item, info).is_some_and(|visual| {
                    visual.arrays[2].get(part as usize).copied().unwrap_or(0) == 0
                })
        })
    }

    pub(in crate::game) fn stain_spikes(
        &mut self,
        catalog: &ItemCatalog,
        part: Part,
        degradation: u8,
        splats: u8,
        rng: &mut Rng,
    ) {
        let (min, max) = match degradation {
            2 => (0.001, 0.01),
            3 => (0.05, 0.1),
            4 => (0.01, 0.05),
            _ => return,
        };
        let index = part as usize;
        let Some((item_index, info, mut visual)) = self.worn.iter().rev().find_map(|garment| {
            let item_index = self.item_index(garment.item_id)?;
            let item = &self.inventory.items[item_index];
            let info = catalog.info(item.registry_id())?;
            let visual = wear_visual(item, info)?;
            (covers(&info.script, part) && visual.arrays[2].get(index).copied().unwrap_or(0) == 0)
                .then_some((item_index, info, visual))
        }) else { return };
        visual.arrays[0].resize(visual.arrays[0].len().max(18), 0);
        let mut blood = visual.arrays[0][index];
        for _ in 0..splats {
            let amount = min + nec_game::condition::random_unit(rng) * (max - min);
            blood = ((f32::from(blood) / 255.0 + amount).min(1.0) * 255.0) as u8;
        }
        if blood == visual.arrays[0][index] { return; }
        visual.arrays[0][index] = blood;
        let mut item = self.inventory.items[item_index].clone();
        if item.set_visual(&visual).is_none() { return; }
        if let Some(mut tail) = clothing(&item, &info.script) {
            let covered = Part::ALL.into_iter().filter(|&part| covers(&info.script, part));
            let (total, count) = covered.fold((0.0, 0), |(sum, count), part| {
                (sum + f32::from(visual.arrays[0][part as usize]), count + 1)
            });
            tail.blood_level = Some(total * 100.0 / (255.0 * count as f32));
            if item.set_clothing_tail(&tail).is_none() { return; }
        }
        self.changed.insert(item.id());
        self.inventory.items[item_index] = item;
    }

    fn defense_for(&self, catalog: &ItemCatalog, part: Part, kind: Defense) -> f32 {
        self.worn
            .iter()
            .rev()
            .filter_map(|garment| {
                let item = self.item(garment.item_id)?;
                let info = catalog.info(item.registry_id())?;
                covers(&info.script, part).then_some(part_defense(item, info, part, kind))
            })
            .sum::<f32>()
            .min(100.0)
    }

    pub(in crate::game) fn blocked_hit(&mut self, catalog: &ItemCatalog, part: Part, rng: &mut Rng) {
        self.blocked_contact(catalog, part, false, rng);
    }

    pub(in crate::game) fn blocked_contact(
        &mut self,
        catalog: &ItemCatalog,
        part: Part,
        scratch: bool,
        rng: &mut Rng,
    ) {
        let kind = if scratch { Defense::Scratch } else { Defense::Bite };
        let defense = self
            .worn
            .iter()
            .rev()
            .find_map(|garment| {
                let item = self.item(garment.item_id)?;
                let info = catalog.info(item.registry_id())?;
                (wear_visual(item, info).is_some() && covers(&info.script, part)).then(|| {
                    clothing(item, &info.script)
                        .map(|_| part_defense(item, info, part, kind))
                })
            })
            .flatten();
        if let Some(defense) = defense {
            if (rng.below(100) as f32) < (100.0 - defense / 1.5).max(30.0) {
                self.add_hole(catalog, part, rng);
            }
        }
    }

    /// BloodClothingType.addBasicPatch only changes the visual. It neither
    /// repairs condition nor awards a tailored patch or its defense.
    pub(in crate::game) fn basic_patch(&mut self, catalog: &ItemCatalog, part: Part) -> Option<()> {
        let index = part as usize;
        let Some((slot, mut visual)) = self.worn.iter().rev().find_map(|garment| {
            let slot = self.item_index(garment.item_id)?;
            let item = &self.inventory.items[slot];
            let info = catalog.info(item.registry_id())?;
            let visual = wear_visual(item, info)?;
            (covers(&info.script, part) && visual.arrays[3].get(index).copied().unwrap_or(0) == 0)
                .then_some((slot, visual))
        }) else { return Some(()) };
        if let Some(hole) = visual.arrays[2].get_mut(index) {
            *hole = 0;
        }
        visual.arrays[3].resize(visual.arrays[3].len().max(18), 0);
        visual.arrays[3][index] = u8::MAX;
        let item = &mut self.inventory.items[slot];
        item.set_visual(&visual)?;
        self.changed.insert(item.id());
        Some(())
    }

    pub(in crate::game) fn add_hole(&mut self, catalog: &ItemCatalog, part: Part, rng: &mut Rng) {
        self.hole_at(catalog, Some(part), rng);
    }

    // BloodBodyPartType.Back follows the 17 damage parts, with no health slot.
    pub(in crate::game) fn hole_at(&mut self, catalog: &ItemCatalog, part: Option<Part>, rng: &mut Rng) {
        let index = part.map_or(17, |part| part as usize);
        let chosen = self
            .worn
            .iter()
            .enumerate()
            .rev()
            .find_map(|(layer, garment)| {
                let item_index = self.item_index(garment.item_id)?;
                let item = &self.inventory.items[item_index];
                let info = catalog.info(item.registry_id())?;
                let visual = wear_visual(item, info)?;
                (item.condition().unwrap_or(info.script.condition_max) != 0
                    && match part {
                        Some(p) => covers(&info.script, p),
                        None => info.script.blood_location.iter().any(|kind| covers_back(kind)),
                    }
                    && visual.arrays[2].get(index).copied().unwrap_or(0) == 0)
                    .then_some((layer, item_index, info, visual))
            });
        let Some((layer, item_index, info, mut visual)) = chosen else {
            if let Some(next) = nec_proto::lifecycle::with_human_visual_hole(&self.skin, index) {
                self.skin_changed |= self.skin != next;
                self.skin = next;
            }
            return;
        };
        let mut item = self.inventory.items[item_index].clone();
        let script = &info.script;
        let mut condition = item.condition().unwrap_or(script.condition_max);
        let mut tail = clothing(&item, script);
        if script.can_have_holes {
            visual.arrays[2].resize(visual.arrays[2].len().max(18), 0);
            visual.arrays[2][index] = u8::MAX;
            if let Some(tail) = &mut tail {
                for array in 3..=5 {
                    if let Some(value) = visual.arrays[array].get_mut(index) {
                        *value = 0;
                    }
                }
                if let Some(patches) = &mut tail.patches {
                    if let Some(at) = patches.iter().position(|(at, _)| *at as usize == index) {
                        let (_, patch) = patches.remove(at);
                        if patch.has_hole {
                            condition = (i32::from(condition) - i32::from(patch.condition_gain))
                                .clamp(0, i32::from(script.condition_max))
                                as u8;
                        }
                    }
                    if patches.is_empty() {
                        tail.patches = None;
                    }
                }
                condition = condition.saturating_sub(loss_per_hole(script));
                if item.set_clothing_tail(tail).is_none() {
                    return;
                }
            }
            if item.set_visual(&visual).is_none() {
                return;
            }
        } else if tail.is_some() && rng.below(script.condition_lower_chance) == 0 {
            condition = condition.saturating_sub(1);
        }
        if tail.is_some()
            && condition != item.condition().unwrap_or(script.condition_max)
            && item.set_condition(condition).is_none()
        {
            return;
        }
        if item == self.inventory.items[item_index] {
            return;
        }
        self.changed.insert(item.id());
        self.inventory.items[item_index] = item;
        if condition == 0 && script.remove_on_broken {
            self.worn.remove(layer);
        }
    }

    pub(in crate::game) fn changed(&self) -> bool {
        self.skin_changed || !self.changed.is_empty()
    }

    pub(in crate::game) fn item_edits(&self, target: i16) -> impl Iterator<Item = ItemEdit> + '_ {
        self.changed.iter().filter_map(move |&id| {
            Some(ItemEdit {
                container: ContainerId::PlayerInventory { player: target },
                remove: Some(id),
                insert: Some(self.item(id)?.clone()),
            })
        })
    }

    pub(in crate::game) fn apply_committed(&self, game: &mut Game, target: i16) {
        let Some(inventory) = game.inventory.player_inventory(target) else { return };
        let worn = worn_indices(&inventory.items, &self.worn);
        game.garments.insert(target, game.inventory.garments(target, &worn));
        game.worn_garments.insert(target, self.worn.clone());
        game.visuals.insert(target, self.skin.clone());
    }

    /// Save owner health, wear and the filtered worn set before publishing any result.
    pub(in crate::game) fn commit(
        &self,
        game: &mut Game,
        target: i16,
        records: Vec<StoreWrite>,
    ) -> Result<(), Reject> {
        let worn = crate::game::saved_worn_indices(&self.inventory.items, &self.worn);
        game.inventory
            .set_player_wear(target, self.inventory.clone(), &worn, records)?;
        self.apply_committed(game, target);
        Ok(())
    }

    pub(in crate::game) fn publish(&self, game: &mut Game, target: i16) {
        self.publish_visuals(game, target, true);
    }

    pub(in crate::game) fn publish_visuals(&self, game: &mut Game, target: i16, send_skin: bool) {
        let catalog = game.inventory.catalog();
        let container = ContainerId::PlayerInventory { player: target };
        let stats: Vec<_> = self
            .changed
            .iter()
            .filter_map(|&id| {
                let item = self.item(id)?;
                let script = &catalog.info(item.registry_id())?.script;
                clothing(item, script)?;
                Some(super::super::medical::consumption::item_stats(
                    &container,
                    item,
                    script,
                ))
            })
            .collect();
        let clothing_packet = equip::encode_sync_clothing_with_patches(target, &self.worn, |id| {
            let item = self.item(id)?;
            let script = &catalog.info(item.registry_id())?.script;
            clothing(item, script)?.patches
        });
        let visual_packet = worn_visual_payload(game, target, &self.inventory.items, &self.worn);
        let mut skin_packet = target.to_be_bytes().to_vec();
        skin_packet.extend_from_slice(&self.skin);
        for stats in stats {
            game.push(Target::Player(target), PacketType::ItemStats, stats);
        }
        let (x, y, _) = game.positions.get(&target).copied().unwrap_or_default();
        for player in game.zombie_connections().into_iter().filter(|observer| {
            observer.id == target
                || observer.relevant_to(x, y, f32::from(observer.relevant_range) * 8.0)
        }) {
            if player.id != target && !game.ensure_remote_player(player.id, target) {
                continue;
            }
            let recipient = Target::Player(player.id);
            game.push(recipient, PacketType::SyncClothing, clothing_packet.clone());
            game.push(recipient, PacketType::SyncVisuals, visual_packet.clone());
            if send_skin {
                game.push(recipient, PacketType::HumanVisual, skin_packet.clone());
            }
        }
    }
}

pub(in crate::game) fn worn_visual_payload(
    game: &Game,
    target: i16,
    items: &[ItemRecord],
    worn: &[WornGarment],
) -> Vec<u8> {
    let catalog = game.inventory.catalog();
    let find_item = |id| items.iter().find(|item| item.id() == id);
    let visuals: Vec<_> = worn
        .iter()
        .filter_map(|garment| {
            let item = find_item(garment.item_id)?;
            let info = catalog.info(item.registry_id())?;
            let visual = wear_visual(item, info)?;
            let clothing = clothing(item, &info.script)
                .map(|tail| (tail, item.condition().unwrap_or(info.script.condition_max)));
            Some(WornVisual { visual, clothing })
        })
        .collect();
    let primary = game
        .hands
        .get(&target)
        .and_then(|hands| find_item(hands.0))
        .and_then(|item| item.weapon().map(|weapon| (item.id(), weapon.blood_level)));
    equip::encode_sync_visuals(target, &visuals, primary)
}

pub(super) fn item_wetness(item: &ItemRecord, script: &ItemScript) -> Option<f32> {
    Some(wetness(&clothing(item, script)?))
}

fn wetness(tail: &ClothingTail) -> f32 {
    tail.wetness
        .filter(|value| value.is_finite())
        .unwrap_or(0.0)
        .clamp(0.0, 100.0)
}

pub(in crate::game) fn wear_visual(item: &ItemRecord, info: &ItemInfo) -> Option<ItemVisual> {
    item.visual().or_else(|| {
        Some(ItemVisual {
            full_type: info.full_type.clone(),
            clothing_item_name: info.script.clothing_item.clone()?,
            ..ItemVisual::default()
        })
    })
}

/// Clothing.load finishes with synchWithVisual. The editor sends raw
/// totals, but stock rebuilds them from every covered part, including Back.
pub(in crate::game) fn sync_edited_stains(item: &mut ItemRecord, info: &ItemInfo) -> Option<()> {
    let script = &info.script;
    if script.blood_location.is_empty() || !matches!(script.kind.as_str(), "clothing" | "alarmclockclothing") {
        return Some(());
    }
    let Some(visual) = wear_visual(item, info) else { return Some(()) };
    let mut tail = clothing(item, script)?;
    let mut count = 0;
    let mut totals = [0.0; 2];
    for kind in &script.blood_location {
        let parts = coverage(kind).into_iter().map(|part| part as usize);
        for index in parts.chain(covers_back(kind).then_some(17)) {
            count += 1;
            for (marks, total) in visual.arrays.iter().zip(&mut totals) {
                *total += f32::from(marks.get(index).copied().unwrap_or(0)) / 255.0 * 100.0;
            }
        }
    }
    let level = |sum| (sum > 0.0).then(|| sum / count as f32);
    tail.blood_level = level(totals[0]);
    tail.dirtyness = level(totals[1]);
    item.set_clothing_tail(&tail)
}

fn loss_per_hole(script: &ItemScript) -> u8 {
    let count: usize = script.blood_location.iter()
        .map(|kind| coverage(kind).len() + usize::from(covers_back(kind)))
        .sum();
    (usize::from(script.condition_max) / count.max(1)).max(1) as u8
}

fn covers(script: &ItemScript, part: Part) -> bool {
    script
        .blood_location
        .iter()
        .any(|kind| coverage(kind).contains(&part))
}

pub(super) fn clothing(item: &ItemRecord, script: &ItemScript) -> Option<ClothingTail> {
    match script.kind.as_str() {
        "clothing" => item.clothing(),
        "alarmclockclothing" => Some(item.alarm_clothing()?.clothing),
        _ => None,
    }
}

#[derive(Clone, Copy)]
enum Defense {
    Scratch,
    Bite,
    Bullet,
}

fn part_defense(item: &ItemRecord, info: &ItemInfo, part: Part, kind: Defense) -> f32 {
    let script = &info.script;
    let Some(tail) = clothing(item, script) else {
        return 0.0;
    };
    let Some(visual) = wear_visual(item, info) else {
        return 0.0;
    };
    if visual.arrays[2].get(part as usize).copied().unwrap_or(0) != 0 {
        return 0.0;
    }
    let mut defense = if item.condition().unwrap_or(script.condition_max) == 0 {
        0.0
    } else {
        match kind {
            Defense::Scratch => script.scratch_defense,
            Defense::Bite => script.bite_defense,
            Defense::Bullet => script.bullet_defense,
        }
        .min(100.0)
    };
    if part == Part::Neck {
        defense *= script.neck_protection.unwrap_or(1.0).min(1.0);
    }
    if let Some((_, patch)) = tail
        .patches
        .as_deref()
        .unwrap_or_default()
        .iter()
        .find(|(at, _)| *at as usize == part as usize)
    {
        let patch_defense = match kind {
            Defense::Scratch => patch.scratch_defense,
            Defense::Bite | Defense::Bullet => patch.bite_defense,
        };
        defense = if patch.has_hole { 0.0 } else { defense } + f32::from(patch_defense);
    }
    defense
}

#[cfg(test)]
mod tests {
    use super::*;
    use nec_game::{
        fixtures,
        scripts::{ScriptCatalog, ScriptName},
    };
    use nec_proto::classes::ClothingPatch;

    #[test]
    fn stock_camo_and_mask_defenses_apply_only_to_worn_items() {
        let media = nec_game::find_media_dir().unwrap();
        let data = nec_game::GameData::load(&media, "Muldraugh, KY").unwrap();
        let mut game = Game::new(data.inventory(Box::new(nec_persist::MemoryStore::new()), 417));
        game.prepare_character(1, "clothing", 0, &[], &[], &[]).unwrap();
        let root = ContainerId::PlayerInventory { player: 1 };
        let mut id = 100;
        let mut wear = |game: &mut Game, name: &str, slot: &str| {
            id += 1;
            let reg = game.inventory.catalog().lookup(name).unwrap();
            let item = game.inventory.build_item(reg, id).unwrap();
            game.inventory.insert_item(&root, item.clone()).unwrap();
            game.worn_garments.insert(1, vec![crate::game::worn_garment(&item, name, slot)]);
            Armor::read(game, 1).unwrap()
        };
        for variant in [
            "CamoDesert", "CamoGreen", "CamoUrban", "OliveDrab", "CamoDesertNew",
            "CamoMilius", "CamoTigerStripe",
        ] {
            let shirt = wear(&mut game, &format!("Base.Shirt_{variant}"), "base:shirt");
            assert_eq!(shirt.blade_defense(game.inventory.catalog(), Part::TorsoUpper), 7.0);
            assert_eq!(shirt.blunt_defense(game.inventory.catalog(), Part::TorsoUpper), 15.0);
            if variant != "CamoDesert" {
                let name = format!("Base.Shorts_{variant}Long");
                let shorts = wear(&mut game, &name, "base:pants");
                assert_eq!(shorts.blade_defense(game.inventory.catalog(), Part::UpperLegL), 10.0);
                assert_eq!(shorts.blunt_defense(game.inventory.catalog(), Part::UpperLegL), 20.0);
                assert_eq!(shorts.blade_defense(game.inventory.catalog(), Part::TorsoUpper), 0.0);
            }
        }
        for (name, defense) in [
            ("Hat_DustMask", 30.0),
            ("Hat_SurgicalMask", 15.0),
            ("Hat_RagBandanaMask", 15.0),
            ("Hat_BandanaMask", 15.0),
            ("Hat_BandanaMask_Green", 15.0),
            ("Hat_BandanaMaskTINT", 15.0),
        ] {
            let mut armor = wear(&mut game, &format!("Base.{name}"), "base:mask");
            let actual = armor.corpse_sickness_defense(game.inventory.catalog(), &game.health_rules, 0.01);
            assert_eq!(actual, defense, "{name}");
        }
    }

    #[test]
    fn edited_clothing_uses_visual_totals_including_back_and_empty_parts() {
        let catalog = ItemCatalog::from_scripts(&ScriptCatalog {
            items: vec![ScriptName { module: "Base".into(), name: "Shirt".into() }],
            item_scripts: vec![ItemScript {
                kind: "clothing".into(),
                clothing_item: Some("Shirt".into()),
                blood_location: vec!["ShirtNoSleeves".into()],
                ..ItemScript::default()
            }],
            ..ScriptCatalog::default()
        });
        let info = catalog.info(0).unwrap();
        let mut item = ItemRecord::fresh_clothing(0, 1, &ClothingTail {
            blood_level: Some(1.0), dirtyness: Some(1.0), wetness: Some(7.0),
            ..ClothingTail::default()
        });
        sync_edited_stains(&mut item, info).unwrap();
        let clean = item.clothing().unwrap();
        assert_eq!((clean.blood_level, clean.dirtyness, clean.wetness), (None, None, Some(7.0)));
        let mut visual = wear_visual(&item, info).unwrap();
        visual.arrays[0] = vec![0; 18];
        visual.arrays[0][17] = 255;
        visual.arrays[0][Part::HandL as usize] = 255;
        visual.arrays[1] = vec![0; 18];
        visual.arrays[1][Part::TorsoUpper as usize] = 51;
        item.set_visual(&visual).unwrap();
        sync_edited_stains(&mut item, info).unwrap();
        let tail = item.clothing().unwrap();
        assert_eq!(tail.blood_level, Some(100.0 / 3.0));
        assert_eq!(tail.dirtyness, Some(20.0 / 3.0));
    }

    #[test]
    fn penetration_tears_a_patch_and_pierces_the_next_intact_layer_on_a_second_hit() {
        let catalog = ItemCatalog::from_scripts(&ScriptCatalog {
            items: vec![ScriptName {
                module: "Base".into(),
                name: "Jacket".into(),
            }],
            item_scripts: vec![ItemScript {
                kind: "clothing".into(),
                clothing_item: Some("Jacket".into()),
                condition_max: 20,
                can_have_holes: true,
                blood_location: vec!["ShirtNoSleeves".into()],
                bullet_defense: 40.0,
                ..ItemScript::default()
            }],
            ..ScriptCatalog::default()
        });
        let part = Part::TorsoUpper;
        let patch = ClothingPatch {
            tailor_level: 4,
            fabric_type: 1,
            scratch_defense: 60,
            bite_defense: 9,
            has_hole: true,
            condition_gain: 2,
        };
        let inner = ItemRecord::fresh_clothing(0, 1, &ClothingTail::default());
        let mut outer = ItemRecord::fresh_clothing(
            0,
            2,
            &ClothingTail {
                patches: Some(vec![(part as i8, patch), (Part::TorsoLower as i8, patch)]),
                ..ClothingTail::default()
            },
        );
        let mut visual = wear_visual(&outer, catalog.info(0).unwrap()).unwrap();
        visual.arrays[0] = vec![0; 18];
        visual.arrays[0][9] = 80;
        visual.arrays[4] = vec![0; 18];
        visual.arrays[4][part as usize] = 255;
        outer.set_visual(&visual).unwrap();
        let worn = vec![
            super::super::super::worn_garment(&inner, "Base.Jacket", "Shirt"),
            super::super::super::worn_garment(&outer, "Base.Jacket", "Jacket"),
        ];
        let mut armor = Armor {
            inventory: ItemContainerData {
                items: vec![inner, outer],
                ..ItemContainerData::new("none", 50)
            },
            worn,
            skin: nec_proto::player::default_human_visual(),
            changed: BTreeSet::new(),
            skin_changed: false,
        };
        let mut rng = Rng::new(2);
        assert_eq!(armor.defense(&catalog, part), 49.0); // repaired patch uses bite defense
        armor.add_hole(&catalog, part, &mut rng);
        let outer = armor.item(2).unwrap();
        assert_eq!(outer.condition(), Some(12)); // 20 - patch 2 - 20 / 3 (including Back)
        assert_eq!(
            outer.clothing().unwrap().patches.unwrap(),
            [(Part::TorsoLower as i8, patch)]
        );
        let visual = outer.visual().unwrap();
        assert_eq!(visual.arrays[0][9], 80);
        assert_eq!(visual.arrays[2][part as usize], 255);
        assert_eq!(visual.arrays[4][part as usize], 0);
        assert_eq!(armor.defense(&catalog, part), 40.0);
        armor.add_hole(&catalog, part, &mut rng);
        assert_eq!(armor.item(1).unwrap().condition(), Some(14));
        assert_eq!(armor.defense(&catalog, part), 0.0);
        assert!(!armor.skin_changed);
        armor.add_hole(&catalog, part, &mut rng);
        assert!(armor.skin_changed);
        assert_eq!(
            nec_proto::lifecycle::human_visual_length(&armor.skin),
            Some(armor.skin.len())
        );
        armor.basic_patch(&catalog, part).unwrap();
        let patched = armor.item(2).unwrap();
        assert_eq!(patched.condition(), Some(12));
        assert_eq!(patched.clothing().unwrap().patches.unwrap(), [(Part::TorsoLower as i8, patch)]);
        assert_eq!(patched.visual().unwrap().arrays[2][part as usize], 0);
        assert_eq!(patched.visual().unwrap().arrays[3][part as usize], 255);
        assert_eq!(armor.item(1).unwrap().visual().unwrap().arrays[2][part as usize], 255);
        armor.hole_at(&catalog, None, &mut rng);
        let visual = armor.item(2).unwrap().visual().unwrap();
        assert_eq!(visual.arrays[2][17], 255);
        assert_eq!(visual.arrays[3][part as usize], 255);
    }

    #[test]
    fn a_failed_firearm_wear_commit_keeps_the_old_appearance_and_item() {
        let mut fixture = fixtures::World::new();
        let id = fixture.give_player(ItemRecord::fresh_clothing(5, 0, &ClothingTail::default()));
        fixture.fail_next_store_commit();
        let mut game = Game::new(fixture.inventory);
        game.worn_garments.insert(1, Vec::new());
        let mut armor = Armor::read(&mut game, 1).unwrap();
        let entry = armor.item_index(id).unwrap();
        armor.inventory.items[entry].set_condition(0).unwrap();
        armor.changed.insert(id);
        assert!(armor.commit(&mut game, 1, Vec::new()).is_err());
        assert!(game.outbox.is_empty());
        assert!(!game.visuals.contains_key(&1));
        assert_eq!(
            game.inventory.player_inventory(1).unwrap().items[0].condition(),
            None
        );
    }
}
