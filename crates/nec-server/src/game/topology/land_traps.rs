use super::{position_square, At, BuildJob, Form, Object, MAX_DYNAMIC_OBJECTS};
use crate::game::{
    farming::{field, global_row},
    Game, Target,
};
use nec_game::inventory::ItemEdit;
use nec_proto::inventory::ContainerId;
use nec_proto::map_object::ObjectBody;
use nec_proto::services::{put_i16, put_i32, put_i64, put_utf};
use nec_proto::table::{self, Table, Value};
use nec_proto::timed_action::{Argument, Arguments};
use nec_proto::PacketType;
use nec_world::ObjectClass;
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;

mod actions;
mod lifecycle;
pub(in crate::game) use actions::Job;

const SYSTEM: &str = "trap";
const HEALTH: i32 = 50;

#[derive(Clone)]
pub(super) struct Placement {
    container: ContainerId,
    item: i32,
    trap_type: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(in crate::game) struct LandTrap {
    pub(super) trap_type: String,
    open_sprite: String,
    closed_sprite: String,
    open_sprite_id: i32,
    north: bool,
    zone: String,
    zones: BTreeSet<String>,
    owner: String,
    skill: u8,
    #[serde(default)]
    bait: Option<String>,
    #[serde(default)]
    bait_age: f32,
    #[serde(default)]
    bait_hunger: f32,
    #[serde(default)]
    last_update: f64,
    #[serde(default)]
    caught: Option<String>,
    #[serde(default)]
    caught_hours: u32,
    #[serde(default)]
    processed_hour: Option<i64>,
}

impl LandTrap {
    fn fields(&self) -> Table {
        let text = |s: &str| Value::Text(s.to_owned());
        vec![
            field("trapType", text(&self.trap_type)),
            field("trapBait", text(self.bait.as_deref().unwrap_or_default())),
            field("trapBaitDay", Value::Number(f64::from(self.bait_age))),
            field(
                "animalAliveHour",
                Value::Number(f64::from(self.caught_hours)),
            ),
            field("lastUpdate", Value::Number(self.last_update)),
            field(
                "baitAmountMulti",
                Value::Number(f64::from(self.bait_hunger)),
            ),
            field(
                "animal",
                self.caught
                    .as_deref()
                    .map_or_else(|| Value::Table(Vec::new()), text),
            ),
            field("animalHour", Value::Number(0.0)),
            field("openSprite", text(&self.open_sprite)),
            field("closedSprite", text(&self.closed_sprite)),
            field(
                "zones",
                Value::Table(
                    self.zones
                        .iter()
                        .map(|name| (text(name), text(name)))
                        .collect(),
                ),
            ),
            field("zone", text(&self.zone)),
            field("player", text(&self.owner)),
            field("trappingSkill", Value::Number(f64::from(self.skill))),
            field("destroyed", Value::Bool(false)),
        ]
    }

    pub(super) fn blocks_square(&self) -> bool {
        !matches!(
            self.open_sprite.as_str(),
            "constructedobjects_01_16" | "constructedobjects_01_18"
        )
    }

    fn discard_bait(&mut self) {
        self.bait = None;
        self.bait_age = 0.0;
    }

    fn clear_catch(&mut self) {
        self.caught = None;
        self.caught_hours = 0;
    }

    pub(super) fn body(&self, row: &Object) -> ObjectBody {
        let mut body = vec![8]; // Literal IsoObject name.
        put_utf(&mut body, &row.name);
        // IsoThumpable keeps its own mod data table after the base object.
        let mut flags = 8 | 32 | 128 | 4_194_304;
        if self.north {
            flags |= 4;
        }
        if row.health != row.max_health {
            flags |= 16;
        }
        flags |= if self.blocks_square() {
            8_388_608 | 16_777_216
        } else {
            65_536
        };
        put_i64(&mut body, flags);
        put_i32(&mut body, row.max_health);
        if row.health != row.max_health {
            put_i32(&mut body, row.health);
        }
        // The constructor's closed sprite is the placed sprite. Trapping changes the tile via mod data.
        put_i32(&mut body, self.open_sprite_id);
        put_i32(&mut body, 1);
        table::write_save(&self.fields(), &mut body);
        ObjectBody::Custom {
            class: 18,
            special: true,
            header: 4,
            body,
        }
    }
}

impl Game {
    pub(super) fn land_trap_build_request(
        &mut self,
        actor: i16,
        id: u8,
        at: At,
        north: bool,
        sprite: &str,
        data: &Arguments,
    ) -> Option<BuildJob> {
        if !matches!(Argument::named(data, "Name"), Some(Argument::Text(name)) if name == "Trap") {
            return None;
        }
        let Argument::Table(args) = Argument::named(data, "Arguments")? else {
            return None;
        };
        let Argument::Item(container, item) = Argument::named(args, "trap")? else {
            return None;
        };
        let mut container = container.clone();
        self.resolve_container_player(actor, &mut container);
        let record = self.own_inventory_item(actor, &container, *item)?;
        let trap_type = self
            .inventory
            .catalog()
            .info(record.registry_id())?
            .full_type
            .clone();
        let def = self.topology.land_traps.traps.get(&trap_type)?;
        if def.sprites(north).0 != sprite {
            return None;
        }
        let sprite = self.map.as_ref()?.tiles().sprite_id(sprite)?;
        Some(BuildJob {
            actor,
            id,
            at,
            recipe: String::new(),
            north,
            sprite,
            open_sprite: None,
            due: 0,
            material_sources: Vec::new(),
            entity_recipe: false,
            special: Some(crate::game::topology::SpecialBuild::Trap(Placement {
                container,
                item: *item,
                trap_type,
            })),
        })
    }

    pub(super) fn check_land_trap_placement(
        &mut self,
        job: &BuildJob,
        placement: &Placement,
    ) -> Result<usize, &'static str> {
        let at = job.at;
        if self.dead.contains(&job.actor)
            || !self.near_site(job.actor, at, 2.75)
            || !self.house_interaction_allowed(job.actor, at.0, at.1)
        {
            return Err("invalid trap placement reach or permission");
        }
        let site = self.site(at).ok_or("missing trap square")?;
        let tiles = self.map.as_ref().ok_or("missing map tiles")?.tiles();
        let rows = self.object_rows(at);
        if !tiles.is_walkable_floor(&site.sprites)
            || rows.len() >= MAX_DYNAMIC_OBJECTS
            || rows.iter().any(|row| {
                matches!(row.form, Form::LandTrap(_)) || tiles.blocks_foot_traffic(row.sprite)
            })
            || self
                .positions
                .values()
                .any(|&(x, y, z)| position_square([x, y, z]) == Some(at))
            || self
                .sensor_animal_positions()
                .any(|position| position_square(position) == Some(at))
            || !self.zombies.in_blast_squares(&[at]).is_empty()
        {
            return Err("trap square is obstructed");
        }
        if self.land_trap_wall_exploit(at, &site) {
            return Err("trap is beside a window or hoppable edge");
        }
        let index = site.sprites.len() + rows.len();
        let item = self
            .own_inventory_item(job.actor, &placement.container, placement.item)
            .ok_or("trap item no longer owned")?;
        if self
            .inventory
            .catalog()
            .info(item.registry_id())
            .is_none_or(|info| info.full_type != placement.trap_type)
        {
            return Err("trap item changed during placement");
        }
        Ok(index)
    }

    fn land_trap_wall_exploit(&self, at: At, site: &nec_world::ChunkSquare) -> bool {
        let Some(map) = self.map.as_ref() else {
            return false;
        };
        let tiles = map.tiles();
        let east = self.site((at.0 + 1, at.1, at.2));
        let south = self.site((at.0, at.1 + 1, at.2));
        [site]
            .into_iter()
            .chain(east.as_ref())
            .chain(south.as_ref())
            .any(|square| {
                square
                    .sprites
                    .iter()
                    .any(|&sprite| matches!(tiles.class_of(sprite), Some(ObjectClass::Window(_))))
            })
            || site
                .sprites
                .iter()
                .any(|&sprite| tiles.is_hoppable(sprite, true) || tiles.is_hoppable(sprite, false))
            || east.is_some_and(|square| {
                square
                    .sprites
                    .iter()
                    .any(|&sprite| tiles.is_hoppable(sprite, false))
            })
            || south.is_some_and(|square| {
                square
                    .sprites
                    .iter()
                    .any(|&sprite| tiles.is_hoppable(sprite, true))
            })
    }

    pub(super) fn finish_land_trap_placement(
        &mut self,
        job: &BuildJob,
        placement: &Placement,
    ) -> Result<(), &'static str> {
        let index = self.check_land_trap_placement(job, placement)?;
        let (open, closed) =
            self.topology.land_traps.traps[&placement.trap_type].sprites(job.north);
        let (open_sprite, closed_sprite) = (open.to_owned(), closed.to_owned());
        let at = job.at;
        let biomes = self
            .foraging
            .as_mut()
            .map(|foraging| foraging.biome_names_at(at.0, at.1))
            .transpose()
            .map_err(|_| "trap biome lookup failed")?
            .unwrap_or_default();
        let zone = biomes
            .last()
            .cloned()
            .unwrap_or_else(|| "TownZone".to_owned());
        let zones = biomes
            .into_iter()
            .filter(|name| self.topology.land_traps.zones.contains(name))
            .collect();
        let trap = LandTrap {
            trap_type: placement.trap_type.clone(),
            open_sprite,
            closed_sprite,
            open_sprite_id: job.sprite,
            north: job.north,
            zone,
            zones,
            owner: self
                .names
                .get(&job.actor)
                .cloned()
                .ok_or("missing trap owner")?,
            skill: self.build_skill_level(job.actor, "Trapping"),
            bait: None,
            bait_age: 0.0,
            bait_hunger: 0.0,
            last_update: 0.0,
            caught: None,
            caught_hours: 0,
            processed_hour: Some(self.world_age.floor() as i64),
        };
        let row = Object {
            id: self.next_object_id().ok_or("object IDs exhausted")?,
            name: "Trap".to_owned(),
            sprite: job.sprite,
            health: HEALTH,
            max_health: HEALTH,
            form: Form::LandTrap(trap),
        };
        let mut rows = self.objects_on_site(at);
        rows.push(row.clone());
        let mut edits = vec![ItemEdit {
            container: placement.container.clone(),
            remove: Some(placement.item),
            insert: None,
        }];
        let mut rng = self.craft_wear_rng.clone();
        edits.extend(self.held_stone_hammer_wear(job.actor, &mut rng)?);
        let hands = self.hands_after_edits(job.actor, &edits);
        self.commit_topology(at, rows, &edits, Vec::new())?;
        self.craft_wear_rng = rng;
        self.tell_topology_added(at, index, &row);
        self.publish_build_materials(job.actor, edits);
        self.publish_edited_hands(job.actor, hands);
        self.sync_carry_change(job.actor);
        Ok(())
    }

    pub(super) fn announce_land_trap_presence(&mut self, at: At, placed: bool) {
        self.push(
            Target::Near,
            PacketType::GlobalObjects,
            table::object_message(if placed { 3 } else { 4 }, SYSTEM, at, &Vec::new()),
        );
    }

    fn announce_land_trap_state(
        &mut self,
        at: At,
        index: usize,
        trap: &LandTrap,
        sprite: Option<i32>,
    ) {
        let mut payload = vec![1];
        put_i16(&mut payload, index as i16);
        put_i32(&mut payload, at.0);
        put_i32(&mut payload, at.1);
        payload.extend([at.2 as u8, 1]);
        table::write_save(&trap.fields(), &mut payload);
        self.announce_m8_square(at, PacketType::ObjectModData, payload);
        if let Some(sprite) = sprite {
            let mut payload = Vec::new();
            put_i32(&mut payload, sprite);
            put_utf(
                &mut payload,
                if trap.caught.is_some() {
                    &trap.closed_sprite
                } else {
                    &trap.open_sprite
                },
            );
            for value in [at.0, at.1, at.2, index as i32] {
                put_i32(&mut payload, value);
            }
            payload.push(0);
            self.announce_m8_square(at, PacketType::UpdateItemSprite, payload);
        }
    }

    pub(in crate::game) fn land_traps_initial(&self) -> Table {
        let rows = self
            .topology
            .land_trap_sites
            .iter()
            .copied()
            .enumerate()
            .map(|(index, at)| {
                (
                    Value::Number((index + 1) as f64),
                    global_row(&Vec::new(), at),
                )
            })
            .collect();
        vec![field("_objects", Value::Table(rows))]
    }
}
