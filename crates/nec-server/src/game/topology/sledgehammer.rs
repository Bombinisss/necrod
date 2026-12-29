use super::{timed_action, Argument, Edit, EditJob, Form, Game, TimedRequest};
use crate::game::Target;
use nec_game::inventory::ItemEdit;
use nec_game::loot::Rng;
use nec_proto::{inventory::ContainerId, item::ItemRecord, PacketType};
use std::collections::HashSet;

impl Game {
    pub(super) fn prepare_sledgehammer(
        &mut self,
        actor: i16,
        request: &TimedRequest,
    ) -> Result<EditJob, &'static str> {
        let arguments = timed_action::arguments(&request.arguments)
            .map_err(|_| "invalid sledgehammer arguments")?;
        let Some(Argument::Object(object)) = Argument::named(&arguments, "item") else {
            return Err("sledgehammer target is missing");
        };
        if Argument::named(&arguments, "cornerCounter").and_then(Argument::number) != Some(-1.0) {
            return Err("unsupported corner demolition");
        }
        let at = (object.x, object.y, i32::from(object.z));
        let durable = self
            .dynamic_object(at, i32::from(object.index))
            .ok_or("missing constructed demolition target")?
            .1
            .id;
        let strength = self.bodies.get(&actor).map_or(5, |body| {
            nec_proto::health::perk_level(body.condition.strength_xp, true)
        });
        let job = EditJob {
            at,
            index: object.index,
            durable,
            edit: Edit::Sledgehammer,
            duration: (300 - 10 * i64::from(strength)) * 20,
        };
        self.sledgehammer_target(actor, &job)?;
        Ok(job)
    }

    fn sledgehammer_target(
        &mut self,
        actor: i16,
        job: &EditJob,
    ) -> Result<(usize, ContainerId, ItemRecord), &'static str> {
        let (x, y, z) = job.at;
        if !self.sledgehammer_enabled() {
            return Err("sledgehammer destruction is disabled");
        }
        if self.dead.contains(&actor)
            || !self.positions.get(&actor).is_some_and(|&(px, py, pz)| {
                pz.floor() == z as f32
                    && (px - (x as f32 + 0.5)).abs() <= 1.6
                    && (py - (y as f32 + 0.5)).abs() <= 1.6
            })
        {
            return Err("sledgehammer target is out of reach");
        }
        if !self.house_interaction_allowed(actor, x, y)
            || (self.sledgehammer_safehouse_only()
                && !self.has_capability(actor, "UseBuildCheat")
                && !self.belongs_to_safehouse_at(actor, x, y))
        {
            return Err("sledgehammer destruction is restricted at this location");
        }
        let (local, _) = self
            .dynamic_object(job.at, i32::from(job.index))
            .filter(|(_, row)| {
                row.id == job.durable
                    && (self
                        .map
                        .as_ref()
                        .is_some_and(|map| map.tiles().is_stair(row.sprite))
                        || matches!(
                            row.form,
                            Form::Thumpable {
                                container: true,
                                frame: false,
                                door: false,
                                ..
                            }
                        ))
            })
            .ok_or("sledgehammer target changed or is unsupported")?;
        let (container, tool) = self
            .owned_sledgehammer(actor)
            .ok_or("a usable owned sledgehammer is required")?;
        Ok((local, container, tool))
    }

    fn owned_sledgehammer(&mut self, actor: i16) -> Option<(ContainerId, ItemRecord)> {
        let primary = self.hands.get(&actor).map(|hands| hands.0);
        let mut containers = vec![ContainerId::PlayerInventory { player: actor }];
        let mut visited = HashSet::new();
        let mut found = None;
        while let Some(container) = containers.pop() {
            for item in self.inventory.items_in(&container).ok()? {
                if item.bag().is_some() && visited.insert(item.id()) {
                    containers.push(ContainerId::InventoryContainer {
                        player: actor,
                        world_item_id: item.id(),
                    });
                }
                if item.condition() != Some(0)
                    && self
                        .inventory
                        .catalog()
                        .info(item.registry_id())
                        .is_some_and(|info| {
                            info.script
                                .tags
                                .iter()
                                .any(|tag| tag == "base:sledgehammer")
                                || info.full_type.rsplit('.').next().is_some_and(|name| {
                                    matches!(name, "Sledgehammer" | "Sledgehammer2")
                                })
                        })
                {
                    if primary == Some(item.id()) {
                        return Some((container, item));
                    }
                    if found.is_none() {
                        found = Some((container.clone(), item));
                    }
                }
            }
        }
        found
    }

    fn destroy_stair_flight(
        &mut self,
        actor: i16,
        (x, y, z): super::At,
        target: &super::Object,
        edits: &[ItemEdit],
    ) -> Result<(), &'static str> {
        let map = self.map.clone().ok_or("missing stair map")?;
        let tiles = map.tiles();
        let (north, offset) = tiles
            .stair_section(target.sprite)
            .ok_or("unknown stair section")?;
        let (dx, dy) = if north { (0, 1) } else { (1, 0) };
        let (x, y) = (x - dx * offset, y - dy * offset);
        let mut squares = Vec::new();
        let mut removed = Vec::new();
        let mut records = Vec::new();
        let mut top = false;
        for i in 0..3 {
            let at = (x + i * dx, y + i * dy, z);
            let mut rows = self.objects_on_site(at);
            let Some(local) = rows.iter().position(|row| {
                tiles.stair_section(row.sprite) == Some((north, i))
                    && row.id == target.id - offset + i
            }) else {
                continue;
            };
            if !self.house_interaction_allowed(actor, at.0, at.1) {
                return Err("protected stair");
            }
            let index = self
                .site(at)
                .ok_or("missing stair square")?
                .dynamic_index(local);
            top |= i == 0;
            rows.remove(local);
            squares.push((at, rows));
            removed.push((at, index));
        }
        let landing = (x - dx, y - dy, z + 1);
        if let Some((index, write)) = top.then(|| self.isolated_stair_landing(landing)).flatten() {
            if !self.house_interaction_allowed(actor, landing.0, landing.1) {
                return Err("protected landing");
            }
            records.push(write);
            removed.push((landing, index));
        }
        let clear = !records.is_empty();
        self.commit_topologies(squares, edits, records)?;
        if clear {
            self.topology.floors.remove(&landing);
            map.clear_built_floor(landing);
        }
        for (at, index) in removed {
            self.tell_topology_removed(at, index);
            for (owner, reply) in self.transactions.object_removed(at, index) {
                self.push(
                    Target::Player(owner as i16),
                    PacketType::ItemTransaction,
                    reply.encode(),
                );
            }
        }
        Ok(())
    }

    pub(super) fn finish_sledgehammer(
        &mut self,
        actor: i16,
        job: EditJob,
    ) -> Result<(), &'static str> {
        let (local, container, mut tool) = self.sledgehammer_target(actor, &job)?;
        let mut rows = self.objects_on_site(job.at);
        let row = rows.remove(local);
        let drops = self.topology_contents(&row)?;
        let mut edits = Vec::new();
        let mut broken = false;
        let mut rng =
            Rng::new(self.now_ms() ^ (job.durable as u64).rotate_left(32) ^ tool.id() as u64);
        if self
            .hands
            .get(&actor)
            .is_some_and(|hands| hands.0 == tool.id())
        {
            let info = self
                .inventory
                .catalog()
                .info(tool.registry_id())
                .ok_or("sledgehammer script is unavailable")?;
            let chance = info.script.condition_lower_chance.saturating_mul(2);
            if rng.below(chance) == 0 {
                if let Some(condition) = tool.condition() {
                    let condition = condition.saturating_sub(1);
                    tool.set_condition(condition)
                        .ok_or("could not update sledgehammer condition")?;
                    broken = condition == 0;
                    edits.push(ItemEdit {
                        container,
                        remove: Some(tool.id()),
                        insert: Some(tool),
                    });
                }
            }
        }
        if self
            .map
            .as_ref()
            .is_some_and(|map| map.tiles().is_stair(row.sprite))
        {
            self.destroy_stair_flight(actor, job.at, &row, &edits)?;
        } else {
            let first_drop =
                self.commit_topology_with_drops(job.at, rows, &drops, edits.clone(), Vec::new())?;
            self.tell_topology_removed(job.at, job.index as usize);
            self.tell_topology_drops(job.at, first_drop, drops);
            for (owner, reply) in self.transactions.object_removed(job.at, job.index as usize) {
                self.push(
                    Target::Player(owner as i16),
                    PacketType::ItemTransaction,
                    reply.encode(),
                );
            }
        }
        self.publish_item_edits(actor, edits);
        if let Some(&(item, _)) = self.hands.get(&actor).filter(|_| broken) {
            let _ = self.complete_unequip(actor, item);
        }
        let (x, y, z) = self.positions[&actor];
        self.inject_world_noise(
            (x.floor() as i32, y.floor() as i32, z.floor() as i32),
            10,
            10,
            actor,
            1,
            true,
            false,
        );
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::game::topology::{At, Object};
    use nec_game::fixtures::store_with_failure_injection;
    use nec_persist::SqliteStore;
    use nec_proto::inventory::{ItemTransaction, TransactionEntry, TransactionState};
    use nec_proto::services::{put_i16, put_i32, put_utf};
    use nec_proto::timed_action::NetTimedAction;
    use std::path::Path;

    fn request(id: u8, actor: i16, at: At, index: i16) -> Vec<u8> {
        let mut wire = vec![id, 1];
        put_i16(&mut wire, actor);
        put_utf(&mut wire, "ISDestroyStuffAction");
        put_utf(&mut wire, "");
        put_i32(&mut wire, 3);
        wire.push(1);
        put_utf(&mut wire, "character");
        wire.push(8);
        put_i16(&mut wire, actor);
        wire.push(0);
        wire.push(1);
        put_utf(&mut wire, "item");
        wire.extend([7, 1]);
        put_i16(&mut wire, index);
        put_i32(&mut wire, at.0);
        put_i32(&mut wire, at.1);
        wire.push(at.2 as u8);
        wire.push(1);
        put_utf(&mut wire, "cornerCounter");
        wire.push(2);
        wire.extend((-1.0_f64).to_be_bytes());
        wire
    }

    #[test]
    fn ordinary_stock_sledgehammer_request_spills_durable_items_and_rejects_stale_jobs() {
        let assets = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
        let data = nec_game::GameData::load(&assets, "Muldraugh, KY").unwrap();
        let save =
            std::env::temp_dir().join(format!("necrod-sledgehammer-{}.db", std::process::id()));
        let open = || {
            let (store, fail) =
                store_with_failure_injection(Box::new(SqliteStore::open(&save).unwrap()));
            let mut game = Game::new(data.inventory(store, 42));
            game.set_world(data.world.clone());
            game.load_topology(Some(&assets)).unwrap();
            (game, fail)
        };
        let (mut game, fail) = open();
        let at = (10_745, 9_412, 0);
        let index = game.site(at).unwrap().sprites.len() as i16;
        let sprite = game.site(at).unwrap().sprites[0];
        let row = |id| Object {
            id,
            name: "WoodenCrate".into(),
            sprite,
            health: 90,
            max_health: 90,
            form: Form::Thumpable {
                materials: Default::default(),
                north: false,
                frame: false,
                door: false,
                open: false,
                open_sprite: None,
                lock_key: -1,
                lock_code: 0,
                padlocked: false,
                entity_build: None, finish: None,
                container: true,
            },
        };
        game.commit_topology(at, vec![row(1), row(2)], &[], Vec::new())
            .unwrap();
        game.prepare_character(1, "Xander", 0, &[], &[], &[])
            .unwrap();
        let within = (at.0 as f32 + 2.0, at.1 as f32 + 2.0, 0.0);
        game.positions.insert(1, within); // 1.5 per axis, outside the normal circular build range.
        game.positions
            .insert(2, (at.0 as f32 - 2.0, at.1 as f32, 0.0));
        let source = ContainerId::ObjectContainer {
            x: at.0,
            y: at.1,
            z: 0,
            index,
            container_index: 0,
        };
        let bag = ContainerId::PlayerInventory { player: 1 };
        let floor = ContainerId::Floor {
            x: at.0,
            y: at.1,
            z: 0,
            squares: Vec::new(),
        };
        let make = |name, id| {
            let registry = game.inventory.catalog().lookup(name).unwrap();
            game.inventory.build_item(registry, id).unwrap()
        };
        let tool = make("Base.Sledgehammer", 4_111_000);
        let first = make("Base.Plank", 4_111_001);
        let second = make("Base.Saw", 4_111_002);
        let existing = make("Base.Nails", 4_111_003);
        for item in [&first, &second] {
            game.inventory.insert_item(&source, item.clone()).unwrap();
        }
        game.inventory
            .insert_item(&floor, existing.clone())
            .unwrap();
        let peer = "127.0.0.1:42001".parse().unwrap();
        let send = |game: &mut Game, id, target_index| {
            game.on_net_timed_action(peer, 1, &request(id, 0, at, target_index));
            NetTimedAction::decode(&game.outbox.last().unwrap().payload).unwrap()
        };
        game.slots.insert(1, 0);
        assert_eq!(send(&mut game, 1, index).state, TransactionState::Reject);
        let mut broken = tool.clone();
        broken.set_condition(0).unwrap();
        game.inventory.insert_item(&bag, broken).unwrap();
        assert_eq!(send(&mut game, 1, index).state, TransactionState::Reject);
        game.inventory.remove_item(&bag, tool.id()).unwrap();
        game.inventory.insert_item(&bag, tool.clone()).unwrap();
        game.hands.insert(1, (tool.id(), tool.id()));
        game.positions.insert(1, (within.0, within.1, 1.0));
        assert_eq!(send(&mut game, 1, index).state, TransactionState::Reject);
        game.positions.insert(1, (within.0 + 0.2, within.1, 0.0));
        assert_eq!(send(&mut game, 1, index).state, TransactionState::Reject);
        game.positions.insert(1, within);
        assert_eq!(send(&mut game, 1, 0).state, TransactionState::Reject);
        let mut debug = Vec::new();
        for value in [at.0, at.1] {
            put_i32(&mut debug, value)
        }
        debug.push(0);
        put_i16(&mut debug, index);
        game.on_thumpable_packet(1, PacketType::SledgehammerDestroy, &debug);
        assert_eq!(game.objects_on_site(at).len(), 2);
        game.setup_m7_options("SledgehammerOnlyInSafehouse=true", None, None)
            .unwrap();
        assert!(game
            .public_options()
            .contains(&("SledgehammerOnlyInSafehouse", "true")));
        assert_eq!(send(&mut game, 1, index).state, TransactionState::Reject);
        let login = nec_proto::Login {
            username: "Xander".into(),
            password: crate::game::services::FIXTURE_VERIFIER.into(),
            client_version: "42.23.0".into(),
            auth_type: 1,
        };
        game.login_account(1, std::net::Ipv4Addr::LOCALHOST.into(), &login)
            .unwrap();
        let set_house = |game: &mut Game, members: &str| {
            let state = format!(
                r#"{{"factions":{{}},"houses":{{"220":{{"roster":{{"title":"Home","owner":"Alice","members":{members}}},"rect":{{"x":{},"y":{},"w":1,"h":1}},"hit_points":0,"created":900,"visited":900,"respawn":{{}}}}}},"zones":{{}}}}"#,
                at.0, at.1
            );
            game.inventory
                .store_mut()
                .set_meta("m7:groups:v1", state.as_bytes())
                .unwrap();
            game.load_services().unwrap();
        };
        set_house(&mut game, "{}");
        assert_eq!(send(&mut game, 2, index).state, TransactionState::Reject);
        game.setup_m7_options("", None, None).unwrap();
        assert_eq!(send(&mut game, 2, index).state, TransactionState::Reject);
        game.setup_m7_options("SledgehammerOnlyInSafehouse=true", None, None)
            .unwrap();
        set_house(&mut game, r#"{"xander":"Xander"}"#);
        assert_eq!(send(&mut game, 2, index).state, TransactionState::Accept);
        game.on_net_timed_action(peer, 1, &NetTimedAction::reject(2, 0).encode());
        game.inventory
            .store_mut()
            .set_meta("m7:groups:v1", br#"{"factions":{},"houses":{},"zones":{}}"#)
            .unwrap();
        game.load_services().unwrap();
        game.console_command("setrole Xander admin");
        assert!(game.has_capability(1, "UseBuildCheat"));
        assert_eq!(send(&mut game, 2, index).state, TransactionState::Accept);
        game.on_net_timed_action(peer, 1, &NetTimedAction::reject(2, 0).encode());
        game.console_command("setrole Xander user");
        game.setup_m7_options("", None, None).unwrap();
        let accepted = send(&mut game, 1, index);
        assert_eq!(accepted.state, TransactionState::Accept);
        assert_eq!(accepted.duration, Some(5_000));
        game.setup_m7_options("AllowDestructionBySledgehammer=false", None, None)
            .unwrap();
        assert_eq!(
            send(&mut game, 2, index + 1).state,
            TransactionState::Reject
        );
        game.skew_ms = 10_000;
        game.tick();
        assert_eq!(game.objects_on_site(at).len(), 2);
        assert_eq!(
            game.inventory.items_in(&source).unwrap(),
            [first.clone(), second.clone()]
        );
        game.setup_m7_options("", None, None).unwrap();
        assert_eq!(
            send(&mut game, 1, index + 1).state,
            TransactionState::Accept
        );
        game.commit_topology(at, vec![row(1), row(3)], &[], Vec::new())
            .unwrap();
        game.skew_ms = 20_000;
        game.tick();
        assert_eq!(game.objects_on_site(at)[1].id, 3);
        assert_eq!(send(&mut game, 1, index).state, TransactionState::Accept);
        game.on_net_timed_action(peer, 1, &NetTimedAction::reject(1, 0).encode());
        game.skew_ms = 30_000;
        game.tick();
        assert_eq!(game.objects_on_site(at).len(), 2);
        let rejected_write = NetTimedAction::decode(&request(1, 0, at, index))
            .unwrap()
            .request
            .unwrap();
        let job = game.prepare_build_edit(1, &rejected_write).unwrap();
        game.outbox.clear();
        fail();
        assert_eq!(
            game.finish_build_edit(1, job),
            Err("square/item commit failed")
        );
        assert!(game.outbox.is_empty());
        assert_eq!(game.objects_on_site(at).len(), 2);
        assert_eq!(game.inventory.items_in(&bag).unwrap(), [tool.clone()]);
        assert_eq!(game.inventory.items_in(&floor).unwrap(), [existing.clone()]);
        assert_eq!(send(&mut game, 1, index).state, TransactionState::Accept);
        let pending = ItemTransaction {
            id: 23,
            state: TransactionState::Request,
            player: 1,
            extra: None,
            direction: None,
            duration: None,
            offset: None,
            entries: vec![TransactionEntry {
                item_id: first.id(),
                source: source.clone(),
                destination: bag.clone(),
            }],
        };
        assert_eq!(
            game.transactions
                .request(&mut game.inventory, 1, 100_000, pending)
                .state,
            TransactionState::Accept
        );
        game.outbox.clear();
        game.skew_ms = 40_000;
        game.tick();
        assert_eq!(game.transactions.pending(), 0);
        assert_eq!(game.objects_on_site(at)[0].id, 3);
        assert_eq!(
            game.inventory.items_in(&floor).unwrap(),
            [existing.clone(), first.clone(), second.clone()]
        );
        for observer in [1, 2] {
            let output: Vec<_> = game
                .outbox
                .iter()
                .filter(|event| {
                    event.target == Target::Player(observer)
                        && matches!(
                            event.kind,
                            PacketType::RemoveItemFromSquare | PacketType::AddItemToMap
                        )
                })
                .collect();
            assert_eq!(output.len(), 3);
            assert_eq!(output[0].kind, PacketType::RemoveItemFromSquare);
            for (offset, (packet, item)) in output[1..].iter().zip([&first, &second]).enumerate() {
                let add = nec_proto::world_item::AddItemToMap::decode(&packet.payload).unwrap();
                assert_eq!(add.object_index, i32::from(index) + 2 + offset as i32);
                assert_eq!(&add.object.item, item);
            }
        }
        assert!(game
            .outbox
            .iter()
            .any(|event| event.kind == PacketType::NetTimedAction
                && NetTimedAction::decode(&event.payload).unwrap().state
                    == TransactionState::Done));
        assert!(game
            .outbox
            .iter()
            .any(|event| event.kind == PacketType::ItemTransaction
                && ItemTransaction::decode(&event.payload).unwrap().state
                    == TransactionState::Reject));
        drop(game);
        let (mut reopened, _) = open();
        assert_eq!(reopened.objects_on_site(at)[0].id, 3);
        assert_eq!(
            reopened.inventory.items_in(&floor).unwrap(),
            [existing, first, second]
        );
        drop(reopened);
        std::fs::remove_file(save).unwrap();
    }
}
