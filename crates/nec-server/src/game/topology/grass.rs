//! Native grass, bush and stump removal. Validate the displayed plant but persist the authored slot.
use super::{
    site_index, timed_action, ObjectBody, Argument, At, ContainerId, Game, ItemEdit, PacketType, Reject, Target,
    TimedRequest,
};
use nec_game::body_damage::Part;

#[derive(Clone, Debug, PartialEq)]
pub(in crate::game) struct Job {
    at: At,
    kind: Plant,
    plants: Vec<(usize, i32)>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Plant {
    Grass,
    Bush,
    Stump { index: i16, tool: i32, created: Option<i32> },
}

impl Job {
    pub(in crate::game) fn duration(&self, strength: u8) -> i64 {
        let units = match self.kind {
            Plant::Grass => 50,
            Plant::Bush => 100,
            Plant::Stump { .. } => 300 - i64::from(strength) * 10,
        };
        units * timed_action::DURATION_UNIT_MS
    }
}

use super::super::Effect;
use super::{put_i32, put_utf, Key, StoreWrite, REMOVED_MAP_OBJECTS};

#[derive(Clone, Debug, PartialEq)]
pub(in crate::game) struct Vines(Vec<(At, usize, i32)>);

pub(in crate::game) struct GrazedSquare {
    sprite: Vec<u8>,
    removed: Vec<(i16, super::movable_plumbing::AuthoredRemoval)>,
}

impl GrazedSquare {
    pub(in crate::game) fn removed_count(&self) -> usize {
        self.removed.len()
    }
}

impl Game {
    pub(in crate::game) fn stage_grazed_square(
        &self,
        at: At,
        marker: i32,
        writes: &mut Vec<StoreWrite>,
    ) -> Option<GrazedSquare> {
        let sq = self.site(at)?;
        let tiles = self.map.as_ref()?.tiles();
        let index = sq.sprites.iter().position(|&id| tiles.is_grass_floor(id))?;
        let (x, y, z) = at;
        let mut attachments: Vec<_> = self
            .tile_overlays
            .for_square(tiles, &sq, x, y)
            .into_iter()
            .filter_map(|(i, id)| (i == index).then_some(id))
            .collect();
        for (_, list) in sq
            .floor_overlays
            .iter()
            .chain(&sq.object_attachments)
            .filter(|(i, _)| *i == index)
        {
            attachments.extend_from_slice(list);
        }
        attachments.push(marker);
        let mut sprite = Vec::new();
        put_i32(&mut sprite, sq.sprites[index]);
        put_utf(&mut sprite, "");
        for v in [x, y, z, index as i32] {
            put_i32(&mut sprite, v);
        }
        sprite.push(u8::try_from(attachments.len()).ok()?);
        for id in attachments {
            put_i32(&mut sprite, id);
        }
        let mut removed = Vec::new();
        for (i, &id) in sq.sprites.iter().enumerate().rev() {
            if tiles.can_remove_grass(id) {
                let live = i16::try_from(i).ok()?;
                let removal = self
                    .stage_authored_removal(at, live, sq.legacy_object_index(i), id, &sq.sprites)
                    .ok()?;
                removed.push((live, removal));
            }
        }
        for (_, removal) in &mut removed {
            writes.append(&mut removal.writes);
        }
        Some(GrazedSquare { sprite, removed })
    }

    pub(in crate::game) fn publish_grazed_square(&mut self, at: At, grazed: GrazedSquare) {
        self.announce_m8_square(at, PacketType::UpdateItemSprite, grazed.sprite);
        for (i, removal) in grazed.removed {
            self.finish_authored_removal(removal.object, removal.laundry);
            self.tell_topology_removed(at, i as usize);
            for (owner, reply) in self.transactions.object_removed(at, i as usize) {
                self.push(
                    Target::Player(owner as i16),
                    PacketType::ItemTransaction,
                    reply.encode(),
                );
            }
        }
    }
}

// Generated vines are a square category, not an authored object index.
// Use a separate save key so removing one never shifts its parent or plants.
pub(super) const GROWN_VINE: usize = 0xfffe;

impl Game {
    fn grown_vine_parent(&self, at: At, sq: &nec_world::ChunkSquare) -> Option<usize> {
        let (x, y, z) = at;
        if sq.stock_nature || self.topology.cleared_vines.contains(&at) {
            return None;
        }
        let value = nec_game::erosion::grass_fields(x, y).2;
        let age = self.erosion_time()[2] - i32::from(100 - value);
        match z {
            0 if sq.room.is_none() && value >= 50 && age >= 0 => {}
            1 if value > 65 && age >= 60 => {
                // WallVines owns both stages on the ground square. A corner
                // checks west for the extension, then draws north first.
                let base = (x, y, 0);
                let lower = self.site(base)?;
                if lower.stock_nature || lower.room.is_some()
                    || self.topology.cleared_vines.contains(&base)
                {
                    return None;
                }
                let [north, west] = self.vine_walls(base, &lower)?;
                let axis = if west.is_some() { 1 } else { north?; 0 };
                let upper = self.vine_walls(at, sq)?;
                upper[axis]?;
                return upper[0].or(upper[1]);
            }
            _ => return None,
        }
        let [north, west] = self.vine_walls(at, sq)?;
        north.or(west)
    }

    pub(super) fn street_cracks(
        &self, (x, y, _): At, sq: &nec_world::ChunkSquare, value: u8,
    ) -> Option<nec_proto::map_object::StreetCracks> {
        use nec_game::erosion::square_roll;
        let (floor, _) = self.map.as_ref()?.tiles().sheet_of(*sq.sprites.first()?)?;
        if sq.room.is_some() || !floor.starts_with("blends_street") || value < 40 {
            return None;
        }
        // StreetCracks.validateSpawn uses ErosionCategory.clerp, then
        // truncates the chance before comparing the location roll.
        let t = f32::from(value - 40) / 60.0;
        let weight = ((1.0 - (f64::from(t) * std::f64::consts::PI).cos()) / 2.0) as f32;
        if square_roll(x, y, 101) >= (60.0 * weight) as u32 {
            return None;
        }
        Some(nec_proto::map_object::StreetCracks {
            variant: square_roll(x, y, 8) as u8,
            max_stage: u8::from(value > 55) + u8::from(value > 65),
            start: 150 - value,
            grass: square_roll(x, y, 100) > 50,
        })
    }

    pub(super) fn tall_vine_overlay(
        &self, at: At, sq: &nec_world::ChunkSquare, chunk: &nec_world::Chunk, soil: u8,
    ) -> Option<ObjectBody> {
        let (x, y, _) = at;
        if sq.room.is_some() || sq.stock_nature || sq.wall_vine.is_some()
            || self.topology.cleared_vines.contains(&at)
        {
            return None;
        }
        let tiles = self.map.as_ref()?.tiles();
        let (floor, _) = tiles.sheet_of(*sq.sprites.first()?)?;
        if !floor.starts_with("floors_exterior_") && !floor.starts_with("blends_street")
            && !floor.starts_with("blends_natural_01")
        {
            return None;
        }
        let (noise, magic, value) = nec_game::erosion::grass_fields(x, y);
        if value <= 65 { return None; }
        let (axis, variant) = match self.vine_walls(at, sq)? {
            [Some(_), Some(_)] => (1, 4),
            [Some(_), None] => (0, 2),
            [None, Some(_)] => (1, 0),
            _ => return None,
        };
        let top = (x, y, 1);
        let above = &chunk.squares[site_index(chunk, top)?];
        let parents = self.vine_walls(top, above)?;
        parents[axis]?;
        let id = variant + nec_game::erosion::square_roll(x, y, 2) as u8;
        let start = 100 - value;
        let age = self.erosion_time()[2] - i32::from(start) - 60;
        use nec_proto::map_object::PlantWall;
        let overlay = if age >= 0 {
            let maximum = i32::from(value > 70) + i32::from(value > 75);
            let stage = (age / (60 / (maximum + 1))).min(maximum);
            let season = match self.plant_progress().0 {
                5 => 0,
                2 => 24,
                _ => 48,
            };
            let tile = season + 6 * stage + i32::from(id);
            PlantWall::AttachedVine {
                variant: id,
                start,
                host: parents[0].or(parents[1])?,
                sprite: tiles.sprite_id(&format!("f_wallvines_1_{tile}"))?,
            }
        } else {
            PlantWall::Vine([id, 3, start])
        };
        Some(ObjectBody::ErosionWall {
            street: self.street_cracks(at, sq, value),
            fields: [noise, soil, magic],
            overlay: Some(overlay),
        })
    }

    fn vine_walls(&self, at: At, sq: &nec_world::ChunkSquare) -> Option<[Option<usize>; 2]> {
        let (x, y, z) = at;
        let tiles = self.map.as_ref()?.tiles();
        let available = self.erosion_cells.edges(x, y);
        let mut parents = [None; 2];
        for (i, &sprite) in sq.sprites.iter().enumerate() {
            if self.fires.burnt_sprite(at, i).is_some()
                || (z > 0 && tiles.sheet_of(sprite).is_some_and(|(name, _)| name.contains("roof")))
            {
                continue;
            }
            let edges = tiles.population_edges(sprite);
            let vision = tiles.vision(sprite);
            if let Some(nec_world::ObjectClass::Window(window)) = tiles.class_of(sprite) {
                parents[usize::from(!window.north)] = Some(i);
            } else {
                for axis in 0..2 {
                    if vision.cuts[axis] && edges.collide[axis] && !edges.hoppable[axis]
                        && !edges.aperture[axis] && !vision.door[axis]
                    {
                        parents[axis].get_or_insert(i);
                    }
                }
            }
        }
        Some(std::array::from_fn(|axis| parents[axis].filter(|_| available[axis])))
    }

    pub(in crate::game) fn prepare_bush_removal(
        &mut self,
        actor: i16,
        request: &TimedRequest,
    ) -> Result<Effect, &'static str> {
        let args =
            timed_action::arguments(&request.arguments).map_err(|_| "invalid bush arguments")?;
        let Some(Argument::Square(x, y, z)) = Argument::named(&args, "square") else {
            return Err("missing bush square");
        };
        let at = (*x, *y, i32::from(*z));
        if matches!(
            Argument::named(&args, "wallVine"),
            Some(Argument::Bool(true))
        ) {
            self.vine_job(actor, at).map(Effect::RemoveVine)
        } else {
            self.plant_job(actor, at, true).map(Effect::RemoveGrass)
        }
    }

    fn vine_job(&mut self, actor: i16, at: At) -> Result<Vines, &'static str> {
        self.check_fixture_move_access(actor, at)?;
        let mut vines = Vec::new();
        for pos in [at, (at.0, at.1, at.2 + 1)] {
            let target = self.site(pos).and_then(|sq| {
                sq.wall_vine.or_else(|| {
                    let i = self.grown_vine_parent(pos, &sq)?;
                    Some((GROWN_VINE, sq.sprites[i]))
                })
            });
            if let Some((slot, id)) = target {
                vines.push((pos, slot, id))
            } else if pos == at {
                return Err("no wall vine");
            }
        }
        Ok(Vines(vines))
    }

    pub(in crate::game) fn finish_vine_removal(
        &mut self,
        actor: i16,
        job: Vines,
    ) -> Result<(), Reject> {
        if self
            .vine_job(actor, job.0[0].0)
            .map_err(Reject::Unsupported)?
            != job
        {
            return Err(Reject::Unsupported("vine changed"));
        }
        let mut updates = Vec::new();
        let mut writes = Vec::new();
        for (at, slot, id) in job.0 {
            let (x, y, z) = at;
            let sq = self.site(at).ok_or(Reject::Unsupported("missing wall"))?;
            let (index, attached) = if slot == GROWN_VINE {
                let i = self.grown_vine_parent(at, &sq)
                    .ok_or(Reject::Unsupported("missing grown vine"))?;
                let attachments = sq.object_attachments.iter().find(|(slot, _)| *slot == i)
                    .map_or(&[][..], |(_, sprites)| sprites.as_slice());
                (i, attachments)
            } else {
                sq.object_attachments.iter().find(|(_, a)| a.contains(&id))
                    .map(|(i, a)| (*i, a.as_slice()))
                    .ok_or(Reject::Unsupported("missing vine attachment"))?
            };
            if self.fires.burnt_sprite(at, index).is_some() {
                return Err(Reject::Unsupported("burned wall"));
            }
            let tiles = self.map.as_ref().unwrap().tiles();
            let mut sprites: Vec<_> = self
                .tile_overlays
                .for_square(tiles, &sq, x, y)
                .into_iter()
                .filter_map(|(i, s)| (i == index).then_some(s))
                .collect();
            let mut removed = slot == GROWN_VINE;
            for &sprite in attached {
                if !removed && sprite == id {
                    removed = true
                } else {
                    sprites.push(sprite)
                }
            }
            let mut body = Vec::new();
            put_i32(&mut body, sq.sprites[index]);
            put_utf(&mut body, "");
            for v in [x, y, z, index as i32] {
                put_i32(&mut body, v)
            }
            body.push(
                u8::try_from(sprites.len())
                    .map_err(|_| Reject::Unsupported("too many attachments"))?,
            );
            for s in sprites {
                put_i32(&mut body, s)
            }
            writes.push(StoreWrite::put(
                Key::Meta(format!("{REMOVED_MAP_OBJECTS}{x}:{y}:{z}:{slot}")),
                serde_json::to_vec(&(at, slot, id)).map_err(|e| Reject::Storage(e.to_string()))?,
            ));
            updates.push((
                nec_world::RemovedMapObject {
                    square: at,
                    authored_index: slot,
                    sprite: id,
                },
                body,
            ));
        }
        self.inventory.apply_item_edits(&[], writes)?;
        for (removal, body) in updates {
            let at = removal.square;
            self.apply_map_object_removal(removal);
            self.announce_m8_square(at, PacketType::UpdateItemSprite, body);
        }
        Ok(())
    }

    pub(in crate::game) fn prepare_grass_removal(
        &mut self,
        actor: i16,
        request: &TimedRequest,
    ) -> Result<Job, &'static str> {
        let args =
            timed_action::arguments(&request.arguments).map_err(|_| "invalid grass arguments")?;
        let Some(Argument::Square(x, y, z)) = Argument::named(&args, "square") else {
            return Err("missing grass square");
        };
        self.grass_job(actor, (*x, *y, i32::from(*z)))
    }

    pub(in crate::game) fn prepare_stump_removal(
        &mut self,
        actor: i16,
        request: &TimedRequest,
    ) -> Result<Job, &'static str> {
        let args = timed_action::arguments(&request.arguments).map_err(|_| "invalid stump arguments")?;
        let Some(Argument::Object(item)) = Argument::named(&args, "item") else {
            return Err("missing stump object");
        };
        self.stump_job(actor, (item.x, item.y, i32::from(item.z)), item.index)
    }

    fn stump_job(&mut self, actor: i16, at: At, index: i16) -> Result<Job, &'static str> {
        let items = self.check_fixture_move_access(actor, at)?;
        let (x, y, _) = self.positions[&actor];
        if (at.0 as f32 + 0.5 - x).abs() > 1.6 || (at.1 as f32 + 0.5 - y).abs() > 1.6 {
            return Err("stump out of reach");
        }
        let tool = self.hands.get(&actor).ok_or("missing hand tool")?.0;
        let held = items.iter().find(|i| i.id() == tool).ok_or("tool not carried")?;
        if held.condition() == Some(0) || !self.inventory.catalog().info(held.registry_id())
            .is_some_and(|info| info.script.tags.iter().any(|tag| tag == "base:removestump"))
        {
            return Err("not a stump removal tool");
        }
        let square = self.site(at).ok_or("missing stump square")?;
        let i = usize::try_from(index).map_err(|_| "invalid stump index")?;
        if let Some((_, row)) = self.dynamic_object(at, index.into()) {
            if self.map.as_ref().is_some_and(|m| m.tiles().is_stump(row.sprite)) {
                return Ok(Job {
                    at,
                    kind: Plant::Stump { index, tool, created: Some(row.id) },
                    plants: vec![],
                });
            }
        }
        let sprite = *square.sprites.get(i).ok_or("missing stump")?;
        if self.fires.burnt_sprite(at, i).is_some()
            || !self.map.as_ref().is_some_and(|m| m.tiles().is_stump(sprite))
        {
            return Err("not a stump");
        }
        Ok(Job {
            at,
            kind: Plant::Stump { index, tool, created: None },
            plants: vec![(square.legacy_object_index(i), sprite)],
        })
    }

    fn grass_job(&mut self, actor: i16, at: At) -> Result<Job, &'static str> {
        self.plant_job(actor, at, false)
    }

    pub(super) fn plant_site(&self, at: At) -> Option<(nec_world::ChunkSquare, bool)> {
        let mut square = self.site(at)?;
        if let Some(id) = self.town_plants.grown_undergrowth(
            self.map.as_ref()?.tiles(), &square, (at.0, at.1), self.erosion_time()[2],
        ) {
            square.sprites.push(id);
            return Some((square, true));
        }
        Some((square, false))
    }

    fn plant_job(&mut self, actor: i16, at: At, bush: bool) -> Result<Job, &'static str> {
        self.check_fixture_move_access(actor, at)?;
        let (square, grown) = self.plant_site(at).ok_or("missing grass square")?;
        let season = nec_game::erosion::grass_season(at.0, at.1, self.plant_progress());
        let tiles = self.map.as_ref().ok_or("map unavailable")?.tiles();
        let mut plants = Vec::new();
        for (i, &id) in square.sprites.iter().enumerate().rev() {
            if self.fires.burnt_sprite(at, i).is_some() {
                continue;
            }
            let sprite = if grown {
                id
            } else {
                self.town_plants.replacement(&square, at, id, season).unwrap_or(id)
            };
            if if bush {
                tiles.can_cut(sprite)
            } else {
                tiles.can_remove_grass(sprite)
            } {
                let slot = if grown && i == 1 {
                    nec_world::REMOVED_GROWTH
                } else {
                    square.legacy_object_index(i)
                };
                plants.push((slot, id));
            }
        }
        if plants.is_empty() {
            return Err("no removable grass");
        }
        Ok(Job { at, plants, kind: if bush { Plant::Bush } else { Plant::Grass } })
    }

    pub(in crate::game) fn finish_grass_removal(
        &mut self,
        actor: i16,
        job: Job,
    ) -> Result<(), Reject> {
        let at = job.at;
        let current = match job.kind {
            Plant::Stump { index, .. } => self.stump_job(actor, at, index),
            kind => self.plant_job(actor, at, kind == Plant::Bush),
        }.map_err(Reject::Unsupported)?;
        if current != job {
            return Err(Reject::Unsupported("grass changed during action"));
        }
        if let Plant::Stump { index, created: Some(_), .. } = job.kind {
            return self.remove_created_stump(actor, at, index);
        }
        let (square, grown) = self
            .plant_site(at)
            .ok_or(Reject::Unsupported("missing grass square"))?;
        let mut writes = Vec::new();
        let mut removals = Vec::new();
        for (slot, sprite) in job.plants {
            let i = if grown && slot == nec_world::REMOVED_GROWTH {
                1
            } else {
                square.live_object_index(slot)
                    .and_then(|i| i16::try_from(i).ok())
                    .ok_or(Reject::Unsupported("missing grass index"))?
            };
            let removal = self.stage_authored_removal(at, i, slot, sprite, &square.sprites)?;
            writes.extend(removal.writes);
            removals.push((i, removal.object, removal.laundry));
        }

        let mut body = self
            .bodies
            .get(&actor)
            .cloned()
            .ok_or(Reject::Unsupported("missing farmer"))?;
        let skill = f64::from(self.farming_level(actor));
        let amount = if job.kind != Plant::Grass && self.hands.get(&actor).is_some_and(|h| h.0 != -1) {
            0.0
        } else {
            f64::from((1.0 - skill * 0.05) as f32 * 2.5) * self.sandbox.muscle_strain_factor
        };
        if amount > 0.0 {
            for location in [Part::TorsoUpper, Part::TorsoLower] {
                let part = body.part_mut(location);
                part.stiffness = (part.stiffness + amount as f32).min(100.0);
            }
            writes.push(
                self.profile_write(actor, &body)
                    .ok_or(Reject::Unsupported("missing farmer profile"))?,
            );
        }
        let mut rng = self.bite_rng.clone();
        let mut edits = Vec::new();
        let mut drops = Vec::new();
        let mut build = |name: &str| {
            let registry = self
                .inventory
                .catalog()
                .lookup(name)
                .ok_or(Reject::Unsupported("missing plant reward"))?;
            let id = self.inventory.allocate_container_id();
            self.inventory
                .build_item(registry, id)
                .ok_or(Reject::Unsupported("invalid plant reward"))
        };
        let mut first = 0;
        if job.kind != Plant::Grass {
            if matches!(job.kind, Plant::Stump { .. }) {
                drops.push(build("Base.UnusableWood")?);
            } else {
                for _ in &removals {
                    if rng.below(2) == 0 {
                        drops.push(build("Base.TreeBranch2")?);
                    }
                    drops.push(build("Base.Twigs")?);
                }
            }
            let count = square.sprites.len() - removals.len() + self.objects_on_site(at).len();
            first = self
                .append_topology_drops(at, count, &drops, &mut edits)
                .map_err(Reject::Unsupported)?;
            self.inventory
                .commit_item_edits_with_floor_offset(&edits, writes, (0.0, 0.0, 0.0))?;
        } else {
            for _ in 0..2 + rng.below(2) {
                edits.push(ItemEdit {
                    container: ContainerId::PlayerInventory { player: actor },
                    remove: None,
                    insert: Some(build("Base.GrassTuft")?),
                });
            }
            self.inventory.apply_item_edits(&edits, writes)?;
        }
        self.bite_rng = rng;
        for (i, object, laundry) in removals {
            self.finish_authored_removal(object, laundry);
            self.tell_topology_removed(at, i as usize);
            for (owner, reply) in self.transactions.object_removed(at, i as usize) {
                self.push(
                    Target::Player(owner as i16),
                    PacketType::ItemTransaction,
                    reply.encode(),
                );
            }
        }
        if amount > 0.0 {
            self.bodies.insert(actor, body);
            self.sync_injury(actor);
        }
        if job.kind != Plant::Grass {
            for (i, item) in drops.into_iter().enumerate() {
                let body = super::super::ground_add_packet(
                    self.inventory.world_hours(),
                    at.0,
                    at.1,
                    at.2,
                    (first + i) as i32,
                    (0., 0., 0.),
                    item,
                );
                self.announce_m8_square(at, PacketType::AddItemToMap, body);
            }
        } else {
            self.publish_item_edits(actor, edits);
        }
        if matches!(job.kind, Plant::Stump { .. }) {
            self.emit_stump_removal_noise(actor);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use nec_game::fixtures::store_with_failure_injection;
    use nec_persist::MemoryStore;

    #[test]
    fn street_category_survives_clearing_both_levels() {
        let media = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
        let data = nec_game::GameData::load(&media, "Muldraugh, KY").unwrap();
        let mut game = Game::new(data.inventory(Box::new(MemoryStore::new()), 82));
        game.set_world(data.world.clone());
        game.tile_overlays = data.tile_overlays;
        game.town_plants = nec_game::town_plants::TownPlants::load(
            &media,
            "Muldraugh, KY",
            data.world.tiles(),
            "evhTnMzYvFoUKCDl",
        )
        .unwrap();
        game.prepare_character(1, "owner", 0, &[], &[], &[])
            .unwrap();
        game.sandbox.erosion_days = 1;
        game.world_age = 41.0;
        // Stock StreetCracks spawnTime in the two saved map chunks.
        for (x, y, start) in [(10248, 9384, Some(73)), (10340, 9318, Some(70)), (10325, 9400, None)] {
            let at = (x, y, 0);
            let chunk = data.world.chunk(x / 8, y / 8).unwrap();
            let walls = |game: &mut Game| {
                game.dynamic_chunk_objects(x / 8, y / 8, &chunk).into_iter().find_map(|(pos, _, body)| {
                    if (i32::from(pos.x), i32::from(pos.y), pos.z) != (x % 8, y % 8, 0) {
                        return None;
                    }
                    match body {
                        ObjectBody::ErosionWall { street, overlay, .. } => Some((street, overlay)),
                        _ => None,
                    }
                }).unwrap()
            };
            let (street, overlay) = walls(&mut game);
            assert!(overlay.is_some());
            assert_eq!(street.map(|crack| crack.start), start);
            if let Some(record) = street {
                assert_eq!((record.variant, record.max_stage, record.grass), (2, 2, false));
            }
            game.positions.insert(1, (x as f32, y as f32 + 1.0, 0.0));
            let job = game.vine_job(1, at).unwrap();
            game.finish_vine_removal(1, job).unwrap();
            assert_eq!(walls(&mut game), (street, None));
        }
    }

    #[test]
    fn grown_vines_preserve_the_host_and_survive_reload() {
        let media = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
        let data = nec_game::GameData::load(&media, "Muldraugh, KY").unwrap();
        let (store, fail) = store_with_failure_injection(Box::new(MemoryStore::new()));
        let mut game = Game::new(data.inventory(store, 82));
        game.set_world(data.world.clone());
        game.tile_overlays = data.tile_overlays;
        game.town_plants = nec_game::town_plants::TownPlants::load(
            &media,
            "Muldraugh, KY",
            data.world.tiles(),
            "evhTnMzYvFoUKCDl",
        )
        .unwrap();
        game.prepare_character(1, "owner", 0, &[], &[], &[])
            .unwrap();
        game.sandbox.erosion_days = 1;
        for (x, y, parent) in [
            (10743, 9405, "fencing_01_57"),
            (10744, 9405, "fencing_01_56"),
            (10746, 9417, "walls_exterior_house_01_33"),
            (10747, 9417, "fixtures_windows_01_1"),
        ] {
            let at = (x, y, 0);
            game.positions.insert(1, (x as f32 + 0.5, y as f32 + 0.5, 0.0));
            let original = game.site(at).unwrap();
            game.world_age = 2.0;
            assert!(game.vine_job(1, at).is_err());
            game.world_age = 16.95;
            let job = game.vine_job(1, at).unwrap();
            assert_eq!(job.0, vec![(at, GROWN_VINE, data.world.tiles().sprite_id(parent).unwrap())]);
            fail();
            assert!(game.finish_vine_removal(1, job.clone()).is_err());
            game.finish_vine_removal(1, job.clone()).unwrap();
            assert!(game.finish_vine_removal(1, job).is_err());
            let after = game.site(at).unwrap();
            assert_eq!(after.sprites, original.sprites);
            assert_eq!(after.object_attachments, original.object_attachments);
        }
        let at = (10625, 9444, 0);
        game.positions.insert(1, (10625.5, 9445.0, 0.0));
        let chunk = data.world.chunk(at.0 / 8, at.1 / 8).unwrap();
        let lower = game.site(at).unwrap();
        assert!(matches!(game.tall_vine_overlay(at, &lower, &chunk, 0),
            Some(ObjectBody::ErosionWall {
                overlay: Some(nec_proto::map_object::PlantWall::Vine([2, 3, _])), ..
            })));
        let delay = 100 - nec_game::erosion::grass_fields(at.0, at.1).2;
        for (elapsed, expected) in [(59, 1), (60, 2)] {
            let tick = i32::from(delay) + elapsed;
            game.world_age = (f64::from(tick * 144) / 100.0).ceil() / 6.0 + 1.84;
            assert_eq!(game.erosion_time()[2], tick);
            let job = game.vine_job(1, at).unwrap();
            assert_eq!(job.0.len(), expected);
            if expected == 2 {
                assert_eq!(job.0[1].0, (10625, 9444, 1));
                fail();
                assert!(game.finish_vine_removal(1, job.clone()).is_err());
                game.finish_vine_removal(1, job).unwrap();
            }
        }
        game.world_age = 41.0;
        let corner = (10885, 10024, 0);
        let chunk = data.world.chunk(1360, 1253).unwrap();
        let lower = game.site(corner).unwrap();
        let overlay = game.tall_vine_overlay(corner, &lower, &chunk, 0).unwrap();
        assert!(matches!(overlay, ObjectBody::ErosionWall {
            overlay: Some(nec_proto::map_object::PlantWall::AttachedVine {
                variant: 5, start: 24, host: 1, sprite: 1060393,
            }), ..
        }), "{overlay:?}");
        let roof = (10644, 9362, 1);
        assert!(game.grown_vine_parent(roof, &game.site(roof).unwrap()).is_none());
        game.topology.cleared_vines.clear();
        game.load_topology(None).unwrap();
        assert_eq!(game.topology.cleared_vines.len(), 6);
        let at = (10742, 9405, 0);
        assert!(game.grown_vine_parent(at, &game.site(at).unwrap()).is_some());
    }

    #[test]
    fn grown_undergrowth_requires_spawn_and_commits_removal_once() {
        let media = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
        let data = nec_game::GameData::load(&media, "Muldraugh, KY").unwrap();
        let (store, fail) = store_with_failure_injection(Box::new(MemoryStore::new()));
        let mut game = Game::new(data.inventory(store, 82));
        game.set_world(data.world.clone());
        game.tile_overlays = data.tile_overlays;
        game.town_plants = nec_game::town_plants::TownPlants::load(
            &media,
            "Muldraugh, KY",
            data.world.tiles(),
            "evhTnMzYvFoUKCDl",
        )
        .unwrap();
        game.prepare_character(1, "owner", 0, &[], &[], &[])
            .unwrap();
        game.sandbox.erosion_days = 1;
        for (x, y, bush) in [
            (10741, 9406, true),
            (10747, 9408, false),
            (10774, 9378, true), // floor overlay
            (10755, 9412, false), // floor overlay
        ] {
            let at = (x, y, 0);
            game.positions.insert(1, (x as f32 + 1.5, y as f32 + 0.5, 0.0));
            game.world_age = 2.0;
            assert!(game.plant_job(1, at, bush).is_err());
            game.world_age = 41.0;
            let job = game.plant_job(1, at, bush).unwrap();
            assert_eq!(job.plants[0].0, nec_world::REMOVED_GROWTH);
            fail();
            assert!(game.finish_grass_removal(1, job.clone()).is_err());
            game.finish_grass_removal(1, job.clone()).unwrap();
            game.world_age = 65.0;
            assert!(game.finish_grass_removal(1, job).is_err());
            let square = game.site(at).unwrap();
            assert!(square.stock_nature);
            assert_eq!(square.sprites.len(), 1);
        }
    }

    #[test]
    fn native_bush_and_vine_preserve_neighbors() {
        let media = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
        let data = nec_game::GameData::load(&media, "Muldraugh, KY").unwrap();
        let (store, fail) = store_with_failure_injection(Box::new(MemoryStore::new()));
        let mut game = Game::new(data.inventory(store, 82));
        game.set_world(data.world.clone());
        game.tile_overlays = data.tile_overlays;
        game.town_plants = nec_game::town_plants::TownPlants::load(
            &media,
            "Muldraugh, KY",
            data.world.tiles(),
            "ghLfItufDggBOdBY",
        )
        .unwrap();
        game.prepare_character(1, "owner", 0, &[], &[], &[])
            .unwrap();
        game.positions.insert(1, (8060.5, 11607.5, 0.0));
        let at = (8060, 11606, 0);
        let bush = game.plant_job(1, at, true).unwrap();
        fail();
        assert!(game.finish_grass_removal(1, bush.clone()).is_err());
        game.finish_grass_removal(1, bush.clone()).unwrap();
        assert!(game.finish_grass_removal(1, bush).is_err());
        assert!(game.site(at).unwrap().wall_vine.is_some());
        game.positions.insert(1, (8058.5, 11607.5, 0.0));
        let at = (8058, 11606, 0);
        let before = game.site(at).unwrap();
        let vine = game.vine_job(1, at).unwrap();
        fail();
        assert!(game.finish_vine_removal(1, vine.clone()).is_err());
        game.finish_vine_removal(1, vine.clone()).unwrap();
        assert!(game.finish_vine_removal(1, vine).is_err());
        let after = game.site(at).unwrap();
        assert_eq!(before.sprites, after.sprites);
        assert_eq!(
            before.object_attachments[0].1[..1],
            after.object_attachments[0].1
        );
    }

    #[test]
    fn stump_requires_a_held_tool_and_commits_one_ground_drop() {
        let media = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
        let data = nec_game::GameData::load(&media, "Muldraugh, KY").unwrap();
        let (store, fail) = store_with_failure_injection(Box::new(MemoryStore::new()));
        let mut game = Game::new(data.inventory(store, 82));
        game.set_world(data.world.clone());
        game.prepare_character(1, "owner", 0, &[], &[], &[]).unwrap();
        let at = (10686, 10286, 0);
        let pos = (10685.5, 10286.5, 0.0);
        game.positions.insert(1, pos);
        let root = ContainerId::PlayerInventory { player: 1 };
        let floor = ContainerId::Floor { x: at.0, y: at.1, z: 0, squares: vec![] };
        for (id, name) in [(23, "Base.GardenHoe"), (24, "Base.Axe"), (25, "Base.GardenHoe")] {
            let registry = game.inventory.catalog().lookup(name).unwrap();
            let mut item = game.inventory.build_item(registry, id).unwrap();
            if id == 25 {
                item.set_condition(0).unwrap();
            }
            game.inventory.insert_item(&root, item).unwrap();
        }
        let before = game.inventory.items_in(&root).unwrap();
        for id in [-1, 24, 25] {
            game.hands.insert(1, (id, id));
            assert!(game.stump_job(1, at, 1).is_err());
        }
        game.hands.insert(1, (23, 23));
        assert!(game.stump_job(1, at, 0).is_err());
        let job = game.stump_job(1, at, 1).unwrap();
        assert_eq!(job.duration(5), 250 * timed_action::DURATION_UNIT_MS);
        game.hands.insert(1, (24, 24));
        assert!(game.finish_grass_removal(1, job.clone()).is_err());
        game.hands.insert(1, (23, 23));
        game.positions.insert(1, (10680.5, 10286.5, 0.0));
        assert!(game.finish_grass_removal(1, job.clone()).is_err());
        game.positions.insert(1, pos);
        fail();
        assert!(game.finish_grass_removal(1, job.clone()).is_err());
        assert_eq!(game.stump_job(1, at, 1).unwrap(), job);
        assert!(game.inventory.items_in(&floor).unwrap().is_empty());
        game.finish_grass_removal(1, job.clone()).unwrap();
        assert!(game.finish_grass_removal(1, job).is_err());
        assert_eq!(game.site(at).unwrap().sprites.len(), 1);
        assert_eq!(game.inventory.items_in(&root).unwrap(), before);
        let pulses = game.outbox.iter().filter(|p| p.kind == PacketType::WorldSoundPacket)
            .collect::<Vec<_>>();
        assert_eq!(pulses.len(), 1);
        assert_eq!(&pulses[0].payload[12..20], &[0, 0, 0, 10, 0, 0, 0, 10]);
        let loose = game.inventory.items_in(&floor).unwrap();
        assert_eq!(loose.len(), 1);
        assert_eq!(Some(loose[0].registry_id()), game.inventory.catalog().lookup("Base.UnusableWood"));
    }

    #[test]
    fn native_grass_commits_tufts_strain_and_map_once() {
        let media = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
        let data = nec_game::GameData::load(&media, "Muldraugh, KY").unwrap();
        let (store, fail) = store_with_failure_injection(Box::new(MemoryStore::new()));
        let mut game = Game::new(data.inventory(store, 82));
        game.set_world(data.world.clone());
        game.town_plants = nec_game::town_plants::TownPlants::load(
            &media,
            "Muldraugh, KY",
            data.world.tiles(),
            "ghLfItufDggBOdBY",
        )
        .unwrap();
        game.prepare_character(1, "owner", 0, &[], &[], &[])
            .unwrap();
        game.sandbox.muscle_strain_factor = 0.7;
        let at = (10751, 9400, 0);
        let root = ContainerId::PlayerInventory { player: 1 };
        game.positions.insert(1, (10750.5, 9400.5, 0.0));
        let job = game.grass_job(1, at).unwrap();
        assert_eq!(job.plants.len(), 1);
        game.positions.insert(1, (10745.5, 9400.5, 0.0));
        assert!(game.finish_grass_removal(1, job.clone()).is_err());
        game.positions.insert(1, (10750.5, 9400.5, 0.0));
        fail();
        assert!(game.finish_grass_removal(1, job.clone()).is_err());
        assert_eq!(game.grass_job(1, at).unwrap(), job);
        assert!(game.inventory.items_in(&root).unwrap().is_empty());
        game.finish_grass_removal(1, job.clone()).unwrap();
        // 42.23 ISRemoveGrass.complete rechecks isValid before any strain or yield.
        let first = game.inventory.items_in(&root).unwrap();
        assert_eq!(game.grass_job(1, at).unwrap_err(), "no removable grass");
        assert!(matches!(
            game.finish_grass_removal(1, job),
            Err(Reject::Unsupported("no removable grass"))
        ));
        assert_eq!(game.inventory.items_in(&root).unwrap(), first);
        let items = game.inventory.items_in(&root).unwrap();
        assert!((2..=3).contains(&items.len()));
        assert!(items
            .iter()
            .all(|i| Some(i.registry_id()) == game.inventory.catalog().lookup("Base.GrassTuft")));
        assert_eq!(game.site(at).unwrap().sprites.len(), 1);
        for i in [6, 7] {
            assert!((game.bodies[&1].condition.body.parts[i].stiffness - 1.75).abs() < 0.001);
        }
    }
}
