//! Ground replacement by BuildRecipeCode.floor.OnCreate. The constructed
//! object owns the existing terrain slot, not an extra row after furniture.
use super::*;
use nec_proto::table::{Command, Value};

const PREFIX: &str = "map:built-floor:";

#[derive(Clone, Serialize, Deserialize)]
pub(super) struct Floor {
    pub(super) sprite: i32,
    name: String,
    health: i32,
    #[serde(default)]
    materials: BuildMaterials,
    #[serde(default)]
    revision: i32,
}

impl Floor {
    pub(super) fn is_deck(&self) -> bool { self.name == "StairDeck" }

    pub(super) fn deck(sprite: i32) -> Self {
        Self { sprite, name: "StairDeck".into(), health: 0, materials: BuildMaterials::new(), revision: 1 }
    }

    pub(super) fn revision(&self) -> i32 { self.revision }

    pub(super) fn excavated(sprite: i32, revision: i32, shovel: bool) -> Self {
        Self {
            sprite, revision, health: 0, materials: BuildMaterials::new(),
            name: if shovel { "Shovelled" } else { "CollectedSand" }.into(),
        }
    }

    pub(super) fn shovelled(&self) -> bool { self.name == "Shovelled" }

    pub(super) fn shovel_data() -> Vec<u8> {
        let mut data = Vec::new();
        nec_proto::table::write_save(&vec![(Value::Text("shovelled".into()), Value::Bool(true))], &mut data);
        data
    }

    pub(super) fn body(&self) -> ObjectBody {
        if self.shovelled() {
            // Plain IsoObject with a modData table in the extended header.
            let mut body = 4_u16.to_be_bytes().to_vec();
            body.extend(Self::shovel_data());
            return ObjectBody::Custom { class: 0, special: false, header: 64, body };
        }
        if matches!(self.name.as_str(), "StairLanding" | "CollectedSand") || self.is_deck() {
            return ObjectBody::Plain;
        }
        let mut body = vec![8];
        put_utf(&mut body, &self.name);
        put_build_components(&mut body, &self.name, false);
        // Stock floors allow passage. SINGLE faces use the north bit.
        let mut flags = 8_u64 | 32 | 16_384 | 65_536 | 131_072;
        if matches!(self.name.as_str(), "DirtFloor" | "SandFloor" | "GravelFloor") {
            flags |= 4;
        }
        if !self.materials.is_empty() {
            flags |= 1 << 42;
        }
        body.extend(flags.to_be_bytes());
        put_i32(&mut body, self.health);
        put_i32(&mut body, self.sprite);
        write_materials(&mut body, &self.materials);
        ObjectBody::Custom {
            class: 18,
            special: true,
            header: 68,
            body,
        }
    }
}

impl Game {
    // ConnectNewSquare materializes the air bordering an upper floor on stock.
    pub(super) fn connected_stair_air(&self, (x,y,z): At, site: &nec_world::ChunkSquare) -> bool {
        let Some(map) = self.map.as_ref() else { return false };
        let tiles = map.tiles();
        z > 0 && z < 31 && !tiles.has_floor(&site.sprites)
            && !site.sprites.iter().any(|&id| tiles.blocks_foot_traffic(id))
            && (-1..=1).any(|dx| (-1..=1).any(|dy| (dx != 0 || dy != 0)
                && self.site((x+dx,y+dy,z)).is_some_and(|sq| tiles.has_floor(&sq.sprites))))
    }

    pub(super) fn build_site(&self, at: At, kind: Kind) -> Option<nec_world::ChunkSquare> {
        self.site(at).or_else(|| {
            if kind != Kind::Stairs || at.2 <= 0 { return None; }
            self.map.as_ref()?.chunk(at.0.div_euclid(8), at.1.div_euclid(8))?;
            Some(nec_world::ChunkSquare::default())
        })
    }

    pub(super) fn add_stair_supports(&self, job: &BuildJob, top: &Object, site: &nec_world::ChunkSquare,
        children: &mut Vec<(At, usize, Object)>) -> Result<(), &'static str> {
        let (x,y,z) = job.at;
        let map = self.map.as_ref().ok_or("missing stair map")?;
        let tiles = map.tiles();
        if job.recipe != "Wood_Stairs" || z <= 0 || tiles.has_floor(&site.sprites) { return Ok(()); }
        let sprite = tiles.sprite_id(if job.north { "carpentry_02_94" } else { "carpentry_02_95" })
            .ok_or("missing stair pillar sprite")?;
        let chunk = map.chunk(x.div_euclid(8),y.div_euclid(8)).ok_or("missing support chunk")?;
        let min = chunk.squares.iter().map(|sq| sq.z).min().unwrap_or(0);
        for level in (min..z).rev() {
            let at = (x,y,level);
            let sq = self.site_in_chunk(&chunk, at).unwrap_or_default();
            let rows = self.object_rows(at);
            if level == z-1 && sq.sprites.iter().copied().chain(rows.iter().map(|r| r.sprite))
                .any(|id| tiles.is_stair(id)) { break; }
            let mut post = top.clone();
            post.id = top.id.checked_add(children.len() as i32 + 1).ok_or("object IDs exhausted")?;
            post.sprite = sprite;
            post.name = "StairSupport".into();
            post.health = 500;
            post.max_health = 500;
            if let Form::Thumpable { north, materials, .. } = &mut post.form {
                *north = !job.north;
                materials.clear();
            }
            children.push((at, sq.dynamic_index(rows.len()), post));
            if tiles.has_floor(&sq.sprites) { break; }
        }
        Ok(())
    }

    // BuildRecipeCode.stairs.OnCreate creates a plain floor, not another
    // craft. Persist it alongside the three sections and inventory edits.
    pub(super) fn stair_landing(&self, job: &BuildJob) -> Result<Option<(At, usize, Floor)>, &'static str> {
        let (x, y, z) = job.at;
        if z >= 31 {
            return Err("stairs exceed world height");
        }
        let tiles = self.map.as_ref().ok_or("missing stair map")?.tiles();
        let (dx, dy) = if job.north { (1, 0) } else { (0, 1) };
        let at = (x - dx, y - dy, z + 1);
        if !self.house_construction_allowed(job.actor, at.0, at.1) {
            return Err("protected stair landing");
        }
        for i in 0..3 {
            // ConnectedToStairs is set even when the landing floor already
            // existed. Recover the connection from the durable top section.
            let below = (x + (i + 1) * dx, y + (i + 1) * dy, z - 1);
            if self.object_rows(below).iter().any(|row| {
                matches!(row.name.as_str(), "Wood_Stairs" | "Log_Stairs" | "Metal_Stairs")
                    && matches!(row.form, Form::Thumpable { north, .. } if north == job.north)
            }) {
                return Err("stair flight overlaps a connected landing");
            }
            let above = (x + i * dx, y + i * dy, z + 1);
            let edge = usize::from(job.north);
            let blocks = |id| {
                let vision = tiles.vision(id);
                tiles.is_floor(id) || i == 0 && (vision.collide[edge] || vision.cuts[edge])
            };
            if self.site(above).is_some_and(|sq| sq.sprites.iter().copied().any(blocks))
                || self.object_rows(above).iter().any(|row| blocks(row.visible_sprite())) {
                return Err("obstructed stair headroom");
            }
        }
        let site = self.site(at).unwrap_or_default();
        if site.sprites.iter().copied().chain(self.object_rows(at).iter().map(Object::visible_sprite))
            .any(|id| tiles.blocks_foot_traffic(id) || tiles.is_solid_trans(id)) {
            return Err("blocked stair landing");
        }
        if tiles.has_floor(&site.sprites) {
            return Ok(None);
        }
        let name = if job.recipe == "Metal_Stairs" { "constructedobjects_01_86" } else { "carpentry_02_57" };
        let sprite = tiles.sprite_id(name).ok_or("missing landing tile")?;
        Ok(Some((at, site.sprites.len(), Floor {
            sprite, name: "StairLanding".into(), health: 0, materials: BuildMaterials::new(), revision: 1,
        })))
    }

    // ISBuildUtil.getStairObjects keeps decks and any landing shared
    // with an adjacent floor (including diagonals) or another flight.
    pub(super) fn isolated_stair_landing(&self, at @ (x,y,z): At) -> Option<(usize, StoreWrite)> {
        if self.topology.floors.get(&at)?.name != "StairLanding" { return None; }
        let tiles = self.map.as_ref()?.tiles();
        for dx in -1..=1 {
            for dy in -1..=1 {
                if (dx != 0 || dy != 0) && self.site((x+dx,y+dy,z))
                    .is_some_and(|sq| tiles.has_floor(&sq.sprites)) {
                    return None;
                }
            }
        }
        let count = [((x+1,y,z-1), false), ((x,y+1,z-1), true)].into_iter().filter(|&(pos, north)| {
            self.site(pos).is_some_and(|sq| sq.sprites.iter().any(|&id| tiles.is_top_stair(id, north)))
                || self.object_rows(pos).iter().any(|row| tiles.is_top_stair(row.sprite, north))
        }).count();
        if count != 1 { return None; }
        let index = self.site(at)?.sprites.iter().position(|&id| tiles.is_floor(id))?;
        Some((index, StoreWrite::delete(Key::Meta(format!("{PREFIX}{x}:{y}:{z}")))))
    }

    pub(super) fn floor_record((x, y, z): At, floor: &Floor) -> Result<StoreWrite, &'static str> {
        Ok(StoreWrite::put(
            Key::Meta(format!("{PREFIX}{x}:{y}:{z}")),
            serde_json::to_vec(&((x, y, z), floor)).map_err(|_| "floor serialization")?,
        ))
    }

    pub(super) fn install_floor(&mut self, at: At, floor: Floor) {
        if let Some(map) = self.map.as_ref() {
            map.set_built_floor(at, floor.sprite);
        }
        self.topology.floors.insert(at, floor);
    }

    pub(super) fn load_built_floors(&mut self) -> io::Result<()> {
        for (_, bytes) in self.inventory.store().meta_entries(PREFIX)? {
            let (at, floor) = serde_json::from_slice(&bytes)?;
            self.install_floor(at, floor);
        }
        Ok(())
    }

    pub(super) fn scrap_floor_target(&self, request: &TimedRequest) -> Option<EditJob> {
        if request.kind != "ISMoveablesAction" {
            return None;
        }
        let object = request.object?;
        let at = (object.x, object.y, i32::from(object.z));
        let floor = self.topology.floors.get(&at)?;
        let args = timed_action::arguments(&request.arguments).ok()?;
        if !matches!(Argument::named(&args, "mode"), Some(Argument::Text(mode)) if mode == "scrap")
        {
            return None;
        }
        let job = EditJob {
            at,
            index: object.index,
            durable: floor.revision,
            edit: Edit::ScrapFloor,
            duration: 0,
        };
        self.check_floor_scrap(&job).ok()?;
        Some(job)
    }

    pub(super) fn check_floor_scrap(&self, job: &EditJob) -> Result<(), &'static str> {
        let floor = self
            .topology
            .floors
            .get(&job.at)
            .ok_or("missing built floor")?;
        if job.at.2 > 0
            || floor.revision != job.durable
            || !floor.name.starts_with("WoodFloorLvl")
            || self
                .site(job.at)
                .and_then(|sq| sq.sprites.get(job.index as usize).copied())
                != Some(floor.sprite)
            || self
                .map
                .as_ref()
                .and_then(|map| map.tiles().sprite_id("blends_natural_01_64"))
                == Some(floor.sprite)
        {
            return Err("wooden floor changed");
        }
        Ok(())
    }

    pub(super) fn finish_floor_scrap(
        &mut self,
        actor: i16,
        job: &EditJob,
    ) -> Result<(), &'static str> {
        let at @ (x, y, z) = job.at;
        let mut floor = self.topology.floors[&at].clone();
        let name = "blends_natural_01_64";
        floor.sprite = self
            .map
            .as_ref()
            .and_then(|map| map.tiles().sprite_id(name))
            .ok_or("missing dirt sprite")?;
        // Pre-tracking floors used the same fixed one-plank, one-nail recipe.
        if floor.materials.is_empty() {
            floor.materials.insert("Base.Plank".into(), 1);
            floor.materials.insert("Base.Nails".into(), 1);
        }
        let drops = self.scrap_build_materials(
            actor,
            job.durable ^ x.rotate_left(16) ^ y,
            &floor.materials,
            None,
            true,
        )?;
        let mut writes = vec![Self::floor_record(at, &floor)?];
        let xp = if self.build_skill(actor) < self.sandbox.dismantle_xp_cutoff {
            self.stage_build_xp(actor, 5.0, &mut writes)?
        } else {
            None
        };
        let count = self.site(at).ok_or("missing floor site")?.sprites.len()
            + self.objects_on_site(at).len();
        let mut edits = Vec::new();
        let first = self.append_topology_drops(at, count, &drops, &mut edits)?;
        self.inventory
            .apply_item_edits(&edits, writes)
            .map_err(|_| "floor salvage commit failed")?;
        let mut body = Vec::new();
        put_i32(&mut body, floor.sprite);
        put_utf(&mut body, name);
        for value in [x, y, z, i32::from(job.index)] {
            put_i32(&mut body, value);
        }
        body.push(0);
        self.install_floor(at, floor);
        self.announce_m8_square(at, PacketType::UpdateItemSprite, body);
        self.tell_topology_drops(at, first, drops);
        if let Some(body) = xp {
            self.publish_build_xp(actor, body);
        }
        Ok(())
    }

    pub(super) fn check_floor(
        &self,
        job: &BuildJob,
        site: &nec_world::ChunkSquare,
    ) -> Result<(), &'static str> {
        let (x, y, z) = job.at;
        let tiles = self.map.as_ref().ok_or("missing map")?.tiles();
        if self.has_farm_plot(job.at)
            || site.sprites.iter().any(|&id| {
                id == job.sprite
                    || tiles
                        .sheet_of(id)
                        .is_some_and(|(sheet, _)| sheet.starts_with("vegetation_farming"))
            })
            || self.object_rows((x, y, z - 1)).iter().any(|row| tiles.is_stair(row.visible_sprite()))
            || self
                .site((x, y, z - 1))
                .is_some_and(|below| below.sprites.iter().any(|&id| tiles.is_stair(id)))
        {
            return Err("invalid floor site");
        }
        Ok(())
    }

    pub(super) fn finish_floor(
        &mut self,
        job: &BuildJob,
        recipe: &BuildRecipe,
        edits: Vec<ItemEdit>,
        materials: BuildMaterials,
        mut records: Vec<StoreWrite>,
    ) -> Result<(), &'static str> {
        let at @ (x, y, z) = job.at;
        let (site, grown) = self.plant_site(at).ok_or("missing floor site")?;
        let tiles = self.map.as_ref().ok_or("missing map")?.tiles();
        let base = site
            .sprites
            .iter()
            .position(|&id| tiles.is_floor(id))
            .ok_or("missing ground")?;
        let wood = recipe.carpentry > 0;
        let skill = if wood {
            self.build_skill(job.actor)
        } else {
            recipe.wear_skills.iter().map(|name| self.build_skill_level(job.actor, name)).max().unwrap_or(0)
        };
        let floor = Floor {
            materials,
            revision: self
                .topology
                .floors
                .get(&at)
                .map_or(1, |old| old.revision.wrapping_add(1)),
            sprite: job.sprite,
            name: recipe.name.clone(),
            health: recipe.health.max(0) + i32::from(skill) * recipe.skill_base_health,
        };
        let mut writes = vec![StoreWrite::put(
            Key::Meta(format!("{PREFIX}{x}:{y}:{z}")),
            serde_json::to_vec(&(at, &floor)).map_err(|_| "floor serialization")?,
        )];
        let mut removals = Vec::new();
        for (i, &id) in site.sprites.iter().enumerate().rev() {
            if i == base || !tiles.cleared_by_floor(id) {
                continue;
            }
            // Seasonal undergrowth has no authored slot. The floor itself
            // prevents its category from being scheduled on reload.
            let removal = if grown && i + 1 == site.sprites.len() {
                None
            } else {
                let mut r = self
                    .stage_authored_removal(
                        at,
                        i as i16,
                        site.legacy_object_index(i),
                        id,
                        &site.sprites,
                    )
                    .map_err(|_| "floor clearance")?;
                writes.append(&mut r.writes);
                Some(r)
            };
            removals.push((i, removal));
        }
        let slot = base - removals.iter().filter(|(i, _)| *i < base).count();
        writes.append(&mut records);
        let xp = if wood {
            self.stage_build_xp(job.actor, recipe.experience as f32, &mut writes)?
        } else {
            self.stage_recipe_xp(job.actor, recipe, &mut writes)?
        };
        self.inventory
            .apply_item_edits(&edits, writes)
            .map_err(|_| "floor commit failed")?;
        for (i, r) in removals {
            if let Some(r) = r {
                self.finish_authored_removal(r.object, r.laundry);
            }
            self.tell_topology_removed(at, i);
            for (owner, reply) in self.transactions.object_removed(at, i) {
                self.push(
                    Target::Player(owner as i16),
                    PacketType::ItemTransaction,
                    reply.encode(),
                );
            }
        }
        // RemoveItemFromSquare refreshes entity IDs from its index onward,
        // but AddItemToMap inserts directly without refreshing later objects.
        // Insert beside the old floor first so rack IDs end at their real slot.
        let rack = self.object_rows(at).iter()
            .any(|row| matches!(row.form, Form::DryingRack { .. }));
        let insert = slot + usize::from(rack);
        let payload = floor.body().to_remote(floor.sprite, at, insert as i32);
        self.install_floor(at, floor);
        if let Some(body) = xp {
            if wood {
                self.publish_build_xp(job.actor, body);
            } else {
                self.publish_recipe_xp(job.actor, body);
            }
        }
        self.publish_build_materials(job.actor, edits);
        if rack {
            self.announce_m8_square(at, PacketType::AddItemToMap, payload);
            self.tell_topology_removed(at, slot);
        } else {
            self.tell_topology_removed(at, slot);
            self.announce_m8_square(at, PacketType::AddItemToMap, payload);
        }
        let args = [("x", x), ("y", y), ("z", z)]
            .into_iter()
            .map(|(key, v)| (Value::Text(key.into()), Value::Number(v.into())))
            .collect();
        let command = Command {
            slot: 0,
            module: "erosion".into(),
            verb: "disableForSquare".into(),
            args,
        };
        self.announce_m8_square(at, PacketType::ClientCommand, command.encode_server());
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use nec_game::fixtures::store_with_failure_injection;

    #[test]
    fn floating_stair_support_and_shared_landing_survive_flight_demolition() {
        let media = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
        let data = nec_game::GameData::load(&media, "Muldraugh, KY").unwrap();
        let mut game = Game::new(data.inventory(Box::new(nec_persist::MemoryStore::new()), 81));
        game.set_world(data.world.clone());
        game.load_topology(Some(&media)).unwrap();
        game.prepare_character(1, "builder", 0, &[], &[], &[]).unwrap();
        game.slots.insert(1, 0);
        let id = |s| data.world.tiles().sprite_id(s).unwrap();
        let bag = ContainerId::PlayerInventory { player: 1 };
        game.bodies.get_mut(&1).unwrap().condition.other_skill_xp.insert("Woodwork".into(), 10000.0);
        for (i, name) in (0..52).map(|_| "Base.Plank").chain((0..32).map(|_| "Base.Nails"))
            .chain(["Base.Hammer","Base.Sledgehammer"]).enumerate() {
            let item = game.inventory.build_item(game.inventory.catalog().lookup(name).unwrap(), 100+i as i32).unwrap();
            game.inventory.insert_item(&bag, item).unwrap();
        }
        let job = |at, north| BuildJob {
            actor: 1, id: 1, at, recipe: "Wood_Stairs".into(),
            sprite: id(if north { "carpentry_02_90" } else { "carpentry_02_98" }),
            north, open_sprite: None, due: 0, material_sources: vec![bag.clone()],
            entity_recipe: true, special: None,
        };
        let demolish = |game: &mut Game, at: At| {
            let durable = game.object_rows(at)[0].id;
            let index = game.site(at).unwrap().dynamic_index(0) as i16;
            game.positions.insert(1, (at.0 as f32+0.5, at.1 as f32+0.5, at.2 as f32));
            game.finish_sledgehammer(1, EditJob { at, durable, index, edit: Edit::Sledgehammer, duration: 5000 }).unwrap();
        };
        let first = job((10638,9463,0),true);
        let shared = (10637,9463,1);
        let upper = job((10636,9462,1),true);
        game.positions.insert(1, (10641.5,9463.5,0.0));
        game.finish_build(&first).unwrap();
        game.positions.insert(1, (10637.5,9463.5,1.0));
        assert!(game.finish_build(&job((10636,9460,1),true)).is_err());
        game.finish_build(&upper).unwrap();
        let post = (10636,9462,0);
        assert_eq!(game.object_rows(post)[0].sprite,id("carpentry_02_94"));
        assert!(game.topology.floors.contains_key(&(10635,9462,2)));
        demolish(&mut game,(10637,9462,1));
        assert!(!game.topology.floors.contains_key(&(10635,9462,2)));
        assert_eq!(game.object_rows(post)[0].health,500);
        for x in 10636..=10638 { assert!(game.object_rows((x,9462,1)).is_empty()); }
        game.positions.insert(1,(10637.5,9467.5,0.0));
        game.finish_build(&job((10637,9464,0),false)).unwrap();
        demolish(&mut game,(10639,9463,0));
        assert!(game.topology.floors.contains_key(&shared));
        game.positions.insert(1,(10641.5,9463.5,0.0));
        game.finish_build(&first).unwrap();
        demolish(&mut game,(10637,9465,0));
        assert!(game.topology.floors.contains_key(&shared));
        demolish(&mut game,first.at);
        assert!(!game.topology.floors.contains_key(&shared));
        assert!(!game.site(shared).is_some_and(|sq| data.world.tiles().has_floor(&sq.sprites)));
    }

    #[test]
    fn stair_clearance_and_landing_connections_follow_the_flight_axis() {
        let media = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
        let data = nec_game::GameData::load(&media, "Muldraugh, KY").unwrap();
        let mut game = Game::new(data.inventory(Box::new(nec_persist::MemoryStore::new()), 81));
        game.set_world(data.world.clone());
        game.load_topology(Some(&media)).unwrap();
        game.prepare_character(1, "builder", 0, &[], &[], &[]).unwrap();
        game.slots.insert(1, 0);
        let id = |s| data.world.tiles().sprite_id(s).unwrap();
        let bag = ContainerId::PlayerInventory { player: 1 };
        game.bodies.get_mut(&1).unwrap().condition.other_skill_xp.insert("Woodwork".into(), 10000.0);
        for (i, name) in (0..26).map(|_| "Base.Plank").chain((0..16).map(|_| "Base.Nails"))
            .chain(["Base.Hammer"]).enumerate() {
            let item = game.inventory.build_item(game.inventory.catalog().lookup(name).unwrap(), 100+i as i32).unwrap();
            game.inventory.insert_item(&bag, item).unwrap();
        }
        let job = |at, north| BuildJob {
            actor: 1, id: 1, at, recipe: "Wood_Stairs".into(),
            sprite: id(if north { "carpentry_02_90" } else { "carpentry_02_98" }),
            north, open_sprite: None, due: 0, material_sources: vec![bag.clone()],
            entity_recipe: true, special: None,
        };
        for (x,y,north,dx,dy) in [(10638,9463,true,1,0),(10642,9464,false,0,1)] {
            let first = job((x,y,0),north);
            game.positions.insert(1, ((x+3*dx) as f32+0.5,(y+3*dy) as f32+0.5,0.0));
            let (at, _, floor) = game.stair_landing(&first).unwrap().unwrap();
            game.install_floor(at, floor);
            assert!(game.stair_landing(&first).unwrap().is_none());
            game.finish_build(&first).unwrap();
            for i in 1..=3 {
                let origin = (x-i*dx,y-i*dy,1);
                assert_eq!(game.stair_landing(&job(origin,north)).err(), Some("stair flight overlaps a connected landing"));
            }
            assert!(game.stair_landing(&job(at,!north)).is_ok());
            assert!(game.stair_landing(&job((x,y,31),north)).is_err());
            for i in 0..3 {
                let upper = (x+i*dx,y+i*dy,1);
                let mut obstacle = game.objects_on_site(first.at)[0].clone();
                obstacle.sprite = id("carpentry_02_57");
                game.topology.squares.insert(upper, vec![obstacle]);
                assert_eq!(game.stair_landing(&first).err(), Some("obstructed stair headroom"));
                game.topology.squares.remove(&upper);
            }
            let mut obstacle = game.objects_on_site(first.at)[0].clone();
            obstacle.sprite = id("carpentry_01_19");
            game.topology.squares.insert(at, vec![obstacle]);
            assert_eq!(game.stair_landing(&first).err(), Some("blocked stair landing"));
            game.topology.squares.remove(&at);
        }
    }

    #[test]
    fn stair_shoreline_checks_the_section_and_sprite_before_consumption() {
        let media = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
        let data = nec_game::GameData::load(&media, "Muldraugh, KY").unwrap();
        let mut game = Game::new(data.inventory(Box::new(nec_persist::MemoryStore::new()), 81));
        game.set_world(data.world.clone());
        game.load_topology(Some(&media)).unwrap();
        game.prepare_character(1, "builder", 0, &[], &[], &[]).unwrap();
        for (x,y,dx,dy,wood,log,metal) in [
            (10717,9257,1,0,"carpentry_02_90","crafted_02_104","constructedobjects_01_90"),
            (10708,9255,0,1,"carpentry_02_98","crafted_02_98","constructedobjects_01_98"),
        ] {
            for i in -1..=2 {
                let site = game.site((x+i*dx,y+i*dy,0)).unwrap();
                assert_eq!(site.sprites.iter().any(|&s| data.world.tiles().is_water_tile(s)), i<2, "{x} {y} {i} {:?}", site.sprites);
            }
            for (name,tile) in [("Wood_Stairs",wood),("Log_Stairs",log),("Metal_Stairs",metal)] {
                let recipe = &game.topology.recipes[name];
                let sprite = data.world.tiles().sprite_id(tile).unwrap();
                assert_eq!(game.checked_footprint(1,(x-dx,y-dy,0),sprite,recipe).is_ok(), name=="Metal_Stairs");
                let result = game.checked_footprint(1,(x,y,0),sprite,recipe);
                assert_eq!(result.is_ok(), name=="Metal_Stairs", "{name} {x} {result:?}");
            }
        }
    }

    #[test]
    fn floor_commit_preserves_terrain_on_failure_and_stops_growth_on_success() {
        let media = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
        let data = nec_game::GameData::load(&media, "Muldraugh, KY").unwrap();
        let (store, fail) = store_with_failure_injection(Box::new(nec_persist::MemoryStore::new()));
        let mut game = Game::new(data.inventory(store, 81));
        game.set_world(data.world.clone());
        game.load_topology(Some(&media)).unwrap();
        game.prepare_character(1, "builder", 0, &[], &[], &[])
            .unwrap();
        game.slots.insert(1, 0);
        game.topology
            .legacy_woodwork
            .insert("builder".into(), 10000);
        let at = (10751, 9400, 0);
        game.positions.insert(1, (10750.5, 9400.5, 0.0));
        let bag = ContainerId::PlayerInventory { player: 1 };
        for name in ["Base.Hammer", "Base.Plank", "Base.Nails"] {
            let registry = game.inventory.catalog().lookup(name).unwrap();
            let id = game.inventory.allocate_container_id();
            let item = game.inventory.build_item(registry, id).unwrap();
            game.inventory.insert_item(&bag, item).unwrap();
        }
        let tiles = data.world.tiles();
        for level in 1..=3 {
            let recipe = &game.topology.recipes[&format!("WoodFloorLvl{level}")];
            assert_eq!(recipe.kind, Kind::Floor);
            assert_eq!(
                recipe.west.as_deref(),
                Some(format!("carpentry_02_{}", 59 - level).as_str())
            );
        }
        for (name, clear) in [
            ("floors_rugs_01_56", false),
            ("e_riverbirch_1_1", false),
            ("e_newgrass_1_41", true),
            ("blends_natural_01_22", true),
        ] {
            assert_eq!(
                tiles.cleared_by_floor(tiles.sprite_id(name).unwrap()),
                clear,
                "{name}"
            );
        }
        let sprite = tiles.sprite_id("carpentry_02_58").unwrap();
        let job = BuildJob {
            actor: 1,
            id: 1,
            at,
            recipe: "WoodFloorLvl1".into(),
            sprite,
            north: false,
            open_sprite: None,
            due: 0,
            material_sources: vec![bag.clone()],
            entity_recipe: true,
            special: None,
        };
        let before = game.site(at).unwrap();
        assert!(before.sprites.len() > 1);
        let revision = || data.world.chunk_layout_revision(at.0 / 8, at.1 / 8);
        let old = revision();
        game.check_build(&job).unwrap();
        let key = game.craft_knowledge_key(1).unwrap();
        let original = game.inventory.store().get(&key);
        fail();
        assert!(game.finish_build(&job).is_err());
        assert_eq!(game.inventory.store().get(&key), original);
        assert!(!game.outbox.iter().any(|p| p.kind == PacketType::SyncPlayerFields
            && p.payload.get(2) == Some(&64)));
        assert_eq!(game.site(at).unwrap(), before);
        assert_eq!(game.inventory.items_in(&bag).unwrap().len(), 3);
        assert_eq!(revision(), old);
        game.finish_build(&job).unwrap();
        let saved: serde_json::Value =
            serde_json::from_slice(&game.inventory.store().get(&key).unwrap()).unwrap();
        assert_eq!(saved["history"]["WoodFloorLvl1"][0], 1);
        assert!(revision() > old);
        assert_eq!(game.inventory.items_in(&bag).unwrap().len(), 1);
        let after = game.site(at).unwrap();
        assert_eq!(after.sprites, vec![sprite]);
        assert!(after.stock_nature);
        assert_eq!(game.check_build(&job).err(), Some("invalid floor site"));
        assert_eq!(
            game.inventory.store().meta_entries(PREFIX).unwrap().len(),
            1
        );
        let floor = &game.topology.floors[&at];
        assert_eq!(floor.materials["Base.Plank"], 1);
        assert_eq!(floor.materials["Base.Nails"], 1);
        assert_eq!(floor.materials.len(), 2);
        let scrap = EditJob {
            at,
            index: 0,
            durable: floor.revision,
            edit: Edit::ScrapFloor,
            duration: 17000,
        };
        assert!(game.check_build_edit(1, &scrap).is_err());
        let saw = game.inventory.catalog().lookup("Base.Saw").unwrap();
        let id = game.inventory.allocate_container_id();
        let item = game.inventory.build_item(saw, id).unwrap();
        game.inventory.insert_item(&bag, item).unwrap();
        game.check_build_edit(1, &scrap).unwrap();
        let ground = ContainerId::Floor {
            x: at.0,
            y: at.1,
            z: 0,
            squares: Vec::new(),
        };
        fail();
        assert!(game.finish_build_edit(1, scrap.clone()).is_err());
        assert_eq!(game.site(at).unwrap().sprites, vec![sprite]);
        assert!(game.inventory.items_in(&ground).unwrap().is_empty());
        game.finish_build_edit(1, scrap.clone()).unwrap();
        let dirt = tiles.sprite_id("blends_natural_01_64").unwrap();
        assert_eq!(game.site(at).unwrap().sprites, vec![dirt]);
        let drops = game.inventory.items_in(&ground).unwrap();
        assert!((1..=2).contains(&drops.len()));
        game.topology.floors.clear();
        game.load_built_floors().unwrap();
        assert_eq!(game.topology.floors[&at].sprite, dirt);
        assert!(game.finish_build_edit(1, scrap).is_err());
        assert_eq!(game.inventory.items_in(&ground).unwrap(), drops);
    }
}
