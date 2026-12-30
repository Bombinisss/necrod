//! ISEmptyGraves uses a pair of named thumpables. Keep the two records
//! and the consumed body in one authoritative edit, even across chunks.
use super::*;
use nec_proto::{
    lifecycle::DeadBody,
    table::{self, Table, Value},
};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(in crate::game) struct Half {
    north: bool,
    second: bool,
    partner: i32,
    count: u8,
    filled: bool,
}

fn neighbor((x, y, z): At, north: bool, second: bool) -> At {
    let delta = if second { 1 } else { -1 };
    if north {
        (x, y + delta, z)
    } else {
        (x + delta, y, z)
    }
}

fn sprite(north: bool, second: bool, filled: bool) -> String {
    let n = match (north, second) {
        (false, false) => 33,
        (false, true) => 32,
        (true, false) => 34,
        (true, true) => 35,
    };
    format!(
        "location_community_cemetary_01_{}",
        n + if filled { 8 } else { 0 }
    )
}

impl Half {
    fn fields(self) -> Table {
        vec![
            (
                Value::Text("spriteType".into()),
                Value::Text(if self.second { "sprite2" } else { "sprite1" }.into()),
            ),
            (
                Value::Text("corpses".into()),
                Value::Number(f64::from(self.count)),
            ),
            (Value::Text("filled".into()), Value::Bool(self.filled)),
        ]
    }
    pub(super) fn body(self, row: &Object) -> ObjectBody {
        let mut body = vec![8];
        put_utf(&mut body, "EmptyGraves");
        // IsoThumpable saves the interaction data separately from the Lua
        // placement cursor. Do not retain client references or cursor state.
        let flags = (1_i64 << 38) | (1 << 22) | 32 | if self.north { 4 } else { 0 };
        put_i64(&mut body, flags);
        put_i32(&mut body, row.sprite);
        table::write_save(&self.fields(), &mut body);
        put_utf(&mut body, "ZombieThumpGeneric");
        ObjectBody::Custom {
            class: 18,
            special: true,
            header: 36,
            body,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
enum Operation {
    Fill(i32),
    Animal(i32),
    Released(At, (i16, u8)),
}

#[derive(Clone, Debug, PartialEq)]
pub(in crate::game) struct Action {
    at: At,
    index: i16,
    id: i32,
    half: Half,
    op: Operation,
}

impl Action {
    pub(in crate::game) fn duration(&self) -> i64 {
        let units = if matches!(self.op, Operation::Fill(_)) {
            150
        } else {
            300
        };
        units * timed_action::DURATION_UNIT_MS
    }
}

impl Game {
    pub(super) fn grave_build_request(
        &self,
        actor: i16,
        id: u8,
        at: At,
        north: bool,
        name: &str,
        data: &Arguments,
    ) -> Option<BuildJob> {
        let Argument::Table(args) = Argument::named(data, "Arguments")? else {
            return None;
        };
        let Argument::Item(ContainerId::PlayerInventory { player }, item) =
            Argument::named(args, "equipBothHandItem")?
        else {
            return None;
        };
        if !self.wire_player_is(actor, *player) || name != sprite(north, false, false) {
            return None;
        }
        for (key, n, s) in [
            ("sprite", false, false),
            ("sprite2", false, true),
            ("northSprite", true, false),
            ("northSprite2", true, true),
        ] {
            if !matches!(Argument::named(args,key),Some(Argument::Text(v)) if *v==sprite(n,s,false))
            {
                return None;
            }
        }
        Some(BuildJob {
            actor,
            id,
            at,
            recipe: String::new(),
            north,
            sprite: self.map.as_ref()?.tiles().sprite_id(name)?,
            open_sprite: None,
            due: 0,
            material_sources: Vec::new(),
            entity_recipe: false,
            special: Some(SpecialBuild::Grave(*item)),
        })
    }

    fn grave_item(&mut self, actor: i16, item: i32, tag: &str) -> bool {
        let root = ContainerId::PlayerInventory { player: actor };
        self.own_inventory_item(actor, &root, item)
            .is_some_and(|it| {
                it.condition() != Some(0)
                    && self
                        .inventory
                        .catalog()
                        .info(it.registry_id())
                        .is_some_and(|i| i.script.tags.iter().any(|t| t == tag))
            })
    }

    pub(super) fn check_grave_site(
        &mut self,
        job: &BuildJob,
        tool: i32,
    ) -> Result<(), &'static str> {
        let actor = job.actor;
        let other = neighbor(job.at, job.north, false);
        if self.dead.contains(&actor)
            || self.seated_position(actor).is_some()
            || job.at.2 != 0
            || !(self.within_fixture_reach(actor, job.at, 1)
                || self.within_fixture_reach(actor, other, 1))
            || !self.grave_item(actor, tool, "base:diggrave")
        {
            return Err("invalid gravedigger or tool");
        }
        let tiles = self.map.as_ref().ok_or("missing grave map")?.tiles();
        for at in [job.at, other] {
            let site = self.site(at).ok_or("missing grave site")?;
            if !self.house_interaction_allowed(actor, at.0, at.1)
                || !self.house_construction_allowed(actor, at.0, at.1)
                || site.room.is_some()
                || self.has_farm_plot(at)
                || !self.object_rows(at).is_empty()
                || !tiles.is_walkable_floor(&site.sprites)
                || tiles.is_water_floor(&site.sprites)
                || !site.sprites.iter().any(|&id| {
                    tiles.is_floor(id)
                        && tiles.sheet_of(id).is_some_and(|(s, _)| {
                            s.starts_with("floors_exterior_natural") || s == "blends_natural_01"
                        })
                })
                || site.sprites.iter().any(|&id| tiles.blocks_foot_traffic(id))
            {
                return Err("unavailable grave site");
            }
        }
        Ok(())
    }

    pub(super) fn dig_grave(&mut self, job: &BuildJob, tool: i32) -> Result<(), &'static str> {
        self.check_grave_site(job, tool)?;
        let a = self.next_object_id().ok_or("grave ids exhausted")?;
        let b = a.checked_add(1).ok_or("grave ids exhausted")?;
        let mut writes = Vec::new();
        let mut changes = Vec::new();
        let mut cleared = Vec::new();
        let mut added = Vec::new();
        for (at, id, partner, second) in [
            (job.at, a, b, false),
            (neighbor(job.at, job.north, false), b, a, true),
        ] {
            let (site, grown) = self.plant_site(at).ok_or("missing grave site")?;
            let tiles = self.map.as_ref().ok_or("missing map")?.tiles();
            let sprite = tiles
                .sprite_id(&sprite(job.north, second, false))
                .ok_or("missing grave sprite")?;
            if let Some((i, &s)) = site
                .sprites
                .iter()
                .enumerate()
                .find(|(_, s)| tiles.can_remove_grass(**s))
            {
                let slot = if grown && i + 1 == site.sprites.len() {
                    nec_world::REMOVED_GROWTH
                } else {
                    site.legacy_object_index(i)
                };
                let r = self
                    .stage_authored_removal(at, i as i16, slot, s, &site.sprites)
                    .map_err(|_| "grave grass")?;
                writes.extend(r.writes);
                cleared.push((at, i, r.object, r.laundry));
            }
            let half = Half {
                north: job.north,
                second,
                partner,
                count: 0,
                filled: false,
            };
            let row = Object {
                id,
                name: "EmptyGraves".into(),
                sprite,
                health: 500,
                max_health: 500,
                form: Form::Grave(half),
            };
            changes.push((at, vec![row.clone()]));
            added.push((at, row));
        }
        self.commit_topologies(changes, &[], writes)?;
        for (at, i, object, laundry) in cleared {
            self.finish_authored_removal(object, laundry);
            self.tell_topology_removed(at, i);
            for (owner, reply) in self.transactions.object_removed(at, i) {
                self.push(
                    Target::Player(owner as i16),
                    PacketType::ItemTransaction,
                    reply.encode(),
                );
            }
        }
        for (at, row) in added {
            if let Some(site) = self.site(at) {
                self.tell_topology_added(at, site.dynamic_index(0), &row)
            }
        }
        Ok(())
    }

    fn grave_release(
        &self,
        actor: i16,
        at: At,
    ) -> Option<(nec_persist::CorpseSquare, (i16, u8), u8)> {
        if at.2 != 0
            || !self.near_site(actor, at, 2.25)
            || !self.house_interaction_allowed(actor, at.0, at.1)
        {
            return None;
        }
        self.inventory
            .store()
            .corpses_in_chunk(at.0.div_euclid(8), at.1.div_euclid(8))
            .into_iter()
            .filter_map(|row| {
                let sq = row.square;
                if (sq.x, sq.y, sq.z) != at {
                    return None;
                }
                let id = DeadBody::saved_id(&row.appearance).ok()?;
                if !self.corpse_expiry.released_by(id.0, actor) {
                    return None;
                }
                let body = DeadBody::saved_human(&row.appearance).ok()??;
                Some((
                    sq,
                    id,
                    if body.was_zombie {
                        crate::game::CHARACTER_ZOMBIE
                    } else {
                        crate::game::CHARACTER_PLAYER
                    },
                ))
            })
            .min_by_key(|r| r.0.index)
    }

    pub(in crate::game) fn prepare_grave(
        &mut self,
        actor: i16,
        request: &TimedRequest,
    ) -> Result<Action, &'static str> {
        let args =
            timed_action::arguments(&request.arguments).map_err(|_| "invalid grave action")?;
        let arg = |k| Argument::named(&args, k);
        if !matches!(arg("character"),Some(Argument::Player(id,0)) if self.wire_player_is(actor,*id))
        {
            return Err("wrong grave actor");
        }
        let fill = request.kind == "ISFillGrave";
        let Some(Argument::Object(obj)) = arg(if fill { "graves" } else { "grave" }) else {
            return Err("missing grave");
        };
        let at = (obj.x, obj.y, i32::from(obj.z));
        let (_, row) = self
            .dynamic_object(at, i32::from(obj.index))
            .ok_or("no grave")?;
        let Form::Grave(half) = row.form else {
            return Err("not a grave");
        };
        let id = row.id;
        let op = if fill {
            // The stock constructor saves the shovel as 'item', but the
            // serialized argument is 'shovel' (null). Resolve the actual tool.
            let items = self.check_fixture_move_access(actor, at)?;
            let primary = self.hands.get(&actor).map(|p| p.0);
            let tool = items
                .iter()
                .filter(|item| {
                    item.condition() != Some(0)
                        && self
                            .inventory
                            .catalog()
                            .info(item.registry_id())
                            .is_some_and(|i| i.script.tags.iter().any(|t| t == "base:diggrave"))
                })
                .max_by_key(|it| Some(it.id()) == primary)
                .ok_or("missing grave shovel")?;
            Operation::Fill(tool.id())
        } else if let Some(Argument::Square(x, y, z)) = arg("bodySquare") {
            let at = (*x, *y, i32::from(*z));
            let (_, body, _) = self
                .grave_release(actor, at)
                .ok_or("no body released here")?;
            Operation::Released(at, body)
        } else {
            let Some(Argument::Item(ContainerId::PlayerInventory { player }, item)) =
                arg("primaryHandItem")
            else {
                return Err("missing animal");
            };
            if !self.wire_player_is(actor, *player) {
                return Err("wrong animal owner");
            }
            Operation::Animal(*item)
        };
        let job = Action {
            at,
            index: obj.index,
            id,
            half,
            op,
        };
        self.check_grave(actor, &job)?;
        Ok(job)
    }

    fn check_grave(&mut self, actor: i16, job: &Action) -> Result<(), &'static str> {
        if self.dead.contains(&actor)
            || self.seated_position(actor).is_some()
            || job.at.2 != 0
            || !self.within_fixture_reach(actor, job.at, 1)
            || job.half.filled
        {
            return Err("unavailable grave");
        }
        let (_, row) = self
            .dynamic_object(job.at, i32::from(job.index))
            .ok_or("grave moved")?;
        if row.id != job.id || !matches!(row.form,Form::Grave(h) if h==job.half) {
            return Err("grave changed");
        }
        let other = neighbor(job.at, job.half.north, job.half.second);
        let mate = Half {
            second: !job.half.second,
            partner: job.id,
            ..job.half
        };
        if !self
            .object_rows(other)
            .iter()
            .any(|r| r.id == job.half.partner && matches!(r.form,Form::Grave(h) if h==mate))
        {
            return Err("grave second half changed");
        }
        for at in [job.at, other] {
            if !self.house_interaction_allowed(actor, at.0, at.1) {
                return Err("protected grave");
            }
        }
        if let Operation::Fill(tool) = job.op {
            return self
                .grave_item(actor, tool, "base:diggrave")
                .then_some(())
                .ok_or("shovel unavailable");
        }
        if job.half.count >= 5 || !self.near_site(actor, job.at, 1.5_f32.sqrt()) {
            return Err("grave full or unreachable");
        }
        match job.op {
            Operation::Animal(id)
                if self.hands.get(&actor).is_some_and(|h| h.0 == id)
                    && self.grave_item(actor, id, "base:animalcorpse") =>
            {
                Ok(())
            }
            Operation::Released(at, id)
                if self.grave_release(actor, at).is_some_and(|r| r.1 == id) =>
            {
                Ok(())
            }
            _ => Err("burial requires held animal or released body"),
        }
    }

    pub(in crate::game) fn finish_grave(&mut self, actor: i16, job: Action) -> Result<(), Reject> {
        self.check_grave(actor, &job).map_err(Reject::Unsupported)?;
        let mut changes = Vec::new();
        let mut updates = Vec::new();
        let other = neighbor(job.at, job.half.north, job.half.second);
        for (at, id) in [(job.at, job.id), (other, job.half.partner)] {
            let mut rows = self.objects_on_site(at);
            let local = rows
                .iter()
                .position(|r| r.id == id)
                .ok_or(Reject::NotOnTheFloor)?;
            let index = self
                .site(at)
                .ok_or(Reject::NotOnTheFloor)?
                .dynamic_index(local);
            let row = &mut rows[local];
            let Form::Grave(half) = &mut row.form else {
                return Err(Reject::NotOnTheFloor);
            };
            if matches!(job.op, Operation::Fill(_)) {
                half.filled = true;
                row.sprite = self
                    .map
                    .as_ref()
                    .and_then(|m| m.tiles().sprite_id(&sprite(half.north, half.second, true)))
                    .ok_or(Reject::NotOnTheFloor)?;
            } else {
                half.count += 1
            }
            updates.push((at, index, *half, row.sprite));
            changes.push((at, rows));
        }
        match job.op {
            Operation::Released(at, identity) => {
                let (square, id, character) = self
                    .grave_release(actor, at)
                    .filter(|r| r.1 == identity)
                    .ok_or(Reject::NotOnTheFloor)?;
                let next = self.reanimations.cancel_waiting(id.0);
                let mut writes = vec![self.world_age_write()];
                if let Some(state) = &next {
                    writes.push(state.write())
                }
                self.commit_topology_records(
                    changes,
                    &[],
                    writes,
                    None,
                    |inventory, records, coverage| {
                        if coverage.is_some() {
                            return Err(Reject::Unsupported(
                                "unexpected power change during burial",
                            ));
                        }
                        inventory.retire_corpse(square, records)
                    },
                )
                .map_err(Reject::Unsupported)?;
                if let Some(state) = next {
                    self.reanimations = state
                }
                self.publish_retired_body(square, id.0, id.1, character);
            }
            Operation::Animal(item) => {
                let edits = vec![ItemEdit {
                    container: ContainerId::PlayerInventory { player: actor },
                    remove: Some(item),
                    insert: None,
                }];
                let hands = self.hands_after_edits(actor, &edits);
                self.commit_topologies(changes, &edits, vec![])
                    .map_err(Reject::Unsupported)?;
                self.publish_item_edits(actor, edits);
                self.publish_edited_hands(actor, hands);
                self.sync_carry_change(actor);
            }
            Operation::Fill(_) => self
                .commit_topologies(changes, &[], vec![])
                .map_err(Reject::Unsupported)?,
        }
        for (at @ (x, y, z), index, half, sprite) in updates {
            let mut data = vec![1];
            put_i16(&mut data, index as i16);
            put_i32(&mut data, x);
            put_i32(&mut data, y);
            data.extend([z as u8, 1]);
            table::write_save(&half.fields(), &mut data);
            self.announce_m8_square(at, PacketType::ObjectModData, data);
            if half.filled {
                let mut data = vec![];
                put_i32(&mut data, sprite);
                put_utf(&mut data, "");
                for v in [x, y, z, index as i32] {
                    put_i32(&mut data, v)
                }
                data.push(0);
                self.announce_m8_square(at, PacketType::UpdateItemSprite, data);
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use nec_game::fixtures::store_with_failure_injection;
    use nec_proto::{item::ItemContainerData, lifecycle};

    fn bytes(s: &str) -> Vec<u8> {
        (0..s.len())
            .step_by(2)
            .map(|p| u8::from_str_radix(&s[p..p + 2], 16).unwrap())
            .collect()
    }
    fn request(s: &str) -> TimedRequest {
        timed_action::NetTimedAction::decode(&bytes(s))
            .unwrap()
            .request
            .unwrap()
    }
    #[test]
    fn native_pair_rechecks_tools_counts_and_commits_burial_once() {
        let media = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
        let data = nec_game::GameData::load_default(&media, "Muldraugh, KY").unwrap();
        let (store, fail) = store_with_failure_injection(Box::new(nec_persist::MemoryStore::new()));
        let mut game = Game::new(data.inventory(store, 52));
        game.set_world(data.world.clone());
        game.prepare_character(1, "maker", 0, &[], &[], &[])
            .unwrap();
        game.slots.insert(1, 0);
        let at = (10645, 10265, 0);
        let other = (10644, 10265, 0);
        let pos = (10645.5, 10266.5, 0.);
        assert!(game.player_ready(1, pos));
        let root = ContainerId::PlayerInventory { player: 1 };
        let shovel = 0x7fa787e7;
        let animal = 0x66731905;
        // Captured 42.23.0 stock48 graveDig, graveBury and graveFill.
        let dig=bytes("020100004626540046206400000000000000216c6f636174696f6e5f636f6d6d756e6974795f63656d65746172795f30315f3333000000020100045479706501000d4953456d707479477261766573010009417267756d656e747304000000050100067370726974650100216c6f636174696f6e5f636f6d6d756e6974795f63656d65746172795f30315f3333010007737072697465320100216c6f636174696f6e5f636f6d6d756e6974795f63656d65746172795f30315f333201000b6e6f7274685370726974650100216c6f636174696f6e5f636f6d6d756e6974795f63656d65746172795f30315f333401000c6e6f727468537072697465320100216c6f636174696f6e5f636f6d6d756e6974795f63656d65746172795f30315f33350100116571756970426f746848616e644974656d060700007fa787e7");
        let bury=request("04010000000c495342757279436f727073650000000000040100096368617261637465720800000001000567726176650701000100002995000028190001000f7072696d61727948616e644974656d060700006673190501000a626f64795371756172651b");
        let fill=request("06010000000b495346696c6c4772617665000000000003010009636861726163746572080000000100066772617665730701000100002995000028190001000673686f76656c1b");
        game.on_build_action(1, &dig);
        assert!(!game.has_build_action(1));
        for (name, id) in [("Base.Shovel", shovel), ("Base.CorpseAnimal", animal)] {
            let reg = game.inventory.catalog().lookup(name).unwrap();
            let it = game.inventory.build_item(reg, id).unwrap();
            game.inventory.insert_item(&root, it).unwrap();
        }
        let mut forged = dig.clone();
        forged[51] = b'5';
        game.on_build_action(1, &forged);
        assert!(!game.has_build_action(1));
        game.hands.insert(1, (shovel, shovel));
        game.on_build_action(1, &dig);
        assert!(game.has_build_action(1));
        game.on_build_action(1, &[2, 0, 0, 0]);
        assert!(!game.has_build_action(1));
        assert!(game.object_rows(at).is_empty());
        game.on_build_action(1, &dig);
        let job = game.topology.pending.remove(&(1, 2)).unwrap().job;
        assert_eq!(game.build_duration_units(1, 150), 3000);
        game.outbox.clear();
        fail();
        assert!(game.finish_build(&job).is_err());
        assert!(game.object_rows(at).is_empty() && game.object_rows(other).is_empty());
        assert!(game.outbox.is_empty());
        game.finish_build(&job).unwrap();
        assert!(game.finish_build(&job).is_err());
        let check = |g: &Game, n, filled| {
            for at in [at, other] {
                let [r] = g.object_rows(at) else {
                    panic!("missing half")
                };
                let Form::Grave(h) = r.form else {
                    panic!("not a grave")
                };
                assert_eq!((h.count, h.filled), (n, filled));
            }
        };
        check(&game, 0, false);
        assert!(game.prepare_grave(1, &bury).is_err());
        let stale = game.prepare_grave(1, &fill).unwrap();
        assert_eq!(stale.duration(), 3000);
        game.hands.insert(1, (animal, -1));
        let first = game.prepare_grave(1, &bury).unwrap();
        assert_eq!(first.duration(), 6000);
        game.outbox.clear();
        fail();
        assert!(game.finish_grave(1, first.clone()).is_err());
        assert!(game.outbox.is_empty());
        assert!(game.own_inventory_item(1, &root, animal).is_some());
        check(&game, 0, false);
        game.finish_grave(1, first.clone()).unwrap();
        assert!(game.finish_grave(1, first).is_err());
        assert!(game.finish_grave(1, stale).is_err());
        assert!(game.own_inventory_item(1, &root, animal).is_none());
        check(&game, 1, false);
        // Synthetic released-body setup. Exercise the real retirement,
        // failure and authorization paths independently of drag animations.
        let here = (10645, 10266, 0);
        let mut inv = ItemContainerData::new("inventorymale", 8);
        inv.items.push(ItemRecord::plain(7, 7_000_111));
        let (square, identity) = game.next_corpse(pos.into()).unwrap();
        let body = DeadBody {
            position: pos.into(),
            female: false,
            descriptor: None,
            was_zombie: true,
            persistent_outfit_id: 0,
            visual: &lifecycle::default_visual(),
            object_id: identity,
            container_id: 100,
            inventory: &inv,
            worn: &[],
            attached: &[],
            fall_on_front: false,
            angle: 0.,
            death_time: 0.,
            reanimate_time: -1.,
        };
        game.inventory.add_corpse(square, &body, None).unwrap();
        game.corpse_expiry.remember_zombie(identity.0, 12, square);
        game.corpse_expiry.released(identity.0, 2);
        assert!(game.grave_release(1, here).is_none());
        game.corpse_expiry.released(identity.0, 1);
        let mut human = game.prepare_grave(1, &fill).unwrap();
        human.op = Operation::Released(here, identity);
        game.outbox.clear();
        fail();
        assert!(game.finish_grave(1, human.clone()).is_err());
        assert!(game.outbox.is_empty());
        check(&game, 1, false);
        assert!(game.grave_release(1, here).is_some());
        game.finish_grave(1, human.clone()).unwrap();
        assert!(game.finish_grave(1, human).is_err());
        assert_eq!(game.inventory.corpses_on(here.0, here.1, here.2), 0);
        check(&game, 2, false);
        for n in 3..=6 {
            let reg = game
                .inventory
                .catalog()
                .lookup("Base.CorpseAnimal")
                .unwrap();
            let it = game.inventory.build_item(reg, animal).unwrap();
            game.inventory.insert_item(&root, it).unwrap();
            game.hands.insert(1, (animal, -1));
            if n == 6 {
                assert!(game.prepare_grave(1, &bury).is_err());
                break;
            }
            let b = game.prepare_grave(1, &bury).unwrap();
            game.finish_grave(1, b).unwrap();
            check(&game, n, false);
        }
        game.hands.insert(1, (shovel, shovel));
        let close = game.prepare_grave(1, &fill).unwrap();
        fail();
        assert!(game.finish_grave(1, close.clone()).is_err());
        check(&game, 5, false);
        game.finish_grave(1, close.clone()).unwrap();
        check(&game, 5, true);
        assert!(game.finish_grave(1, close).is_err());
        assert!(game.prepare_grave(1, &bury).is_err());
    }
}
