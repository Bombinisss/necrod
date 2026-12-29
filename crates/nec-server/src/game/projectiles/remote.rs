use super::{projectile_corpse_prefix, EffectRecipient, Game};
use nec_persist::{Key, StoreWrite};
use nec_proto::{inventory::ContainerId, table::Command, world_item::PlacedTrap};
use serde::{Deserialize, Serialize};
use std::{
    cmp::Reverse,
    collections::{HashSet, VecDeque},
};

#[derive(Default, Deserialize, Serialize)]
pub(super) struct RemoteTrapQueue {
    last_order: u64,
    pending: VecDeque<RemoteActivation>,
}

#[derive(Deserialize, Serialize)]
struct RemoteActivation {
    item: i32,
    placement: i32,
    cycle: u64,
    order: u64,
    recipients: Vec<EffectRecipient>,
}

const REMOTE_QUEUE: &str = "projectile:remote-queue";

fn queue_key() -> Key {
    Key::Meta(REMOTE_QUEUE.into())
}

fn detonated_key(item: i32) -> Key {
    Key::Meta(format!("throw:trap-detonated:{item}"))
}

fn completed_key(item: i32) -> Key {
    Key::Meta(format!("throw:trap-effects:{item}"))
}

impl Game {
    pub(in crate::game) fn on_remote_trap_command(&mut self, actor: i16, command: &Command) {
        if command.verb != "triggerRemote" {
            return;
        }
        let Some(id) = command.integer("id").filter(|id| *id >= 0) else {
            return;
        };
        let Some(range) = command.integer("range").filter(|range| *range > 0) else {
            return;
        };
        if !self.has_remote_controller(actor, id, range) {
            return;
        }
        let Some(&(x, y, z)) = self.positions.get(&actor) else {
            return;
        };
        let origin = (x.floor() as i32, y.floor() as i32, z.floor() as i32);
        let result = self
            .admit_remote_traps(origin, id, range)
            .and_then(|mut queue| self.execute_remote_traps(&mut queue));
        if let Err(error) = result {
            eprintln!("remote trap command pending: {error}");
        }
    }

    fn has_remote_controller(&mut self, actor: i16, id: i32, range: i32) -> bool {
        let Ok(mut items) = self
            .inventory
            .items_in(&ContainerId::PlayerInventory { player: actor })
        else {
            return false;
        };
        while let Some(item) = items.pop() {
            let Some(info) = self.inventory.catalog().info(item.registry_id()) else {
                continue;
            };
            if info.script.remote_controller
                && item.remote_control_id() == Some(id)
                && item.remote_range() == Some(range)
            {
                return true;
            }
            if info.script.kind == "container" {
                if let Some(bag) = item.bag() {
                    items.extend(bag.contents.items);
                }
            }
        }
        false
    }

    fn load_remote_trap_queue(&self) -> Result<RemoteTrapQueue, &'static str> {
        let Some(bytes) = self
            .inventory
            .store()
            .try_meta(REMOTE_QUEUE)
            .map_err(|_| "cannot read remote trap queue")?
        else {
            return Ok(RemoteTrapQueue::default());
        };
        serde_json::from_slice(&bytes).map_err(|_| "invalid remote trap queue")
    }

    fn save_remote_trap_queue(&mut self, queue: &RemoteTrapQueue) -> Result<(), &'static str> {
        let bytes = serde_json::to_vec(queue).map_err(|_| "invalid remote trap queue")?;
        self.inventory
            .store_mut()
            .commit(&[StoreWrite::put(queue_key(), bytes)])
            .map_err(|_| "remote trap queue commit failed")
    }

    fn admit_remote_traps(
        &mut self,
        origin: (i32, i32, i32),
        pairing: i32,
        range: i32,
    ) -> Result<RemoteTrapQueue, &'static str> {
        let mut queue = self.load_remote_trap_queue()?;
        let Some(ledger) = self.projectile_flights.as_ref() else {
            return Ok(queue);
        };
        let original_len = queue.pending.len();
        queue.pending.retain(|target| {
            self.projectile_trap_placement(target.item)
                .is_ok_and(|(_, object)| object == target.placement)
        });
        let pending_placements: HashSet<_> = queue
            .pending
            .iter()
            .map(|target| target.placement)
            .collect();
        let mut selected = Vec::new();
        for flight in ledger.pending() {
            if flight.item.remote_control_id() != Some(pairing) {
                continue;
            }
            let item = flight.item.id();
            let Ok((at, placement)) = self.projectile_trap_placement(item) else {
                continue;
            };
            if !nec_game::thrown::remote_trap_in_range(origin, at, range)
                || pending_placements.contains(&placement)
            {
                continue;
            }
            let Some((index, trap)) = self.remote_placed_trap(at, placement, item) else {
                continue;
            };
            if trap.remote_control_id != pairing {
                continue;
            }
            let Some((weapon, _)) = self.projectile_weapon(flight) else {
                continue;
            };
            let cycle = if self.inventory.store().get(&detonated_key(item)).is_some() {
                if (!weapon.reusable && trap.explosion_duration <= 0)
                    || self.inventory.store().get(&completed_key(item)).is_none()
                {
                    continue;
                }
                self.projectile_cycle(item)?
                    .checked_add(1)
                    .ok_or("trap cycle exhausted")?
            } else {
                0
            };
            // Stock traverses floors, rows and columns, then visits the square's objects backward.
            selected.push(((at.2, at.1, at.0, Reverse(index)), item, placement, cycle));
        }
        if !selected.is_empty() || queue.pending.len() != original_len {
            selected.sort_unstable_by_key(|(order, ..)| *order);
            let recipients = self.negotiated_effect_recipients();
            for (_, item, placement, cycle) in selected {
                queue.last_order = queue
                    .last_order
                    .checked_add(1)
                    .ok_or("remote trap sequence exhausted")?;
                queue.pending.push_back(RemoteActivation {
                    item,
                    placement,
                    cycle,
                    order: queue.last_order,
                    recipients: recipients.clone(),
                });
            }
            self.save_remote_trap_queue(&queue)?;
        }
        Ok(queue)
    }

    fn remote_placed_trap(
        &self,
        at: (i32, i32, i32),
        placement: i32,
        item: i32,
    ) -> Option<(usize, PlacedTrap)> {
        let site = self.site(at)?;
        let (local, row) = self
            .object_rows(at)
            .iter()
            .enumerate()
            .find(|(_, row)| row.id == placement)?;
        let index = site.sprites.len() + local;
        let body = row.body(None);
        if body.class_id() != 19 {
            return None;
        }
        let trap =
            PlacedTrap::decode(&body.to_remote(row.sprite, at, i32::try_from(index).ok()?)).ok()?;
        (trap.item.as_ref()?.id() == item).then_some((index, trap))
    }

    fn execute_remote_traps(&mut self, queue: &mut RemoteTrapQueue) -> Result<(), &'static str> {
        while let Some(target) = queue.pending.front() {
            self.execute_remote_trap(target)?;
            let finished = queue.pending.pop_front().expect("remote trap queue head");
            if let Err(error) = self.save_remote_trap_queue(queue) {
                queue.pending.push_front(finished);
                return Err(error);
            }
        }
        Ok(())
    }

    fn execute_remote_trap(&mut self, target: &RemoteActivation) -> Result<(), &'static str> {
        let item = target.item;
        let Some(flight) = self
            .projectile_flights
            .as_ref()
            .and_then(|ledger| ledger.get(item))
            .cloned()
        else {
            return Ok(());
        };
        let Ok((at, placement)) = self.projectile_trap_placement(item) else {
            return Ok(());
        };
        if target.placement != placement {
            return Ok(());
        }
        let (_, trap) = self
            .remote_placed_trap(at, placement, item)
            .ok_or("queued trap unavailable")?;
        let (weapon, _) = self
            .projectile_weapon(&flight)
            .ok_or("queued trap weapon missing")?;
        let cycle = self.projectile_cycle(item)?;
        let committed = self.inventory.store().get(&detonated_key(item)).is_some();
        if !committed || cycle != target.cycle {
            let expected = if committed {
                cycle.checked_add(1)
            } else {
                Some(0)
            };
            if expected != Some(target.cycle) {
                return Ok(());
            }
            self.stage_trap_activation(
                &flight,
                &weapon,
                trap.timer,
                committed,
                Some((target.order, &target.recipients)),
            )?;
            if self.projectile_cycle(item)? != target.cycle
                || self.inventory.store().get(&detonated_key(item)).is_none()
            {
                return Ok(());
            }
        }
        self.apply_placed_trap_effects(&flight, &weapon, Some((placement, target.cycle)))?;
        if !self.pending_player_deaths.is_empty() || !self.pending_zombie_deaths.is_empty() {
            return Err("remote trap corpse save pending");
        }
        let pending_corpses = self
            .inventory
            .store()
            .meta_entries(&projectile_corpse_prefix(item, placement, target.cycle))
            .map_err(|_| "cannot read remote trap victim remains")?;
        if !pending_corpses.is_empty() {
            return Err("remote trap victim corpse save pending");
        }
        if weapon.reusable || trap.explosion_duration > 0 {
            // Stock advances retained traps in its object update, after the command.
            return Ok(());
        }
        self.cleanup_timed_trap(&flight)
    }

    pub(super) fn retry_remote_traps(&mut self) -> Option<RemoteTrapQueue> {
        let mut queue = match self.load_remote_trap_queue() {
            Ok(queue) => queue,
            Err(error) => {
                eprintln!("remote trap queue pending: {error}");
                return None;
            }
        };
        if let Err(error) = self.execute_remote_traps(&mut queue) {
            eprintln!("remote trap activation pending: {error}");
        }
        Some(queue)
    }

    pub(super) fn remote_queued_cycle(&self, queue: &RemoteTrapQueue, item: i32) -> Option<u64> {
        let target = queue.pending.iter().find(|target| target.item == item)?;
        let (_, placement) = self.projectile_trap_placement(item).ok()?;
        (target.placement == placement).then_some(target.cycle)
    }

    pub(super) fn remote_activation_in_progress(
        &self,
        item: i32,
        placement: i32,
    ) -> Result<bool, &'static str> {
        let queue = self.load_remote_trap_queue()?;
        let Some(head) = queue.pending.front() else {
            return Ok(false);
        };
        Ok(head.item == item
            && head.placement == placement
            && self.projectile_cycle(item)? == head.cycle)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::game::Target;
    use nec_game::thrown::{Collision, FlightLedger, FlightRecord, Projectile};
    use nec_proto::{inventory::decode_remove_item_from_square, PacketType};

    const ACTOR: i16 = 1;
    const ORIGIN: (i32, i32, i32) = (10760, 9419, 0);
    const PAIRING: i32 = 42;

    fn join(game: &mut Game, id: i16, name: &str, position: (f32, f32, f32)) {
        let desc = nec_proto::default_survivor_desc(name, "");
        game.prepare_character(id, name, 0, &[], &desc, &[])
            .unwrap();
        game.player_ready(id, position);
        game.effect_delivery.ready.insert(id);
    }

    fn give_controller(game: &mut Game) {
        let registry = game
            .inventory
            .catalog()
            .lookup("Base.RemoteCraftedV1")
            .unwrap();
        let item = game
            .inventory
            .build_item(registry, 900)
            .unwrap()
            .with_remote_control_id(PAIRING)
            .unwrap();
        game.inventory
            .insert_item(&ContainerId::PlayerInventory { player: ACTOR }, item)
            .unwrap();
    }

    fn place(game: &mut Game, id: i32, kind: &str, at: (i32, i32, i32)) -> (i32, i16) {
        let registry = game.inventory.catalog().lookup(kind).unwrap();
        let item = game
            .inventory
            .build_item(registry, id)
            .unwrap()
            .with_remote_control_id(PAIRING)
            .unwrap();
        let flight = FlightRecord {
            owner: "thrower".into(),
            slot: 0,
            item,
            projectile: Projectile {
                position: [at.0 as f32 + 0.5, at.1 as f32 + 0.5, at.2 as f32],
                velocity: [0.0; 3],
            },
            ticks: 1,
            impact: Some(Collision::Ground),
        };
        let (weapon, _) = game.projectile_weapon(&flight).unwrap();
        game.inventory
            .store_mut()
            .commit(&[StoreWrite::put(flight.key(), flight.encode())])
            .unwrap();
        game.place_projectile_trap(&flight, &weapon).unwrap();
        let (_, object) = game.projectile_trap_placement(id).unwrap();
        let (index, _) = game.remote_placed_trap(at, object, id).unwrap();
        (object, i16::try_from(index).unwrap())
    }

    fn trigger(game: &mut Game) {
        trigger_as(game, ACTOR);
    }

    fn trigger_as(game: &mut Game, actor: i16) {
        use nec_proto::table::Value;
        let command = Command {
            slot: 0,
            module: "object".into(),
            verb: "triggerRemote".into(),
            args: vec![
                (Value::Text("id".into()), Value::Number(f64::from(PAIRING))),
                (Value::Text("range".into()), Value::Number(7.0)),
            ],
        };
        let mut payload = vec![command.slot];
        payload.extend(command.encode_server());
        game.on_client_command(actor, &payload);
    }

    #[test]
    fn sound_event_follows_inventory_handoff_and_return() {
        use nec_game::inventory::Move;

        let media = nec_game::find_media_dir().unwrap();
        let data = nec_game::GameData::load(&media, "Muldraugh, KY").unwrap();
        let mut game = Game::new(data.inventory(Box::new(nec_persist::MemoryStore::new()), 29));
        game.set_world(data.world.clone());
        game.load_topology(Some(&media)).unwrap();
        game.world_age = 12.5;
        join(&mut game, ACTOR, "original", (10760.5, 9419.5, 0.0));
        join(&mut game, 2, "second", (10760.5, 9419.5, 0.0));
        give_controller(&mut game);
        place(&mut game, 101, "Base.NoiseTrapRemote", (10756, 9413, 0));
        game.projectile_flights = Some(FlightLedger::load(game.inventory.store()).unwrap());

        let inventory = |player| ContainerId::PlayerInventory { player };
        let floor = ContainerId::Floor { x: 10760, y: 9419, z: 0, squares: vec![] };
        let transfer = |game: &mut Game, source, destination| {
            let entry = Move { item_id: 900, source, destination, offset: None };
            game.inventory.apply(&[entry], &[], true).unwrap();
        };
        for (from, to, cycle) in [(ACTOR, 2, 0), (2, ACTOR, 1)] {
            transfer(&mut game, inventory(from), floor.clone());
            trigger_as(&mut game, from);
            trigger_as(&mut game, to);
            if cycle == 0 {
                assert!(game.inventory.store().get(&completed_key(101)).is_none());
            } else {
                assert_eq!(game.projectile_cycle(101).unwrap(), cycle - 1);
            }
            transfer(&mut game, floor.clone(), inventory(to));
            trigger_as(&mut game, from);
            trigger_as(&mut game, to);
            assert!(game.inventory.store().get(&completed_key(101)).is_some());
            assert_eq!(game.projectile_cycle(101).unwrap(), cycle);
            assert!(game.inventory.items_in(&inventory(from)).unwrap().iter().all(|i| i.id() != 900));
            assert_eq!(game.inventory.items_in(&inventory(to)).unwrap().iter().filter(|i| i.id() == 900).count(), 1);
        }
    }

    #[test]
    fn linked_remote_removals_and_offers_follow_square_and_reverse_object_order() {
        let media = nec_game::find_media_dir().unwrap();
        let data = nec_game::GameData::load(&media, "Muldraugh, KY").unwrap();
        let mut game = Game::new(data.inventory(Box::new(nec_persist::MemoryStore::new()), 29));
        game.set_world(data.world.clone());
        game.load_topology(Some(&media)).unwrap();
        game.world_age = 12.5;
        join(&mut game, ACTOR, "carrier", (10760.5, 9419.5, 0.0));
        give_controller(&mut game);
        let (late_y, late_y_index) = place(&mut game, 10, "Base.PipeBombRemote", (10755, 9414, 0));
        let (late_x, _) = place(&mut game, 20, "Base.SmokeBombRemote", (10756, 9413, 0));
        let (bottom, bottom_index) = place(&mut game, 30, "Base.PipeBombRemote", (10755, 9413, 0));
        let (noise, _) = place(&mut game, 40, "Base.NoiseTrapRemote", (10755, 9413, 0));
        let (top, top_index) = place(&mut game, 50, "Base.PipeBombRemote", (10755, 9413, 0));
        game.projectile_flights = Some(FlightLedger::load(game.inventory.store()).unwrap());
        let mut zombie = nec_proto::zombie::ZombiePacket::new(77, 10755.5, 9413.5);
        zombie.health = 1;
        game.zombies.insert(zombie);
        game.outbox.clear();

        trigger(&mut game);
        assert!(game.pending_zombie_deaths.is_empty());
        assert!(game.zombies.health(77).is_none());
        assert_eq!(game.inventory.corpses_on(10755, 9413, 0), 1);
        let first_death = game
            .outbox
            .iter()
            .position(|out| out.kind == PacketType::ZombieDeath)
            .unwrap();
        let first_removal = game
            .outbox
            .iter()
            .position(|out| out.kind == PacketType::RemoveItemFromSquare)
            .unwrap();
        assert!(first_death < first_removal);
        let removals: Vec<_> = game
            .outbox
            .iter()
            .filter(|out| {
                out.kind == PacketType::RemoveItemFromSquare
                    && matches!(out.target, Target::Player(ACTOR))
            })
            .map(|out| decode_remove_item_from_square(&out.payload).unwrap())
            .collect();
        assert_eq!(
            removals,
            [
                (10755, 9413, 0, top_index),
                (10755, 9413, 0, bottom_index),
                (10755, 9414, 0, late_y_index)
            ]
        );
        assert!(game.load_remote_trap_queue().unwrap().pending.is_empty());

        let entries = game
            .inventory
            .store()
            .meta_entries("effect:pending:")
            .unwrap();
        let wall = entries
            .iter()
            .map(|(_, bytes)| {
                serde_json::from_slice::<serde_json::Value>(bytes).unwrap()["created"]
                    .as_u64()
                    .unwrap()
            })
            .max()
            .unwrap();
        game.outbox.clear();
        game.deliver_effects_at(wall).unwrap();
        let offers: Vec<_> = game
            .outbox
            .iter()
            .map(|out| {
                assert!(matches!(out.target, Target::Player(ACTOR)));
                let mut wire = vec![0];
                wire.extend(&out.payload);
                let command = Command::decode(&wire).unwrap();
                command.text("event").unwrap().to_owned()
            })
            .collect();
        let expected = [top, noise, bottom, late_x, late_y]
            .map(|object| super::super::placed_trap_event(object, 0));
        assert_eq!(offers, expected);
    }

    #[test]
    fn remote_queue_recovers_committed_head_before_planning_tail() {
        check_remote_queue_recovery("sqlite", nec_persist::SqliteStore::open);
    }

    #[test]
    fn remote_queue_recovers_after_server_flush_and_reopen() {
        check_remote_queue_recovery("server", nec_persist::SqliteStore::open_server);
    }

    fn check_remote_queue_recovery(
        name: &str,
        open_store: fn(&std::path::Path) -> std::io::Result<nec_persist::SqliteStore>,
    ) {
        let media = nec_game::find_media_dir().unwrap();
        let data = nec_game::GameData::load(&media, "Muldraugh, KY").unwrap();
        let db = std::env::temp_dir().join(format!(
            "necrod-remote-queue-{name}-{}.sqlite", std::process::id(),
        ));
        let open = || {
            let sqlite = open_store(&db).unwrap();
            let (store, fail) = nec_game::fixtures::store_with_failure_injection(Box::new(sqlite));
            let mut game = Game::new(data.inventory(store, 29));
            game.set_world(data.world.clone());
            game.load_topology(Some(&media)).unwrap();
            (game, fail)
        };
        let (mut game, fail_next) = open();
        let actor_position = (10760.5, 9419.5, 0.0);
        join(&mut game, ACTOR, "carrier", actor_position);
        join(&mut game, 2, "thrower", (10755.5, 9413.5, 0.0));
        give_controller(&mut game);
        game.effect_epoch().unwrap();
        let (first, _) = place(&mut game, 200, "Base.PipeBombRemote", (10755, 9413, 0));
        let (second, _) = place(&mut game, 100, "Base.PipeBombRemote", (10756, 9413, 0));
        let (old_noise, _) = place(&mut game, 300, "Base.NoiseTrapRemote", (10760, 9418, 0));
        game.projectile_flights = Some(FlightLedger::load(game.inventory.store()).unwrap());
        let mut queue = game.admit_remote_traps(ORIGIN, PAIRING, 7).unwrap();
        let staged_items = |queue: &RemoteTrapQueue| {
            queue
                .pending
                .iter()
                .map(|target| target.item)
                .collect::<Vec<_>>()
        };
        assert_eq!(staged_items(&queue), [200, 100, 300]);
        fail_next();
        assert!(game.execute_remote_traps(&mut queue).is_err());
        let victims_key = |item| Key::Meta(format!("throw:victims:{item}"));
        let plan_key = |item| Key::Meta(format!("throw:plan:{item}"));
        assert!(game.inventory.store().get(&victims_key(200)).is_none());
        assert!(game.inventory.store().get(&victims_key(100)).is_none());
        assert!(game
            .inventory
            .store()
            .meta_entries("effect:pending:")
            .unwrap()
            .is_empty());
        assert_eq!(
            staged_items(&game.load_remote_trap_queue().unwrap()),
            [200, 100, 300]
        );

        // Simulate process loss immediately after the head's activation transaction.
        let flight = game
            .projectile_flights
            .as_ref()
            .unwrap()
            .get(200)
            .unwrap()
            .clone();
        let (weapon, _) = game.projectile_weapon(&flight).unwrap();
        let target = queue.pending.front().unwrap();
        game.stage_trap_activation(
            &flight,
            &weapon,
            0,
            false,
            Some((target.order, &target.recipients)),
        )
        .unwrap();
        let victims = game.inventory.store().get(&victims_key(200)).unwrap();
        let plan = game.inventory.store().get(&plan_key(200)).unwrap();
        assert_eq!(
            serde_json::from_slice::<Vec<EffectRecipient>>(&victims).unwrap(),
            [("thrower".into(), 0)]
        );
        game.inventory.store_mut().flush().unwrap();
        drop(game);

        let (mut game, fail_next) = open();
        game.resume_profile(ACTOR, "carrier", 0).unwrap();
        game.player_ready(ACTOR, actor_position);
        game.effect_delivery.ready.insert(ACTOR);
        join(&mut game, 3, "late", actor_position);
        game.tick_projectiles(100);
        trigger(&mut game);
        let queued = game.load_remote_trap_queue().unwrap();
        assert_eq!(staged_items(&queued), [200, 100, 300]);
        assert_eq!(queued.last_order, 3);
        assert_eq!(game.inventory.store().get(&victims_key(200)), Some(victims));
        assert_eq!(game.inventory.store().get(&plan_key(200)), Some(plan));
        assert!(game.inventory.store().get(&victims_key(100)).is_none());

        // A never-started queued target can be picked up. Its original command
        // must not apply to the replacement even at the same square.
        game.pickup_projectile_trap(ACTOR, 300).unwrap();
        game.inventory
            .remove_item(&ContainerId::PlayerInventory { player: ACTOR }, 300)
            .unwrap();
        let (new_noise, _) = place(&mut game, 300, "Base.NoiseTrapRemote", (10760, 9418, 0));
        assert_ne!(old_noise, new_noise);
        game.projectile_flights = Some(FlightLedger::load(game.inventory.store()).unwrap());

        game.resume_profile(4, "thrower", 0).unwrap();
        game.player_ready(4, (10765.5, 9413.5, 0.0));
        let before = game.bodies[&4].condition.body.clone();
        let mut queue = game.load_remote_trap_queue().unwrap();
        game.execute_remote_trap(queue.pending.front().unwrap())
            .unwrap();
        assert!(game.projectile_trap_placement(200).is_err());
        let after = game.bodies[&4].condition.body.clone();
        assert_ne!(
            before, after,
            "the committed head still hits the returning victim outside its radius"
        );
        fail_next();
        assert!(
            game.execute_remote_traps(&mut queue).is_err(),
            "the head is retired but its cursor did not commit"
        );
        assert!(game.inventory.store().get(&victims_key(100)).is_none());
        game.tick_projectiles(200);
        assert!(game.load_remote_trap_queue().unwrap().pending.is_empty());
        assert!(game.projectile_trap_placement(100).is_err());
        assert_eq!(game.projectile_trap_placement(300).unwrap().1, new_noise);
        assert!(game.inventory.store().get(&detonated_key(300)).is_none());
        assert_eq!(game.bodies[&4].condition.body, after);

        let entries = game
            .inventory
            .store()
            .meta_entries("effect:pending:")
            .unwrap();
        let recipients_of = |object| {
            let event = super::super::placed_trap_event(object, 0);
            entries
                .iter()
                .filter_map(|(_, bytes)| {
                    let saved: serde_json::Value = serde_json::from_slice(bytes).unwrap();
                    (saved["event"] == event).then(|| saved["owner"].as_str().unwrap().to_owned())
                })
                .collect::<HashSet<_>>()
        };
        assert_eq!(
            recipients_of(first),
            ["carrier".into(), "thrower".into()].into()
        );
        assert_eq!(recipients_of(second), recipients_of(first));
        assert!(recipients_of(old_noise).is_empty() && recipients_of(new_noise).is_empty());
        let wall = entries.iter().map(|(_, bytes)| {
            serde_json::from_slice::<serde_json::Value>(bytes).unwrap()["created"].as_u64().unwrap()
        }).max().unwrap();
        let epoch = game.effect_epoch().unwrap();
        game.inventory.store_mut().flush().unwrap();
        drop(game);

        // Reconnect both original recipients with new IDs. Reordered ACKs
        // from different clients must retire only the corresponding offers.
        use nec_proto::table::Value;
        let command = |verb: &str, event: &str| Command {
            slot: 0,
            module: "NecrodEffects".into(),
            verb: verb.into(),
            args: vec![
                (Value::Text("epoch".into()), Value::Text(epoch.clone())),
                (Value::Text("event".into()), Value::Text(event.into())),
            ],
        };
        let resume = |game: &mut Game, id, name| {
            game.resume_profile(id, name, 0).unwrap();
            game.player_ready(id, actor_position);
            game.on_effect_command(id, &command("RequestV1", ""));
            game.on_effect_command(id, &command("ReadyV1", ""));
        };
        let offers = |game: &mut Game, time| {
            game.outbox.clear();
            game.deliver_effects_at(time).unwrap();
            let mut events = Vec::new();
            for out in &game.outbox {
                let Target::Player(id) = out.target else { panic!("unexpected audience") };
                let mut wire = vec![0];
                wire.extend(&out.payload);
                let offer = Command::decode(&wire).unwrap();
                assert_eq!(offer.verb, "PlacedV1");
                events.push((id, offer.text("event").unwrap().to_owned()));
            }
            events.sort_by_key(|(id, _)| *id); // Preserve each recipient's wire order.
            events
        };
        let [a, b] = [first, second].map(|object| super::super::placed_trap_event(object, 0));
        let (mut game, fail_next) = open();
        resume(&mut game, 5, "carrier");
        resume(&mut game, 6, "thrower");
        join(&mut game, 7, "newcomer", actor_position);
        assert_eq!(offers(&mut game, wall), [
            (5, a.clone()), (5, b.clone()), (6, a.clone()), (6, b.clone()),
        ]);
        game.on_effect_command(5, &command("AckV1", &b));
        game.on_effect_command(6, &command("AckV1", &a));
        fail_next();
        game.on_effect_command(5, &command("AckV1", &a));
        assert_eq!(offers(&mut game, wall + 250), [(5, a.clone()), (6, b.clone())]);
        game.inventory.store_mut().flush().unwrap();
        drop(game);

        let (mut game, _) = open();
        resume(&mut game, 8, "thrower");
        resume(&mut game, 9, "carrier");
        assert_eq!(offers(&mut game, wall + 500), [(8, b.clone()), (9, a.clone())]);
        game.on_effect_command(8, &command("AckV1", &b));
        game.on_effect_command(9, &command("AckV1", &a));
        assert!(offers(&mut game, wall + 750).is_empty());
        game.inventory.store_mut().flush().unwrap();
        drop(game);

        // The last two receipts must retire the offers on disk as well.
        let (game, _) = open();
        assert!(game.inventory.store().meta_entries("effect:pending:").unwrap().is_empty());
        assert!(game.load_remote_trap_queue().unwrap().pending.is_empty());
        drop(game);
        std::fs::remove_file(&db).unwrap();
    }

    #[test]
    fn queue_read_failure_preserves_fatal_head_and_unstarted_tail() {
        let media = nec_game::find_media_dir().unwrap();
        let data = nec_game::GameData::load(&media, "Muldraugh, KY").unwrap();
        let (store, fail_read) = nec_game::fixtures::store_with_meta_read_failure(
            Box::new(nec_persist::MemoryStore::new()),
            REMOTE_QUEUE,
        );
        let mut game = Game::new(data.inventory(store, 29));
        game.set_world(data.world.clone());
        game.load_topology(Some(&media)).unwrap();
        let carrier_position = (10760.5, 9419.5, 0.0);
        join(&mut game, ACTOR, "carrier", carrier_position);
        let victim_position = (10755.5, 9413.5, 0.0);
        join(&mut game, 2, "thrower", victim_position);
        give_controller(&mut game);
        place(&mut game, 200, "Base.PipeBombRemote", (10755, 9413, 0));
        place(&mut game, 100, "Base.PipeBombRemote", (10756, 9413, 0));
        game.projectile_flights = Some(FlightLedger::load(game.inventory.store()).unwrap());
        let queue = game.admit_remote_traps(ORIGIN, PAIRING, 7).unwrap();
        let flight = game
            .projectile_flights
            .as_ref()
            .unwrap()
            .get(200)
            .unwrap()
            .clone();
        let (weapon, _) = game.projectile_weapon(&flight).unwrap();
        let head = queue.pending.front().unwrap();
        game.stage_trap_activation(
            &flight,
            &weapon,
            0,
            false,
            Some((head.order, &head.recipients)),
        )
        .unwrap();

        // Simulate a crash between durable fatal injury and corpse creation.
        let mut fatal = game.bodies[&2].clone();
        for part in nec_game::body_damage::Part::ALL {
            fatal.part_mut(part).health = 0.0;
        }
        let profile = game.profile_write(2, &fatal).unwrap();
        let injury = StoreWrite::put(Key::Meta("throw:injury:200:0".into()), vec![1]);
        let corpse_key = super::super::projectile_corpse_key(200, head.placement, head.cycle, 0);
        game.inventory
            .store_mut()
            .commit(&[
                profile,
                injury,
                StoreWrite::put(corpse_key.clone(), vec![1]),
            ])
            .unwrap();
        let mut game = Game::new(game.inventory);
        game.set_world(data.world.clone());
        game.load_topology(Some(&media)).unwrap();
        game.resume_profile(ACTOR, "carrier", 0).unwrap();
        game.player_ready(ACTOR, carrier_position);
        let saved_queue = game
            .inventory
            .store()
            .try_meta(REMOTE_QUEUE)
            .unwrap()
            .unwrap();
        fail_read(true);
        assert!(game.load_remote_trap_queue().is_err());
        game.tick_projectiles(100);
        trigger(&mut game);
        assert!(game.inventory.store().get(&completed_key(200)).is_none());
        assert!(game.inventory.store().get(&detonated_key(100)).is_none());
        assert_eq!(game.inventory.store().get(&corpse_key), Some(vec![1]));
        assert!(game.projectile_trap_placement(200).is_ok());
        fail_read(false);
        assert_eq!(
            game.inventory.store().try_meta(REMOTE_QUEUE).unwrap(),
            Some(saved_queue)
        );
        game.tick_projectiles(200);
        assert!(game.pending_player_deaths.is_empty());
        assert!(game.inventory.store().get(&completed_key(200)).is_some());
        assert!(game.inventory.store().get(&detonated_key(100)).is_none());
        assert_eq!(game.load_remote_trap_queue().unwrap().pending.len(), 2);

        game.resume_profile(2, "thrower", 0).unwrap();
        game.player_ready(2, victim_position);
        assert!(game.dead.contains(&2));
        assert_eq!(game.inventory.corpses_on(10755, 9413, 0), 1);
        assert!(game.inventory.store().get(&corpse_key).is_none());
        game.session_gone(2);
        join(&mut game, 2, "thrower", (10765.5, 9413.5, 0.0));
        let replacement = game.bodies[&2].clone();
        game.tick_projectiles(300);
        assert!(game.load_remote_trap_queue().unwrap().pending.is_empty());
        assert!(game.projectile_trap_placement(200).is_err());
        assert!(game.projectile_trap_placement(100).is_err());
        assert_eq!(game.inventory.corpses_on(10755, 9413, 0), 1);
        assert_eq!(game.bodies[&2], replacement);
    }

    #[test]
    fn completed_smoke_and_noise_cycles_advance_while_their_retriggers_wait() {
        let media = nec_game::find_media_dir().unwrap();
        let data = nec_game::GameData::load(&media, "Muldraugh, KY").unwrap();
        let mut game = Game::new(data.inventory(Box::new(nec_persist::MemoryStore::new()), 29));
        game.set_world(data.world.clone());
        game.load_topology(Some(&media)).unwrap();
        let started = 12.5;
        game.world_age = started;
        join(&mut game, ACTOR, "carrier", (10760.5, 9419.5, 0.0));
        let victim_position = (10754.5, 9413.5, 0.0);
        join(&mut game, 2, "thrower", victim_position);
        give_controller(&mut game);
        let smoke_at = (10755, 9413, 0);
        let (smoke, _) = place(&mut game, 100, "Base.SmokeBombRemote", smoke_at);
        let (noise, _) = place(&mut game, 101, "Base.NoiseTrapRemote", (10756, 9413, 0));
        game.projectile_flights = Some(FlightLedger::load(game.inventory.store()).unwrap());
        trigger(&mut game);
        assert!(game.inventory.store().get(&completed_key(100)).is_some());
        assert!(game.inventory.store().get(&completed_key(101)).is_some());
        let smoke_state = |game: &Game| game.inventory.store().meta_entries("m8:flame:").unwrap();
        let smoke_before = smoke_state(&game);
        assert!(!smoke_before.is_empty());

        place(&mut game, 200, "Base.PipeBombRemote", (10754, 9413, 0));
        game.projectile_flights = Some(FlightLedger::load(game.inventory.store()).unwrap());
        let queue = game.admit_remote_traps(ORIGIN, PAIRING, 7).unwrap();
        assert_eq!(
            queue
                .pending
                .iter()
                .map(|target| (target.item, target.cycle))
                .collect::<Vec<_>>(),
            [(200, 0), (100, 1), (101, 1)]
        );
        let head = queue.pending.front().unwrap();
        let flight = game
            .projectile_flights
            .as_ref()
            .unwrap()
            .get(head.item)
            .unwrap()
            .clone();
        let (weapon, _) = game.projectile_weapon(&flight).unwrap();
        game.stage_trap_activation(
            &flight,
            &weapon,
            0,
            false,
            Some((head.order, &head.recipients)),
        )
        .unwrap();
        game.session_gone(2);

        let day_minutes = game.sandbox.minutes_per_day();
        game.world_age = started + 2.0 / day_minutes;
        game.tick_projectiles(100);
        let (_, smoke_trap) = game.remote_placed_trap(smoke_at, smoke, 100).unwrap();
        assert_eq!(smoke_trap.explosion_start, started as f32);
        assert_ne!(smoke_state(&game), smoke_before);
        let last_noise = Key::Meta("throw:last-noise:101".into());
        let pulse = |game: &Game| {
            serde_json::from_slice::<f64>(&game.inventory.store().get(&last_noise).unwrap())
                .unwrap()
        };
        assert_eq!(pulse(&game), game.world_age);

        game.world_age = started + 11.0 / day_minutes;
        game.tick_projectiles(200);
        assert_eq!(game.load_remote_trap_queue().unwrap().pending.len(), 3);
        assert!(game.projectile_trap_placement(100).is_err());
        assert_eq!(game.projectile_trap_placement(101).unwrap().1, noise);
        assert_eq!(game.projectile_cycle(101).unwrap(), 0);
        assert_eq!(pulse(&game), game.world_age);

        game.resume_profile(2, "thrower", 0).unwrap();
        game.player_ready(2, victim_position);
        game.tick_projectiles(300);
        assert!(game.load_remote_trap_queue().unwrap().pending.is_empty());
        assert!(game.projectile_trap_placement(100).is_err());
        assert_eq!(game.projectile_cycle(101).unwrap(), 1);
    }
}
