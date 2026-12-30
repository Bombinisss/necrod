//! ISMoveableSpriteProps saves a built container's thumpable parameters on
//! the moveable. Rebuild the entity from the authoritative recipe and item.
use super::{BuildRecipe, Form, FurnitureBuild, Game, Kind, Object};
use nec_proto::classes::{LuaTable, LuaValue};
use nec_proto::item::ItemRecord;

impl Object {
    pub(super) fn unlocked_storage(&self) -> bool {
        matches!(&self.form, Form::Thumpable {
            container: true, padlocked: false, lock_code: 0, lock_key: -1,
            entity_build: Some(build), ..
        } if build.storage.is_some())
    }

    pub(super) fn storage_mod_data(&self, condition: Option<(u8, u8)>) -> LuaTable {
        let mut data = LuaTable::default();
        data.insert_str("name", &self.name);
        data.insert_num("health", self.health.into());
        data.insert_num("maxHealth", self.max_health.into());
        data.insert_str("thumpSound", "ZombieThumpGeneric");
        data.insert_bool("canBeLockedByPadlock", true);
        if let Some((value, max)) = condition {
            let mut item = LuaTable::default();
            item.insert_num("value", value.into());
            item.insert_num("max", max.into());
            data.0.push((LuaValue::Str("itemCondition".into()), LuaValue::Table(item)));
        }
        data
    }
}

impl Game {
    fn storage_face(&self, name: &str, sprite: i32) -> Option<(&BuildRecipe, u8)> {
        let recipe = self.topology.recipes.get(name)?;
        if recipe.kind != Kind::Container || !recipe.footprint.is_empty() {
            return None;
        }
        let tiles = self.map.as_ref()?.tiles();
        let tile = tiles.moveable_by_id(sprite)?;
        if tile.grid.is_some() || tile.custom_item().is_some() || tile.emits_light()
            || tile.get("PickUpTool").is_some() || tile.get("PlaceTool").is_some()
            || self.furniture_storage(sprite).is_none()
        {
            return None;
        }
        let face = [&recipe.west, &recipe.north, &recipe.east, &recipe.south]
            .iter().position(|f| f.as_deref().and_then(|s| tiles.sprite_id(s)) == Some(sprite))?;
        Some((recipe, face as u8 + 1))
    }

    pub(super) fn movable_storage(&self, row: &Object, sprite: i32) -> bool {
        row.unlocked_storage() && self.storage_face(&row.name, sprite).is_some()
            && self.furniture_storage(sprite) == row.container()
    }

    pub(super) fn restore_storage(
        &self, item: &ItemRecord, sprite: i32, id: i32,
    ) -> Option<Object> {
        let data = item.mod_data()?;
        let name = data.get_str("name")?;
        let original = self.map.as_ref()?.tiles().sprite_id(&item.moveable()?.world_sprite)?;
        self.storage_face(name, original)?;
        let (recipe, rotation) = self.storage_face(name, sprite)?;
        let health = data.get_num("health")?;
        let max = data.get_num("maxHealth")?;
        if !(0.0..=max).contains(&health) || (health == 0.0 && max != 0.0)
            || health != (health as i32) as f64 || max != (max as i32) as f64
            || data.get_bool("canBeLockedByPadlock") != Some(true)
            || data.get_num("lockedByKeyId").is_some() || data.get_num("lockedByCode").is_some()
        {
            return None;
        }
        let maximum = self.inventory.catalog().info(item.registry_id())?.script.condition_max;
        let storage = self.furniture_storage(sprite)?;
        if self.furniture_storage(original)? != storage { return None; }
        let build = FurnitureBuild {
            time: recipe.time,
            entity_style: recipe.entity_style.clone(),
            against_wall: recipe.against_wall,
            corner: recipe.corner.clone(),
            storage: Some(storage),
            rotation,
            crafting_bank: recipe.crafting_bank.clone(),
            completion_sound: recipe.completion_sound.clone(),
            material_order: Vec::new(),
            moved_condition: Some((item.condition().unwrap_or(maximum), maximum)),
        };
        Some(Object {
            id, sprite, name: name.into(),
            health: health as i32, max_health: max as i32,
            form: Form::Thumpable {
                entity_build: Some(Box::new(build)),
                finish: None, materials: Default::default(), north: false, frame: false,
                door: false, open: false, open_sprite: None, lock_key: -1, lock_code: 0,
                padlocked: false, container: true,
            },
        })
    }
}
