use super::{animal, butchery, poultry_genetics, At, Game, Location, Place, Record, STATE};
use nec_game::{inventory::ItemEdit, land_traps::Animal, loot::Rng};
use nec_persist::{Key, StoreWrite};
use nec_proto::{
    classes::{FoodTail, LuaTable, LuaValue},
    inventory::ContainerId,
    item::{ItemContainerData, ItemRecord},
    lifecycle::DeadBody,
    table::Value,
    PacketType,
};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

#[derive(Clone, Debug)]
pub(super) struct SpeciesData {
    min_mating_age: u32,
    stage_start: u32,
    age_to_grow: u32,
    hunger: f32,
    thirst: f32,
    weight: (f32, f32),
    size: (f32, f32),
    skins: BTreeMap<String, String>,
    gene_rosters: BTreeMap<String, poultry_genetics::Roster>,
}

impl SpeciesData {
    pub(super) fn read(
        source: &str,
        group: &str,
        kind: &str,
        young: &str,
        mating_age: Option<i32>,
        number: &impl Fn(&str) -> Option<f32>,
        genes: Option<&poultry_genetics::Definitions>,
    ) -> Option<Self> {
        let stage_age = |stage| {
            let key =
                format!("AnimalDefinitions.stages[\"{group}\"].stages[\"{stage}\"].ageToGrow =");
            source
                .lines()
                .find_map(|line| line.trim().strip_prefix(&key))
                .and_then(|value| {
                    super::authored_number(value.split("--").next()?.trim().trim_end_matches(';'))
                })
                .map(|age| age.max(0.0) as u32)
        };
        let skin_prefix = format!("AnimalDefinitions.breeds[\"{group}\"].breeds[\"");
        let male = matches!(kind, "rabbuck" | "mouse" | "rat" | "raccoonboar");
        let skin_property = if kind == young {
            "textureBaby"
        } else if male {
            "textureMale"
        } else {
            "texture"
        };
        let textures = source.lines().filter_map(|line| {
            let (breed, property) = line.trim().strip_prefix(&skin_prefix)?.split_once("\"].")?;
            let (property, value) = property.split_once('=')?;
            let value = value.split('"').nth(1)?;
            Some((breed, property.trim(), value))
        });
        let mut skins = BTreeMap::new();
        for (breed, property, value) in textures {
            if property == skin_property {
                skins.insert(breed.to_owned(), value.to_owned());
            } else if property == "texture" {
                skins
                    .entry(breed.to_owned())
                    .or_insert_with(|| value.to_owned());
            }
        }
        let stage_start = if kind == young {
            0
        } else {
            stage_age(young).unwrap_or(0)
        };
        let gene_rosters = skins
            .keys()
            .filter_map(
                |breed| match genes?.trapped_roster(source, group, breed, kind) {
                    Ok(roster) => Some((breed.clone(), roster)),
                    Err(reason) => {
                        eprintln!(
                            "land trap animal {kind}/{breed} genome is unavailable: {reason}"
                        );
                        None
                    }
                },
            )
            .collect();
        Some(Self {
            min_mating_age: mating_age.map_or(stage_start, |age| age.max(0) as u32),
            stage_start,
            age_to_grow: stage_age(kind).unwrap_or(0),
            hunger: number("hungerMultiplier").unwrap_or(0.0),
            thirst: number("thirstMultiplier").unwrap_or(0.0),
            weight: (number("minWeight")?, number("maxWeight")?),
            size: (number("minSize")?, number("maxSize")?),
            skins,
            gene_rosters,
        })
    }

    pub(super) fn average_weight(&self) -> f32 {
        (self.weight.0 + self.weight.1) / 2.0
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(super) struct CaughtBody {
    pub(super) breed: String,
    pub(super) weight: f32,
    pub(super) size: f32,
}

pub(in crate::game) struct Grant {
    id: i16,
    record: Record,
    pub edit: ItemEdit,
    pub writes: Vec<StoreWrite>,
    pub grip: Option<(i32, i32)>,
    pub xp: f32,
    resistance: Option<f32>,
    needs: super::needs::Needs,
}

pub(in crate::game) struct Release {
    id: i16,
    actor: i16,
    at: At,
    record: Record,
    item: ItemRecord,
    pub write: StoreWrite,
}

pub(in crate::game) fn scale_catch_food(food: &mut FoodTail, size: u32) -> f32 {
    let base_hunger = food.base_hunger.or(food.hunger_change).unwrap_or(0.0);
    let factor = if base_hunger < 0.0 {
        size as f32 / (-100.0 * base_hunger)
    } else {
        1.0
    };
    food.base_hunger = Some(-(size as f32) / 100.0);
    food.hunger_change = Some(
        food.hunger_change
            .map_or(-(size as f32) / 100.0, |hunger| hunger * factor),
    );
    if let Some(nutrition) = &mut food.nutrition {
        for value in nutrition {
            *value *= factor;
        }
    }
    factor
}

impl Game {
    pub(in crate::game) fn stage_caught_animal_release(
        &self,
        actor: i16,
        at: At,
        item: &ItemRecord,
    ) -> Result<Option<Release>, &'static str> {
        let Some((id, mut record)) = self.animals.records.iter().find_map(|(&id, record)| {
            matches!(record.place, Place::Item(item_id) if item_id == item.id())
                .then(|| (id, record.clone()))
        }) else {
            return Ok(None);
        };
        if self.water_tile(at) || self.site(at).is_none() {
            return Err("invalid animal release square");
        }
        record.position = [at.0 as f32 + 0.5, at.1 as f32 + 0.5, at.2 as f32];
        record.origin = at;
        record.place = Place::Ground;
        record.hutch_slot = None;
        self.stage_animal_maturity(&mut record);
        let write = record.write()?;
        Ok(Some(Release {
            id,
            actor,
            at,
            record,
            item: item.clone(),
            write,
        }))
    }

    pub(in crate::game) fn publish_caught_animal_release(&mut self, release: Release) {
        self.animals.records.insert(release.id, release.record);
        self.animals.next_relevance = 0;
        self.announce_m8_square(
            release.at,
            PacketType::AnimalCommand,
            animal::trap_drop(release.id, release.actor, release.at, &release.item),
        );
    }

    pub(super) fn random_animal(
        &self,
        at: At,
        kind: &str,
        breed: &str,
        rng: &mut Rng,
    ) -> Result<(i16, Record, super::Species, BTreeMap<String, f32>), &'static str> {
        let id = self
            .animals
            .next
            .checked_add(1)
            .ok_or("animal IDs exhausted")?;
        let (record, species, parameters) = self.random_animal_record(id, at, kind, breed, rng)?;
        Ok((id, record, species, parameters))
    }

    // A chunk can create several animals in one ordered transaction. The
    // caller reserves consecutive IDs without advancing the live cursor.
    pub(super) fn random_animal_record(
        &self,
        id: i16,
        at: At,
        kind: &str,
        breed: &str,
        rng: &mut Rng,
    ) -> Result<(Record, super::Species, BTreeMap<String, f32>), &'static str> {
        let species = self
            .animals
            .species
            .get(kind)
            .cloned()
            .ok_or("unknown caught animal species")?;
        let data = species
            .trapping
            .as_ref()
            .ok_or("missing caught animal life history")?;
        let genome = data
            .gene_rosters
            .get(breed)
            .map_or_else(Vec::new, |roster| roster.generate(rng.next_u64()));
        let parameters: BTreeMap<_, _> = genome
            .iter()
            .filter_map(|raw| {
                let gene = animal::AnimalGene::read(&mut nec_proto::Reader::new(raw)).ok()?;
                let value = gene.expressed().value;
                Some((gene.name, value))
            })
            .collect();
        // Keep the caught animal and the carried item on the same saved expression.
        let trait_value = |name| parameters.get(name).copied();
        let growth = (data.age_to_grow as f32
            * (1.25 - trait_value("agetogrow").unwrap_or(1.0) / 4.0)) as u32;
        let age = data
            .min_mating_age
            .saturating_add(rng.below(growth.saturating_sub(5)))
            .max(data.stage_start);
        let mut record =
            self.newborn_animal(id, kind.to_owned(), at, self.world_age - f64::from(age) * 24.0);
        record.updated = self.world_age;
        record.next_dung = self.world_age + 24.0;
        record.yield_at = self.world_age + 24.0;
        let progress = ((age - data.stage_start) as f32 / growth.max(1) as f32).min(1.0);
        let grown = |(min, max): (f32, f32), gene| {
            (min + (max - min) * progress) * trait_value(gene).unwrap_or(1.0)
        };
        record.trapped = Some(CaughtBody {
            breed: breed.to_owned(),
            weight: grown(data.weight, "maxweight"),
            size: grown(data.size, "maxsize"),
        });
        record.genome = genome;
        Ok((record, species, parameters))
    }

    pub(in crate::game) fn stage_caught_animal(
        &mut self,
        actor: i16,
        at: At,
        catch: &Animal,
        hours: u32,
        rng: &mut Rng,
    ) -> Result<Grant, &'static str> {
        let kind = catch
            .species
            .get(rng.below(catch.species.len() as u32) as usize)
            .ok_or("missing caught animal species")?;
        let breed = catch
            .breeds
            .get(rng.below(catch.breeds.len() as u32) as usize)
            .ok_or("missing caught animal breed")?;
        let (id, mut record, species, parameters) = self.random_animal(at, kind, breed, rng)?;
        let trait_value = |name| parameters.get(name).copied();
        let resistance = trait_value("resistance");
        let data = species.trapping.as_ref().ok_or("missing caught animal life history")?;
        if let Some(&(x, y, z)) = self.positions.get(&actor) {
            record.position = [x, y, z];
        }
        let mut xp = 0.0;
        if catch.live {
            xp = (10 + rng.below(10)) as f32;
            let elapsed = hours.saturating_add(rng.below(15));
            let hunger_rate =
                data.hunger * trait_value("hungerresistance").map_or(1.0, |value| 2.0 - value);
            let thirst_rate =
                data.thirst * trait_value("thirstresistance").map_or(1.0, |value| 2.0 - value);
            let damage = species.health_loss_multiplier
                * resistance.map_or(1.0, |value| (1.5 - value) / 3.0);
            let hungry = |start: f32, rate: f32| {
                if rate <= 0.0 {
                    elapsed
                } else {
                    (((0.8 - start) / rate).floor().max(0.0) as u32).min(elapsed)
                }
            };
            let safe_hours =
                hungry(record.hunger, hunger_rate).min(hungry(record.thirst, thirst_rate));
            record.hunger = (record.hunger + hunger_rate * elapsed as f32).min(1.0);
            record.thirst = (record.thirst + thirst_rate * elapsed as f32).min(1.0);
            record.health = (record.health - (elapsed - safe_hours) as f32 * damage).max(0.0);
        }
        let (edit, grip) = if catch.live && record.health > 0.0 {
            let (item_id, edit) = self.carry_animal(actor, id, &mut record, &species)?;
            (edit, Some((item_id, item_id)))
        } else {
            let size = catch.min_size + rng.below(catch.max_size.saturating_sub(catch.min_size));
            xp += (size as f32 / 3.0).max(3.0);
            let registry = self
                .inventory
                .catalog()
                .lookup("Base.CorpseAnimal")
                .ok_or("corpse item unavailable")?;
            let item_id = self.inventory.allocate_container_id();
            let container = self.inventory.allocate_container_id();
            let mut food = self
                .inventory
                .build_item(registry, item_id)
                .and_then(|item| item.food())
                .ok_or("corpse food layout unavailable")?;
            scale_catch_food(&mut food, size);
            food.last_aged = self.world_age as f32;
            record.health = 0.0;
            record.place = Place::CarcassItem(item_id);
            let inventory = ItemContainerData::new("inventorymale", 8);
            let mut carcass = butchery::Carcass::new(id, container, self.world_age, &species, record.weight(&species));
            carcass.inventory = Some(inventory.encode());
            record.carcass = Some(carcass);
            let view = record.view_at(id, &species, Location::Ground, self.world_age, false, self.start);
            let fields = record.butchery_data(&species, self.world_age);
            let skin = data.skins.get(breed).unwrap_or(&species.texture);
            let appearance = animal::corpse_appearance(
                &view,
                skin,
                record.corpse_textures(&species),
                id,
                container,
                self.world_age as f32,
                0,
                &fields,
            );
            let saved = DeadBody::encode_saved(&appearance, &inventory)
                .map_err(|_| "caught carcass encoding failed")?;
            let lua_data = LuaTable(
                fields
                    .into_iter()
                    .filter_map(|(key, value)| {
                        let Value::Text(key) = key else { return None };
                        let value = match value {
                            Value::Text(text) => LuaValue::Str(text),
                            Value::Number(number) => LuaValue::Num(number),
                            Value::Bool(flag) => LuaValue::Bool(flag),
                            _ => return None,
                        };
                        Some((LuaValue::Str(key), value))
                    })
                    .collect(),
            );
            let item = ItemRecord::fresh_carcass(
                registry,
                item_id,
                &format!("Animal carcass ({kind})"),
                view.weight,
                &saved,
                &food,
            )
            .and_then(|item| item.with_mod_data(&lua_data))
            .ok_or("caught carcass item encoding failed")?;
            (
                ItemEdit {
                    container: ContainerId::PlayerInventory { player: actor },
                    remove: None,
                    insert: Some(item),
                },
                None,
            )
        };
        let writes = vec![
            record.write()?,
            StoreWrite::put(Key::Meta(STATE.to_owned()), id.to_be_bytes().to_vec()),
        ];
        Ok(Grant {
            needs: super::needs::Needs::read(&record, true)?,
            id,
            record,
            edit,
            writes,
            grip,
            xp,
            resistance,
        })
    }

    pub(in crate::game) fn publish_caught_animal(&mut self, grant: Grant) {
        self.animals.next = self.animals.next.max(grant.id);
        let at = grant.record.at();
        let living = grant.grip.is_some();
        self.animals
            .live_resistance
            .insert(grant.record.id, grant.resistance);
        self.animals.needs.insert(grant.record.id, grant.needs);
        self.animals.records.insert(grant.id, grant.record);
        self.animals.next_relevance = 0;
        if living {
            if let (ContainerId::PlayerInventory { player }, Some(item)) =
                (grant.edit.container, grant.edit.insert)
            {
                self.announce_m8_square(
                    at,
                    PacketType::AnimalCommand,
                    animal::trap_pickup(grant.id, player, &item),
                );
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    #[test]
    fn stock_caught_breeds_load_their_authored_genes() {
        let assets = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
        let traps = nec_game::land_traps::Definitions::load(&assets).unwrap();
        let species = super::super::populate_species(&assets);
        for animal in traps.animals.iter().filter(|animal| animal.live) {
            for name in &animal.species {
                let data = species[name].trapping.as_ref().unwrap();
                for breed in &animal.breeds {
                    let roster = data
                        .gene_rosters
                        .get(breed)
                        .unwrap_or_else(|| panic!("missing {name}/{breed} roster"));
                    assert!(roster.contains("maxsize"), "{name}/{breed}");
                }
            }
        }
    }
}
