//! Stock brush sprites and negotiated debug script edits. Resolve all clothing
//! on the authority, never accept a serialized object or inventory from Lua.
use super::{At, Form, Game, Object, PacketType};
use nec_game::{inventory::ItemEdit, object_state};
use nec_persist::{Key, StoreWrite};
use nec_proto::{
    inventory::{self, ContainerId},
    item::{saved_order, ItemContainerData},
    map_object::{mannequin_body, ObjectBody, CLASS_MANNEQUIN},
    table::Command,
};
use serde::{Deserialize, Serialize};
use std::{collections::HashMap, io, path::Path};

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(in crate::game) struct Display {
    script: String,
    female: bool,
    pose: String,
    texture: String,
    direction: u8,
    worn: Vec<(String, i32)>,
}
impl Display {
    pub(super) fn body(&self, inventory: Option<&ItemContainerData>) -> ObjectBody {
        let mut empty = ItemContainerData::new("mannequin", 50);
        empty.explored = true;
        ObjectBody::Custom {
            class: CLASS_MANNEQUIN,
            special: false,
            header: 0,
            body: mannequin_body(
                self.direction,
                self.female,
                &self.script,
                &self.pose,
                &self.texture,
                inventory.unwrap_or(&empty),
                &self.worn,
            ),
        }
    }
}

#[derive(Default)]
pub(super) struct Scripts(HashMap<String, (Display, String)>);

#[cfg(test)]
#[test]
fn installed_mannequin_scripts_have_stock_sprite_defaults_and_outfits() {
    let assets = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
    let scripts = Scripts::load(&assets).unwrap();
    assert_eq!(scripts.0.len(), 30);
    let table = nec_game::outfit_table::OutfitTable::parse(
        &std::fs::read_to_string(assets.join("clothing/clothing.xml")).unwrap(),
    );
    for (display, outfit) in scripts.0.values() {
        let names = if display.female {
            &table.female
        } else {
            &table.male
        };
        assert!(
            outfit.is_empty() || outfit == "none" || names.contains(outfit),
            "{} references {outfit}",
            display.script
        );
    }
    for n in (65..=70).chain(73..=78) {
        let (script, direction) = initial(&format!("location_shop_mall_01_{n}")).unwrap();
        let display = &scripts.0[script].0;
        assert_eq!(display.female, script.starts_with("Female"));
        assert_eq!(direction == 4, display.pose == "pose02");
    }
}
impl Scripts {
    pub(super) fn load(media: &Path) -> io::Result<Self> {
        let path = media.join("scripts/generated/mannequins.txt");
        if !path.try_exists()? {
            return Ok(Self::default());
        }
        let source = std::fs::read_to_string(path)?;
        let mut scripts = Self::default();
        for block in source.split("mannequin ").skip(1) {
            let Some((name, body)) = block.split_once('{') else {
                continue;
            };
            let Some((fields, _)) = body.split_once('}') else {
                continue;
            };
            let fields: HashMap<_, _> = fields
                .split(',')
                .filter_map(|s| s.split_once('='))
                .map(|(k, v)| (k.trim(), v.trim()))
                .collect();
            let (Some(&female), Some(&pose), Some(&texture)) = (
                fields.get("female"),
                fields.get("pose"),
                fields.get("texture"),
            ) else {
                continue;
            };
            let Ok(female) = female.parse() else { continue };
            let script = name.trim().to_owned();
            let outfit = fields.get("outfit").copied().unwrap_or_default();
            scripts.0.insert(
                script.clone(),
                (
                    Display {
                        script,
                        female,
                        pose: pose.into(),
                        texture: texture.into(),
                        direction: 0,
                        worn: vec![],
                    },
                    outfit.into(),
                ),
            );
        }
        Ok(scripts)
    }
    pub(super) fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

// IsoMannequin.getPropertiesFromSprite, IsoDirections.S=4, SE=5.
pub(super) fn initial(name: &str) -> Option<(&'static str, u8)> {
    let tile = name.strip_prefix("location_shop_mall_01_")?;
    Some(match tile {
        "65" => ("FemaleWhite01", 5),
        "66" => ("FemaleWhite02", 4),
        "67" => ("FemaleWhite03", 5),
        "68" => ("MaleWhite01", 5),
        "69" => ("MaleWhite02", 4),
        "70" => ("MaleWhite03", 5),
        "73" => ("FemaleBlack01", 5),
        "74" => ("FemaleBlack02", 4),
        "75" => ("FemaleBlack03", 5),
        "76" => ("MaleBlack01", 5),
        "77" => ("MaleBlack02", 4),
        "78" => ("MaleBlack03", 5),
        _ => return None,
    })
}

impl Game {
    pub(super) fn restore_editor_mannequin(&self, row: &mut Object) {
        // Legacy bare brush rows never owned clothing. Don't roll loot on load.
        if let Some((script, direction)) = initial(&row.name) {
            if let Some((display, _)) = self.topology.mannequins.0.get(script) {
                row.form = Form::Mannequin(Display {
                    direction,
                    ..display.clone()
                });
            }
        }
    }

    fn dressed_mannequin(
        &mut self,
        script: &str,
        direction: u8,
    ) -> Option<(Display, ItemContainerData)> {
        let (mut display, mut outfit) = self.topology.mannequins.0.get(script)?.clone();
        display.direction = direction;
        let female = display.female;
        let rng = &mut self.appearance_rng;
        if outfit.is_empty() {
            // OutfitManager.GetRandomNonProfessionalOutfit.
            outfit = format!("Generic0{}", rng.below(5) + 1);
            if rng.below(4) == 0 {
                let choices = if female {
                    ["Mannequin1", "Mannequin2", "Classy"]
                } else {
                    ["Classy", "Tourist", "MallSecurity"]
                };
                outfit = choices[rng.below(3) as usize].to_owned();
            }
        }
        let garments = if outfit.eq_ignore_ascii_case("none") {
            vec![]
        } else {
            self.outfits.as_ref()?.0.mannequin_garments(
                &outfit,
                female,
                rng.next_u64(),
                self.inventory.catalog(),
            )?
        };
        let mut dressed = self.inventory.dress_outfit(garments, vec![]);
        dressed.container.kind = "mannequin".into();
        dressed.container.capacity = 50;
        dressed.container.explored = true;
        let order = saved_order(&dressed.container.items);
        for (location, index) in dressed.worn {
            display
                .worn
                .push((location, order.get(index as usize)?.id()));
        }
        Some((display, dressed.container))
    }

    pub(super) fn create_editor_mannequin(&mut self, actor: i16, command: &Command) -> Option<()> {
        if command.args.len() != 1
            || !self.topology.property_editors.contains(&actor)
            || !self.has_capability(actor, "UseDebugContextMenu")
            || self.dead.contains(&actor)
            || self.pending_player_deaths.contains_key(&actor)
            || !self.positions.contains_key(&actor)
        {
            return None;
        }
        let (display, items) = self.dressed_mannequin(command.text("script")?, 0)?;
        let name = if display.female {
            "location_shop_mall_01_65"
        } else {
            "location_shop_mall_01_68"
        };
        let tiles = self.map.as_ref()?.tiles();
        let sprite = tiles.sprite_id(name)?;
        let tile = tiles.moveable_by_id(sprite)?;
        let mut bytes = nec_proto::WORLD_VERSION.to_be_bytes().to_vec();
        display.body(Some(&items)).write_save(sprite, &mut bytes);
        let id = self.inventory.allocate_container_id();
        let catalog = self.inventory.catalog();
        let item = nec_game::item_build::moveable_record(
            catalog.lookup("Base.Moveable")?,
            id,
            name,
            tile,
        )?;
        let weight = nec_game::item_build::moveable_body(name, tile).1
            + items.items.iter().map(|i| catalog.weight(i)).sum::<f32>();
        let item = item.with_custom_weight(weight)?.with_byte_data(&bytes)?;
        let edit = ItemEdit {
            container: ContainerId::PlayerInventory { player: actor },
            remove: None,
            insert: Some(item),
        };
        let committed = self.inventory.commit_item_edits(&[edit], vec![]).ok()?;
        self.inventory.reserve_item_ids(&items);
        self.send_medical_edits(actor, committed);
        Some(())
    }

    pub(super) fn edit_mannequin(
        &mut self,
        at: At,
        index: i16,
        name: &str,
        script: &str,
    ) -> Option<()> {
        let (_, row) = self.dynamic_object(at, index.into())?;
        let Form::Mannequin(display) = &row.form else {
            return None;
        };
        if row.name != name || self.map.as_ref()?.tiles().sprite_id(name)? != row.sprite {
            return None;
        }
        let (display, id) = (display.clone(), row.id);
        // Never discard a player deposit when replacing a generated outfit.
        let items = self.inventory.built_contents(id)?;
        if items
            .items
            .iter()
            .any(|i| !display.worn.iter().any(|(_, id)| *id == i.id()))
        {
            return None;
        }
        self.store_mannequin(
            at,
            index,
            self.objects_on_site(at),
            script,
            display.direction,
            None,
        )
    }

    pub(super) fn store_mannequin(
        &mut self,
        at: At,
        index: i16,
        mut rows: Vec<Object>,
        script: &str,
        direction: u8,
        brush: Option<&[u8]>,
    ) -> Option<()> {
        let local = self.site(at)?.dynamic_slot(index as usize)?;
        let row = rows.get_mut(local)?;
        let id = row.id;
        let (display, items) = self.dressed_mannequin(script, direction)?;
        let mut state = Vec::new();
        display
            .body(Some(&items))
            .write_save(row.sprite, &mut state);
        row.form = Form::Mannequin(display);
        let (x, y, z) = at;
        let packet = inventory::encode_chunk_object_state(
            x.div_euclid(8) as i16,
            y.div_euclid(8) as i16,
            &[inventory::ObjectState {
                xyz: (x.rem_euclid(8) + y.rem_euclid(8) * 8 + z * 64) as i16,
                object_index: index,
                name_hash: inventory::java_string_hash(object_state::MANNEQUIN),
                state,
            }],
        )?;
        let write = StoreWrite::put(
            Key::Meta(format!("m8:built-container:{id}")),
            items.encode(),
        );
        self.commit_topology(at, rows, &[], vec![write]).ok()?;
        self.inventory.forget_built_contents(id);
        self.inventory.reserve_item_ids(&items);
        if let Some(bytes) = brush {
            self.announce_m8_square(at, PacketType::AddObjectToMap, bytes.to_owned());
        }
        self.announce_m8_square(at, PacketType::ChunkObjectStateResponse, packet);
        Some(())
    }
}
