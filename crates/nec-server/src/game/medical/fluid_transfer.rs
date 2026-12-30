use super::{consumption, refused, Effect, Game, ItemRef, Reject, Target};
use crate::game::animal_fixtures::TroughHost;
use crate::game::plumbing::CollectorSource;
use crate::game::topology::At;
use nec_game::inventory::ItemEdit;
use nec_proto::fluid::FluidContainer;
use nec_proto::timed_action::ObjectRef;
use nec_proto::timed_action::{arguments, Argument, NetTimedAction, TimedRequest};
use nec_proto::PacketType;

#[derive(Clone, Debug, PartialEq)]
enum Source {
    Item(ItemRef, i16),
    Ground(ObjectRef, i32, i16),
    Collector(ObjectRef, i32),
    Trough(ObjectRef, TroughHost),
}

const FLUID_STEP_MS: u64 = 100;

fn transferable_amount(from: &FluidContainer, to: &FluidContainer, requested: f32) -> f32 {
    requested.min(from.amount()).min(to.capacity() - to.reported_amount())
}

#[derive(Clone, Debug, PartialEq)]
pub(in crate::game) struct Job {
    source: Source,
    target: Source,
    source_target: f64,
    pour: Option<ItemPour>,
    pub(in crate::game) duration: i64,
}

#[derive(Clone, Debug, PartialEq)]
struct ItemPour {
    started: u64,
    initial: f64,
}

impl Job {
    pub(in crate::game) fn start(&mut self, now: u64, duration: i64) -> u64 {
        self.duration = duration;
        if let Some(pour) = &mut self.pour {
            pour.started = now;
            duration.clamp(0, FLUID_STEP_MS as i64) as u64
        } else {
            duration.max(0) as u64
        }
    }

    pub(in crate::game) fn targets_trough(&self, target: ObjectRef) -> bool {
        [&self.source, &self.target].iter().any(|source|
            matches!(source, Source::Trough(object, _) if *object == target))
    }
}

#[derive(Clone, Debug, PartialEq)]
pub(in crate::game) struct EmptyJob {
    target: Source,
    amount: f32,
    started: u64,
    next: u64,
    pub(in crate::game) duration: i64,
}

impl EmptyJob {
    pub(in crate::game) fn targets_collector(&self, at: At, id: i32) -> bool {
        matches!(&self.target, Source::Collector(object, host)
            if *host == id && (object.x, object.y, i32::from(object.z)) == at)
    }

    pub(in crate::game) fn targets_trough(&self, target: ObjectRef) -> bool {
        matches!(&self.target, Source::Trough(object, _) if *object == target)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use nec_game::fixtures::store_with_failure_injection;
    use nec_persist::{Key, MemoryStore};
    use nec_proto::inventory::{ContainerId, SyncIsoObject, TransactionState};
    use nec_proto::item::ItemContainerData;
    use nec_proto::services::{put_i16, put_i32, put_utf};
    use std::path::Path;

    fn empty_request(action: i8, target: &[u8]) -> Vec<u8> {
        target_request(action, "ISFluidEmptyAction", "containerObject", target)
    }

    fn target_request(action: i8, kind: &str, argument: &str, target: &[u8]) -> Vec<u8> {
        let mut bytes = vec![action as u8, 1, 0, 0]; // Request from local player slot 0.
        put_utf(&mut bytes, kind);
        put_utf(&mut bytes, "");
        put_i32(&mut bytes, 2);
        bytes.push(1);
        put_utf(&mut bytes, "character");
        bytes.extend([8, 0, 0, 0]);
        bytes.push(1);
        put_utf(&mut bytes, argument);
        bytes.extend(target);
        bytes
    }

    fn item_target(container: &ContainerId, item: i32) -> Vec<u8> {
        let mut bytes = vec![23, 6];
        container.write(&mut bytes);
        put_i32(&mut bytes, item);
        bytes
    }

    fn object_target(object: ObjectRef) -> Vec<u8> {
        let mut bytes = vec![23, 7, 1];
        put_i16(&mut bytes, object.index);
        put_i32(&mut bytes, object.x);
        put_i32(&mut bytes, object.y);
        bytes.push(object.z as u8);
        bytes
    }

    fn action_reply(game: &mut Game, id: i8) -> NetTimedAction {
        game.outbox.iter().rev()
            .filter(|packet| packet.kind == PacketType::NetTimedAction)
            .filter_map(|packet| NetTimedAction::decode(&packet.payload).ok())
            .find(|reply| reply.id == id)
            .unwrap()
    }

    #[test]
    fn native_rounded_fluid_transfer_clamps_volume_and_keeps_mixed_weight() {
        let assets = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
        let data = nec_game::GameData::load_default(&assets, "Muldraugh, KY").unwrap();
        let root = ContainerId::PlayerInventory { player: 1 };
        let wire_root = ContainerId::PlayerInventory { player: 0 };
        let peer = "127.0.0.1:64122".parse().unwrap();
        let request = |id, amount: f32| {
            let mut bytes = vec![id, 1, 0, 0];
            put_utf(&mut bytes, "ISFluidTransferAction");
            put_utf(&mut bytes, "");
            put_i32(&mut bytes, 6);
            bytes.push(1);
            put_utf(&mut bytes, "character");
            bytes.extend([8, 0, 0, 0]);
            for (field, object, id) in [
                ("sourceContainer", "sourceFluidObject", 15),
                ("targetContainer", "targetFluidObject", 16),
            ] {
                bytes.push(1);
                put_utf(&mut bytes, field);
                bytes.extend([27, 1]);
                put_utf(&mut bytes, object);
                bytes.extend(item_target(&wire_root, id));
            }
            bytes.push(1);
            put_utf(&mut bytes, "amount");
            bytes.push(2);
            bytes.extend(f64::from(amount).to_be_bytes());
            bytes
        };
        let close = |actual: f32, expected: f32| {
            assert!((actual - expected).abs() < 1e-5, "{actual} vs {expected}");
        };
        let read_fluid = |game: &mut Game, id| {
            let item = game.own_inventory_item(1, &root, id).unwrap();
            FluidContainer::from_item(&item).unwrap()
        };
        let carry = |game: &Game| game.inventory.player_carry_weight(1, |id| id == 15, 0.3);

        // The UI can round up either limit. The final case also loses liquid
        // after the UI selected its amount and before the request is admitted.
        for (source, target, requested, duration, withdrawal) in [
            (0.606_f32, 0.2_f32, 0.61_f32, 488, 0.0),
            (0.8, 0.394, 0.61, 488, 0.0),
            (0.606, 0.2, 0.72, 576, 0.114),
        ] {
            let mut game = Game::new(data.inventory(Box::new(MemoryStore::new()), 52));
            game.prepare_character(1, "transfer", 0, &[], &[], &[]).unwrap();
            game.slots.insert(1, 0);
            let registry = game.inventory.catalog().lookup("Base.WaterBottle").unwrap();
            let starting_source = source + withdrawal;
            let mut mixed = FluidContainer::filled(1.0, "BottlePlastic", "Water", starting_source * 0.75)
                .unwrap();
            FluidContainer::filled(1.0, "BottlePlastic", "TaintedWater", starting_source * 0.25)
                .unwrap()
                .transfer_mixture(&mut mixed, starting_source * 0.25)
                .unwrap();
            let water = FluidContainer::filled(1.0, "BottlePlastic", "Water", target).unwrap();
            for (id, fluid) in [(15, mixed), (16, water)] {
                let item = game.inventory.build_item(registry, id).unwrap();
                game.inventory.insert_item(&root, fluid.write_item(&item).unwrap()).unwrap();
            }
            let pending = request(2, requested);
            if withdrawal > 0.0 {
                let item = game.own_inventory_item(1, &root, 15).unwrap();
                let mut fluid = FluidContainer::from_item(&item).unwrap();
                fluid.consume(withdrawal).unwrap();
                game.inventory.apply_item_edits(&[ItemEdit {
                    container: root.clone(),
                    remove: Some(15),
                    insert: Some(fluid.write_item(&item).unwrap()),
                }], Vec::new()).unwrap();
            }
            let baseline = carry(&game);
            game.on_net_timed_action(peer, 1, &request(1, 1.01));
            assert_eq!(action_reply(&mut game, 1).state, TransactionState::Reject);
            game.on_net_timed_action(peer, 1, &pending);
            assert_eq!(action_reply(&mut game, 2), NetTimedAction::accept(2, 1, duration));
            game.skew_ms = duration as u64 / 2;
            game.tick();
            assert!(matches!(game.timed[0].effect, Effect::FluidTransfer(_)));
            assert!(game.outbox.iter().all(|packet| packet.kind != PacketType::SyncItemFields));
            game.on_net_timed_action(peer, 1, &NetTimedAction::reject(2, 0).encode());
            assert!(game.timed.is_empty());
            game.skew_ms = duration as u64 + 100;
            game.tick();
            close(read_fluid(&mut game, 15).amount(), source);
            close(read_fluid(&mut game, 16).amount(), target);
            close(carry(&game), baseline);

            game.on_net_timed_action(peer, 1, &request(3, requested));
            assert_eq!(action_reply(&mut game, 3), NetTimedAction::accept(3, 1, duration));
            game.skew_ms += duration as u64 + 100;
            game.tick();
            assert_eq!(action_reply(&mut game, 3).state, TransactionState::Done);
            let source_end = read_fluid(&mut game, 15);
            let target_end = read_fluid(&mut game, 16);
            close(source_end.amount(), source - 0.606);
            close(target_end.amount(), target + 0.606);
            let amount_of = |fluid: &FluidContainer, kind| {
                fluid.ingredients()
                    .find_map(|(name, amount)| (name == Some(kind)).then_some(amount))
                    .unwrap()
            };
            close(amount_of(&target_end, "Water"), target + 0.606 * 0.75);
            close(amount_of(&target_end, "TaintedWater"), 0.606 * 0.25);
            close(carry(&game) - baseline, 0.606 * 0.7);
            let saved = game.inventory.store().get(&Key::PlayerInventory {
                username: "transfer".into(), slot: 0,
            }).unwrap();
            let inventory = ItemContainerData::decode(&saved).unwrap();
            for (id, expected) in [(15, source_end), (16, target_end)] {
                let item = inventory.items.iter().find(|item| item.id() == id).unwrap();
                assert_eq!(item.registry_id(), registry);
                assert_eq!(FluidContainer::from_item(item).unwrap().encode(), expected.encode());
            }
        }
    }

    #[test]
    fn fluid_empty_replays_dedicated_bucket_events_without_catching_up_missed_ticks() {
        let assets = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
        let data = nec_game::GameData::load_default(&assets, "Muldraugh, KY").unwrap();
        let mut game = Game::new(data.inventory(Box::new(MemoryStore::new()), 41));
        game.prepare_character(1, "bucket", 0, &[], &[], &[]).unwrap();
        game.slots.insert(1, 0);
        let root = ContainerId::PlayerInventory { player: 1 };
        let registry = game.inventory.catalog().lookup("Base.BucketWaterDebug").unwrap();
        let bucket = game.inventory.build_item(registry, 11).unwrap();
        game.inventory.insert_item(&root, bucket).unwrap();
        let target = item_target(&ContainerId::PlayerInventory { player: 0 }, 11);
        let peer = "127.0.0.1:64120".parse().unwrap();
        game.on_net_timed_action(peer, 1, &empty_request(1, &target));
        assert_eq!(action_reply(&mut game, 1), NetTimedAction::accept(1, 1, 1600));
        let Effect::FluidEmpty(job) = &game.timed[0].effect else { panic!("no empty action") };
        let start = job.started;
        // Stock drainphase SyncItemFields volumes and their elapsed times
        // reconstructed from the 10 L, 1600 ms action (not UDP arrival time).
        for (elapsed, expected) in [
            (103, 9.35625), (205, 8.71875), (402, 7.4875),
            (604, 6.225), (804, 4.975), (906, 4.3375),
            (1105, 3.09375), (1205, 2.46875), (1403, 1.23125),
        ] {
            game.outbox.clear();
            game.tick_fluid_empty(start + elapsed);
            let record = game.own_inventory_item(1, &root, 11).unwrap();
            let actual = game.inventory_fluid(&record).unwrap().amount();
            assert!((actual - expected).abs() < 1e-5, "{elapsed}: {actual}");
            game.tick_fluid_empty(start + elapsed + 99);
            let updates = game.outbox.iter().filter(|p| p.kind == PacketType::SyncItemFields);
            assert_eq!(updates.count(), 1);
        }
        game.outbox.clear();
        game.skew_ms = 1610;
        game.tick();
        assert_eq!(action_reply(&mut game, 1).state, TransactionState::Done);
        let packets: Vec<_> = game.outbox.iter().filter(|p| {
            matches!(p.kind, PacketType::SyncItemFields | PacketType::NetTimedAction)
        }).collect();
        assert_eq!(packets.len(), 3);
        assert_eq!(packets[0].kind, PacketType::SyncItemFields);
        assert_eq!(packets[1].kind, PacketType::SyncItemFields);
        assert_eq!(packets[0].payload, packets[1].payload);
        assert_eq!(packets[2].kind, PacketType::NetTimedAction);
        let record = game.own_inventory_item(1, &root, 11).unwrap();
        assert_eq!(game.inventory_fluid(&record).unwrap().amount(), 0.0);

        // A late intermediate event can put the next event beyond Done.
        let bucket = game.inventory.build_item(registry, 12).unwrap();
        game.inventory.insert_item(&root, bucket).unwrap();
        let target = item_target(&ContainerId::PlayerInventory { player: 0 }, 12);
        game.on_net_timed_action(peer, 1, &empty_request(2, &target));
        let Effect::FluidEmpty(job) = &game.timed[0].effect else { panic!("no empty action") };
        let job = job.clone();
        game.tick_fluid_empty(job.started + 1525);
        let Effect::FluidEmpty(job) = game.timed.remove(0).effect else { unreachable!() };
        game.outbox.clear();
        game.advance_fluid_empty(1, &job, job.started + 1606, true).unwrap();
        assert_eq!(game.outbox.iter().filter(|p| p.kind == PacketType::SyncItemFields).count(), 1);
        let record = game.own_inventory_item(1, &root, 12).unwrap();
        assert_eq!(game.inventory_fluid(&record).unwrap().amount(), 0.0);
    }

    #[test]
    fn fluid_empty_item_uses_authored_rate_and_commits_only_elapsed_steps() {
        let assets = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
        let data = nec_game::GameData::load_default(&assets, "Muldraugh, KY").unwrap();
        let (store, fail_next) = store_with_failure_injection(Box::new(MemoryStore::new()));
        let mut game = Game::new(data.inventory(store, 41));
        game.prepare_character(1, "emptier", 0, &[], &[], &[]).unwrap();
        game.slots.insert(1, 0);
        let peer = "127.0.0.1:64120".parse().unwrap();
        let root = ContainerId::PlayerInventory { player: 1 };
        let wire_root = ContainerId::PlayerInventory { player: 0 };
        let registry = game.inventory.catalog().lookup("Base.WaterDispenserBottle").unwrap();
        let bottle = game.inventory.build_item(registry, 11).unwrap();
        let mut mixed = FluidContainer::filled(15.0, "BottleDispenser", "Water", 10.0).unwrap();
        FluidContainer::filled(5.0, "", "TaintedWater", 5.0).unwrap()
            .transfer_mixture(&mut mixed, 5.0).unwrap();
        game.inventory.insert_item(&root, mixed.write_item(&bottle).unwrap()).unwrap();
        let sealed = game.inventory.catalog().lookup("Base.BeerBottle").unwrap();
        let sealed = game.inventory.build_item(sealed, 12).unwrap();
        game.inventory.insert_item(&root, sealed).unwrap();
        let amount = |game: &mut Game| {
            let record = game.own_inventory_item(1, &root, 11).unwrap();
            game.inventory_fluid(&record).unwrap()
        };
        let target = item_target(&wire_root, 11);
        game.outbox.clear();

        for (id, refused) in [
            (1, item_target(&wire_root, 12)),
            (2, item_target(&ContainerId::PlayerInventory { player: 4 }, 11)),
        ] {
            game.on_net_timed_action(peer, 1, &empty_request(id, &refused));
            assert_eq!(action_reply(&mut game, id).state, TransactionState::Reject);
        }
        let starting_weight = game.inventory.player_carry_weight(1, |_| false, 0.3);
        game.on_net_timed_action(peer, 1, &empty_request(3, &target));
        assert_eq!(action_reply(&mut game, 3), NetTimedAction::accept(3, 1, 6000));
        let Effect::FluidEmpty(job) = &game.timed[0].effect else { panic!("no empty action") };
        let start = job.started;
        game.outbox.clear();
        game.tick_fluid_empty(start + 99);
        assert_eq!(amount(&mut game).amount(), 15.0);
        assert!(game.outbox.is_empty());
        game.tick_fluid_empty(start + 100);
        let mixed = amount(&mut game);
        assert!((mixed.amount() - 14.75).abs() < 1e-5);
        assert!((mixed.ingredients().next().unwrap().1 / mixed.amount() - 2.0 / 3.0).abs() < 1e-6);
        assert!((starting_weight - game.inventory.player_carry_weight(1, |_| false, 0.3) - 0.25).abs() < 1e-5);
        let sync = game.outbox.iter().find(|packet| packet.kind == PacketType::SyncItemFields).unwrap();
        let mut payload = nec_proto::Reader::new(&sync.payload);
        assert_eq!(payload.i16().unwrap(), 1);
        let container_bytes = root.encode();
        assert_eq!(payload.take(container_bytes.len()).unwrap(), container_bytes);
        assert_eq!(payload.i32().unwrap(), 11);
        game.on_net_timed_action(peer, 1, &NetTimedAction::reject(3, 0).encode());
        game.tick_fluid_empty(start + 900);
        assert!(game.timed.is_empty());
        assert_eq!(amount(&mut game).encode(), mixed.encode());

        game.on_net_timed_action(peer, 1, &empty_request(4, &target));
        let next = match &game.timed[0].effect {
            Effect::FluidEmpty(job) => job.next,
            _ => panic!("no empty action"),
        };
        game.outbox.clear();
        fail_next();
        game.tick_fluid_empty(next);
        assert_eq!(action_reply(&mut game, 4).state, TransactionState::Reject);
        assert!(game.outbox.iter().all(|packet| packet.kind != PacketType::SyncItemFields));
        assert_eq!(amount(&mut game).encode(), mixed.encode());

        game.on_net_timed_action(peer, 1, &empty_request(5, &target));
        assert_eq!(action_reply(&mut game, 5), NetTimedAction::accept(5, 1, 5900));
        game.skew_ms = 6100;
        game.tick();
        assert_eq!(action_reply(&mut game, 5).state, TransactionState::Done);
        assert_eq!(amount(&mut game).amount(), 0.0);
        let durable = game.inventory.store().get(&Key::PlayerInventory {
            username: "emptier".into(), slot: 0,
        }).unwrap();
        let saved = ItemContainerData::decode(&durable).unwrap();
        let bottle = saved.items.iter().find(|item| item.id() == 11).unwrap();
        assert_eq!(bottle.registry_id(), registry);
        assert_eq!(FluidContainer::from_item(bottle).unwrap().amount(), 0.0);
        game.on_net_timed_action(peer, 1, &empty_request(6, &target));
        assert_eq!(action_reply(&mut game, 6).state, TransactionState::Reject);
    }

    #[test]
    fn fluid_empty_world_updates_collector_and_trough_in_place() {
        use crate::game::topology::{CollectorState, Form, Object};
        use nec_game::build_content::Collector;

        let assets = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
        let data = nec_game::GameData::load_default(&assets, "Muldraugh, KY").unwrap();
        let (store, fail_next) = store_with_failure_injection(Box::new(MemoryStore::new()));
        let mut game = Game::new(data.inventory(store, 42));
        game.set_world(data.world.clone());
        game.load_animal_fixtures().unwrap();
        game.prepare_character(1, "emptier", 0, &[], &[], &[]).unwrap();
        game.slots.insert(1, 0);
        game.positions.insert(1, (10744.5, 9458.5, 0.0));
        let peer = "127.0.0.1:64121".parse().unwrap();

        let mut collector = CollectorState::new(Collector { capacity: 400.0, rain_factor: 0.4 });
        collector.water = 5.0;
        collector.tainted = true;
        let mut targets = Vec::new();
        for (id, x, sprite, form) in [
            (1, 10744, "carpentry_02_122", Form::RainCollector(collector)),
            (2, 10745, "location_farm_accesories_01_15",
                Form::Fixture { class: 37, special: true, header: 68, body: Vec::new() }),
        ] {
            let at = (x, 9459, 0);
            let index = game.site(at).unwrap().sprites.len() as i16;
            game.commit_topology(at, vec![Object {
                id,
                name: sprite.into(),
                sprite: data.world.tiles().sprite_id(sprite).unwrap(),
                health: 100,
                max_health: 100,
                form,
            }], &[], Vec::new()).unwrap();
            targets.push(ObjectRef { x, y: at.1, z: 0, index });
        }
        let [collector, trough]: [_; 2] = targets.try_into().unwrap();
        let root = ContainerId::PlayerInventory { player: 1 };
        let water = game.inventory.catalog().lookup("Base.WaterDispenserBottle").unwrap();
        let bottle = game.inventory.build_item(water, 14).unwrap();
        game.inventory.insert_item(&root, bottle).unwrap();
        game.finish_trough_water(1, trough, Some((root, 14))).unwrap();
        assert_eq!(game.trough_fluid(trough).unwrap().1.amount(), 1.0);
        let volume = |game: &Game, object: ObjectRef| {
            if object == trough {
                game.trough_fluid(object).unwrap().1.amount()
            } else {
                game.collector_fluid((object.x, object.y, 0), 1).unwrap().amount()
            }
        };
        for (id, object, initial, duration) in [(1, collector, 5.0, 4000), (3, trough, 1.0, 800)] {
            let wire_object = object_target(object);
            let (action, argument) = if object == trough {
                ("ISEmptyWaterInTrough", "objectTo")
            } else {
                ("ISEmptyRainBarrelAction", "object")
            };
            let request = empty_request(id, &wire_object);
            game.on_net_timed_action(peer, 1, &request);
            assert_eq!(action_reply(&mut game, id), NetTimedAction::accept(id, 1, duration));
            let legacy_id = id + 20;
            let legacy = target_request(legacy_id, action, argument, &wire_object[1..]);
            game.on_net_timed_action(peer, 1, &legacy);
            assert_eq!(action_reply(&mut game, legacy_id).state, TransactionState::Reject);
            let Effect::FluidEmpty(job) = &game.timed[0].effect else { panic!("no empty action") };
            let half = job.started + duration as u64 / 2;
            game.outbox.clear();
            game.tick_fluid_empty(half);
            assert_eq!(volume(&game, object), initial / 2.0);
            let sync = game.outbox.iter().find(|packet| packet.kind == PacketType::SyncIsoObject).unwrap();
            let packet = SyncIsoObject::decode(&sync.payload).unwrap();
            assert_eq!((packet.x, packet.y, packet.index), (object.x, object.y, object.index as i8));
            assert_eq!(&packet.body[..5], &[0, 0, 0, 0, 1]);
            assert!(game.outbox.iter().all(|packet| packet.kind != PacketType::AddItemToMap));
            let left = if object == collector {
                let at = (object.x, object.y, 0);
                let mut fluid = game.collector_fluid(at, 1).unwrap();
                fluid.adjust_amount(initial / 4.0).unwrap();
                game.commit_collector_fluids(&[(at, 1, fluid)], &[]).unwrap();
                game.tick_fluid_empty(half + FLUID_STEP_MS);
                assert_eq!(volume(&game, object), initial / 4.0);
                initial / 4.0
            } else {
                initial / 2.0
            };
            let next = match &game.timed[0].effect {
                Effect::FluidEmpty(job) => job.next,
                _ => panic!("no empty action"),
            };
            game.outbox.clear();
            fail_next();
            game.tick_fluid_empty(next);
            assert_eq!(action_reply(&mut game, id).state, TransactionState::Reject);
            assert_eq!(volume(&game, object), left);
            assert!(game.outbox.iter().all(|packet| packet.kind != PacketType::SyncIsoObject));
            game.on_net_timed_action(peer, 1, &legacy);
            assert_eq!(action_reply(&mut game, legacy_id).state, TransactionState::Accept);
            let blocked = id + 30;
            game.on_net_timed_action(peer, 1, &empty_request(blocked, &wire_object));
            assert_eq!(action_reply(&mut game, blocked).state, TransactionState::Reject);
            game.timed.retain(|action| action.id != legacy_id);
            game.on_net_timed_action(peer, 1, &empty_request(id + 1, &object_target(object)));
            let due = game.timed[0].due_ms;
            game.skew_ms += due.saturating_sub(game.now_ms()) + 1;
            game.tick();
            assert_eq!(action_reply(&mut game, id + 1).state, TransactionState::Done);
            assert_eq!(volume(&game, object), 0.0);
        }
        game.load_topology(None).unwrap();
        game.load_animal_fixtures().unwrap();
        assert_eq!(volume(&game, collector), 0.0);
        assert_eq!(volume(&game, trough), 0.0);

        // A normal fluid transfer must debit the bottle and save the trough
        // in one commit, even when the target is an installed fixture.
        let root = ContainerId::PlayerInventory { player: 1 };
        let bottle = game.inventory.catalog().lookup("Base.WaterBottle").unwrap();
        let item = game.inventory.build_item(bottle, 15).unwrap();
        let water = FluidContainer::filled(1.0, "BottlePlastic", "Water", 1.0).unwrap();
        game.inventory.insert_item(&root, water.write_item(&item).unwrap()).unwrap();
        let job = Job {
            source: Source::Item(ItemRef { container: root, id: 15 }, bottle),
            target: game.world_fluid_source(1, trough).unwrap(),
            source_target: 0.75,
            pour: None,
            duration: 400,
        };
        assert!(job.targets_trough(trough));
        game.outbox.clear();
        fail_next();
        assert!(game.finish_fluid_transfer(1, &job).is_err());
        assert_eq!(game.transfer_source_fluid(1, &job.source).unwrap().amount(), 1.0);
        assert_eq!(volume(&game, trough), 0.0);
        assert!(game.outbox.is_empty());
        game.finish_fluid_transfer(1, &job).unwrap();
        assert_eq!(game.transfer_source_fluid(1, &job.source).unwrap().amount(), 0.75);
        game.load_animal_fixtures().unwrap();
        assert_eq!(volume(&game, trough), 0.25);
        let back = Job {
            source: job.target.clone(),
            target: job.source.clone(),
            source_target: 0.0,
            pour: None,
            duration: 400,
        };
        game.finish_fluid_transfer(1, &back).unwrap();
        assert_eq!(game.transfer_source_fluid(1, &job.source).unwrap().amount(), 1.0);
        assert_eq!(volume(&game, trough), 0.0);
    }

    #[test]
    fn add_fluid_from_item_uses_elapsed_steps_and_retries_both_endpoints_together() {
        let assets = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
        let data = nec_game::GameData::load_default(&assets, "Muldraugh, KY").unwrap();
        let (store, fail_next) = store_with_failure_injection(Box::new(MemoryStore::new()));
        let mut game = Game::new(data.inventory(store, 41));
        game.set_world(data.world.clone());
        game.prepare_character(1, "pour", 0, &[], &[], &[]).unwrap();
        game.slots.insert(1, 0);
        let (x, y) = (10635, 9466);
        game.positions.insert(1, (10635.5, 9466.5, 0.0));
        let root = ContainerId::PlayerInventory { player: 1 };
        let registry = game.inventory.catalog().lookup("Base.WaterBottle").unwrap();
        let water = FluidContainer::filled(1.0, "BottlePlastic", "Water", 1.0).unwrap();
        let item = game.inventory.build_item(registry, 11).unwrap();
        game.inventory.insert_item(&root, water.write_item(&item).unwrap()).unwrap();
        let object = ObjectRef { index: game.inventory.ground_objects(x, y, 0).unwrap() as i16, x, y, z: 0 };
        let mug = game.inventory.catalog().lookup("Base.MugWhite").unwrap();
        let target = game.inventory.build_item(mug, 12).unwrap();
        game.inventory.drop_on_ground(x, y, 0, target, (0.25, 0.75, 0.0)).unwrap();
        let ground = game.world_fluid_source(1, object).unwrap();
        let levels = |game: &mut Game, expected: f32| {
            let item = game.own_inventory_item(1, &root, 11).unwrap();
            let source = FluidContainer::from_item(&item).unwrap().amount();
            let poured = game.transfer_source_fluid(1, &ground).unwrap().amount();
            assert!((source + poured - 1.0).abs() < 1e-5);
            assert!((poured - expected).abs() < 1e-5, "{poured} vs {expected}");
        };
        // Stock pourRegular frame 151 uses direct item + world object arguments.
        let peer = "127.0.0.1:64122".parse().unwrap();
        let request = |id, item| {
            let mut bytes = vec![id, 1, 0, 0];
            put_utf(&mut bytes, "ISAddFluidFromItemAction");
            put_utf(&mut bytes, "");
            put_i32(&mut bytes, 3);
            bytes.push(1);
            put_utf(&mut bytes, "character");
            bytes.extend([8, 0, 0, 0, 1]);
            put_utf(&mut bytes, "itemFrom");
            bytes.extend(&item_target(&ContainerId::PlayerInventory { player: 0 }, item)[1..]);
            bytes.push(1);
            put_utf(&mut bytes, "objectTo");
            bytes.extend(&object_target(object)[1..]);
            bytes
        };
        game.on_net_timed_action(peer, 1, &request(1, 55));
        assert_eq!(action_reply(&mut game, 1).state, TransactionState::Reject);
        game.on_net_timed_action(peer, 1, &request(2, 11));
        assert_eq!(action_reply(&mut game, 2), NetTimedAction::accept(2, 1, 840));
        let start = game.timed[0].due_ms - 100;
        game.finish_after_animals(start + 99);
        levels(&mut game, 0.0);
        game.finish_after_animals(start + 420);
        levels(&mut game, 0.1);
        game.on_net_timed_action(peer, 1, &NetTimedAction::reject(2, 0).encode());
        game.finish_after_animals(start + 940);
        levels(&mut game, 0.1);
        assert!(game.timed.is_empty());
        game.on_net_timed_action(peer, 1, &request(3, 11));
        let end = game.timed[0].due_ms + 740;
        fail_next();
        game.finish_after_animals(end);
        levels(&mut game, 0.1);
        assert_eq!(game.timed[0].due_ms, end + 100);
        game.finish_after_animals(end + 100);
        levels(&mut game, 0.2);
        assert_eq!(action_reply(&mut game, 3).state, TransactionState::Done);
        game.on_net_timed_action(peer, 1, &request(4, 11));
        assert_eq!(action_reply(&mut game, 4).state, TransactionState::Reject);
        levels(&mut game, 0.2);
    }

    #[test]
    fn stale_ground_fluid_index_cannot_redirect_a_pour_to_another_mug() {
        let assets = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
        let data = nec_game::GameData::load_default(&assets, "Muldraugh, KY").unwrap();
        let (store, fail_next) = store_with_failure_injection(Box::new(MemoryStore::new()));
        let mut game = Game::new(data.inventory(store, 41));
        game.set_world(data.world.clone());
        game.prepare_character(1, "transfer", 0, &[], &[], &[]).unwrap();
        let (x, y) = (10635, 9466);
        game.positions.insert(1, (10635.5, 9466.5, 0.0));
        let root = ContainerId::PlayerInventory { player: 1 };
        let bottle = game.inventory.catalog().lookup("Base.WaterBottle").unwrap();
        let mug = game.inventory.catalog().lookup("Base.MugWhite").unwrap();
        let water = FluidContainer::filled(1.0, "BottlePlastic", "Water", 1.0).unwrap();
        let item = game.inventory.build_item(bottle, 11).unwrap();
        game.inventory.insert_item(&root, water.write_item(&item).unwrap()).unwrap();
        let index = game.inventory.ground_objects(x, y, 0).unwrap() as i16;
        let object = ObjectRef { index, x, y, z: 0 };
        assert!(game.world_fluid_source(1, object).is_err());
        for id in [12, 13] {
            let item = game.inventory.build_item(mug, id).unwrap();
            game.inventory.drop_on_ground(x, y, 0, item, (0.25, 0.75, 0.0)).unwrap();
        }
        let target = game.world_fluid_source(1, object).unwrap();
        let empty = game.transfer_source_fluid(1, &target).unwrap();
        // Empty MugWhite component in stock 42.23 AddItemToMap frame 882.
        assert_eq!(empty.encode(), b"\x02\xc1>\x4c\xcc\xcd\x00\x03Mug>\x4c\xcc\xcd");
        let job = Job {
            source: Source::Item(ItemRef { container: root, id: 11 }, bottle),
            target,
            source_target: 0.9,
            pour: None,
            duration: 400,
        };
        game.outbox.clear();
        fail_next();
        assert!(game.finish_fluid_transfer(1, &job).is_err());
        assert_eq!(game.transfer_source_fluid(1, &job.source).unwrap().amount(), 1.0);
        assert_eq!(game.transfer_source_fluid(1, &job.target).unwrap().amount(), 0.0);
        game.inventory.apply_item_edits(&[ItemEdit {
            container: ContainerId::WorldObject { x, y, z: 0, world_item_id: 12 },
            remove: Some(12),
            insert: None,
        }], vec![]).unwrap();
        let replacement = game.world_fluid_source(1, object).unwrap();
        assert_eq!(replacement, Source::Ground(object, 13, mug));
        assert!(game.finish_fluid_transfer(1, &job).is_err());
        assert!(game.outbox.is_empty());
        assert_eq!(game.transfer_source_fluid(1, &job.source).unwrap().amount(), 1.0);
        assert_eq!(game.transfer_source_fluid(1, &replacement).unwrap().amount(), 0.0);
        let fresh = Job { target: replacement, ..job };
        game.finish_fluid_transfer(1, &fresh).unwrap();
        let amount = game.transfer_source_fluid(1, &fresh.target).unwrap().amount();
        assert!((amount - 0.1).abs() < 0.00001);
        game.positions.insert(1, (10645.5, 9466.5, 0.0));
        assert!(game.transfer_source_fluid(1, &fresh.target).is_err());
    }

    #[test]
    fn transfer_commits_both_bottles_together_and_rechecks_ownership() {
        let assets = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
        let data = nec_game::GameData::load_default(&assets, "Muldraugh, KY").unwrap();
        let (store, fail_next) = store_with_failure_injection(Box::new(MemoryStore::new()));
        let mut game = Game::new(data.inventory(store, 41));
        game.set_world(data.world.clone());
        game.prepare_character(1, "transfer", 0, &[], &[], &[])
            .unwrap();
        game.positions.insert(1, (10741.5, 9456.5, 0.0));
        let root = ContainerId::PlayerInventory { player: 1 };
        let registry = game.inventory.catalog().lookup("Base.WaterBottle").unwrap();
        for (id, amount) in [(11, 1.0), (12, 0.0)] {
            let record = game.inventory.build_item(registry, id).unwrap();
            let fluid = FluidContainer::filled(1.0, "", "Water", amount).unwrap();
            game.inventory
                .insert_item(&root, fluid.write_item(&record).unwrap())
                .unwrap();
        }
        let reference = |id| ItemRef {
            container: root.clone(),
            id,
        };
        let job = Job {
            source: Source::Item(reference(11), registry),
            target: Source::Item(reference(12), registry),
            source_target: 0.4,
            pour: None,
            duration: 480,
        };
        fail_next();
        assert!(game.finish_fluid_transfer(1, &job).is_err());
        let source = game.own_inventory_item(1, &root, 11).unwrap();
        let target = game.own_inventory_item(1, &root, 12).unwrap();
        assert_eq!(game.inventory_fluid(&source).unwrap().amount(), 1.0);
        assert_eq!(game.inventory_fluid(&target).unwrap().amount(), 0.0);
        game.finish_fluid_transfer(1, &job).unwrap();
        game.finish_fluid_transfer(1, &job).unwrap();
        let source = game.own_inventory_item(1, &root, 11).unwrap();
        let target = game.own_inventory_item(1, &root, 12).unwrap();
        assert!((game.inventory_fluid(&source).unwrap().amount() - 0.4).abs() < 0.0001);
        assert!((game.inventory_fluid(&target).unwrap().amount() - 0.6).abs() < 0.0001);
    }

    #[test]
    fn same_fluid_transfer_keeps_nonwater_type_and_rejects_mixing() {
        let mut source = FluidContainer::filled(1.0, "", "Petrol", 1.0).unwrap();
        let mut target = FluidContainer::filled(1.0, "", "Water", 0.0).unwrap();
        source.transfer_same_fluid(&mut target, 0.6).unwrap();
        assert!((source.amount() - 0.4).abs() < 0.0001);
        assert_eq!(
            target.ingredients().collect::<Vec<_>>(),
            [(Some("Petrol"), 0.6)]
        );
        let mut water = FluidContainer::filled(1.0, "", "Water", 0.1).unwrap();
        assert!(source.transfer_same_fluid(&mut water, 0.2).is_none());
        assert!((source.amount() - 0.4).abs() < 0.0001);
    }

    #[test]
    fn mixed_fluids_transfer_proportionally_and_clear_residue() {
        let mut source = FluidContainer::filled(2.0, "", "TaintedWater", 1.0).unwrap();
        let mut water = FluidContainer::filled(1.0, "", "Water", 0.5).unwrap();
        water.transfer_mixture(&mut source, 0.5).unwrap();
        let mut target = FluidContainer::filled(2.0, "", "Water", 0.0).unwrap();
        source.transfer_mixture(&mut target, 0.75).unwrap();
        let ingredients = target.ingredients().collect::<Vec<_>>();
        assert!(
            (ingredients
                .iter()
                .find(|(name, _)| *name == Some("TaintedWater"))
                .unwrap()
                .1
                - 0.5)
                .abs()
                < 0.0001
        );
        assert!(
            (ingredients
                .iter()
                .find(|(name, _)| *name == Some("Water"))
                .unwrap()
                .1
                - 0.25)
                .abs()
                < 0.0001
        );
        let remaining = source.amount();
        source
            .transfer_mixture(&mut target, remaining - 0.00000001)
            .unwrap();
        assert_eq!(source.amount(), 0.0);
        assert_eq!(source.ingredients().count(), 0);
    }

    #[test]
    fn stock_blend_rules_allow_water_and_reject_petrol_in_both_directions() {
        let assets = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
        let data = nec_game::GameData::load_default(&assets, "Muldraugh, KY").unwrap();
        let game = Game::new(data.inventory(Box::new(MemoryStore::new()), 43));
        let water = FluidContainer::filled(1.0, "", "Water", 0.3).unwrap();
        let tainted = FluidContainer::filled(1.0, "", "TaintedWater", 0.3).unwrap();
        let petrol = FluidContainer::filled(1.0, "", "Petrol", 0.6).unwrap();
        assert!(game.fluid_blend_allowed(&water, &tainted));
        assert!(!game.fluid_blend_allowed(&water, &petrol));
        assert!(!game.fluid_blend_allowed(&petrol, &water));
    }

    #[test]
    fn stock_beverage_blend_and_blacklist_preserve_both_mixture_ingredients() {
        let assets = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
        let data = nec_game::GameData::load_default(&assets, "Muldraugh, KY").unwrap();
        let game = Game::new(data.inventory(Box::new(MemoryStore::new()), 44));
        let mut beer = FluidContainer::filled(1.0, "", "Beer", 0.4).unwrap();
        let mut whiskey = FluidContainer::filled(1.0, "", "Whiskey", 0.2).unwrap();
        let petrol = FluidContainer::filled(1.0, "", "Petrol", 0.2).unwrap();
        assert!(game.fluid_blend_allowed(&whiskey, &beer));
        assert!(game.fluid_blend_allowed(&beer, &whiskey));
        assert!(!game.fluid_blend_allowed(&petrol, &beer));
        assert!(!game.fluid_blend_allowed(&beer, &petrol));
        game.transfer_fluid(&mut whiskey, &mut beer, 0.2).unwrap();

        let mut encoded = FluidContainer::filled(1.0, "", "Water", 0.0)
            .unwrap()
            .encode();
        encoded[1] |= 8 | 16;
        encoded.extend([1, 0, 0, 1, 1]); // Beverage whitelist.
        encoded.extend([0, 1, 6, 0, 1, 2]); // Whiskey in the Alcoholic category.
        let mut filtered = FluidContainer::from_encoded(&encoded).unwrap();
        let original = beer.encode();
        assert!(game.transfer_fluid(&mut beer, &mut filtered, 0.3).is_none());
        assert_eq!(beer.encode(), original);
        assert_eq!(filtered.encode(), encoded);

        let mut unfiltered = FluidContainer::filled(1.0, "", "Water", 0.0).unwrap();
        game.transfer_fluid(&mut beer, &mut unfiltered, 0.3).unwrap();
        for fluid in [&beer, &unfiltered] {
            let ingredients: Vec<_> = fluid.ingredients().collect();
            assert_eq!(ingredients.len(), 2);
            assert_eq!(ingredients[0].0, Some("Beer"));
            assert_eq!(ingredients[1].0, Some("Whiskey"));
            assert!((ingredients[0].1 - 0.2).abs() < 1e-6);
            assert!((ingredients[1].1 - 0.1).abs() < 1e-6);
        }
    }

    #[test]
    fn filtered_destination_accepts_water_and_rejects_petrol() {
        let assets = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
        let data = nec_game::GameData::load_default(&assets, "Muldraugh, KY").unwrap();
        let game = Game::new(data.inventory(Box::new(MemoryStore::new()), 44));
        let mut dest = FluidContainer::water_catcher(2.0, 0.0, false, 0.1).unwrap();
        let mut petrol = FluidContainer::filled(1.0, "", "Petrol", 0.6).unwrap();
        assert!(game.transfer_fluid(&mut petrol, &mut dest, 0.6).is_none());
        assert_eq!(petrol.amount(), 0.6);
        assert_eq!(dest.amount(), 0.0);
        let mut water = FluidContainer::filled(1.0, "", "Water", 0.6).unwrap();
        assert!(game.transfer_fluid(&mut water, &mut dest, 0.6).is_some());
        assert_eq!(dest.amount(), 0.6);

        let mut encoded = FluidContainer::filled(1.0, "", "Water", 0.0)
            .unwrap()
            .encode();
        encoded[1] |= 8;
        encoded.extend([1, 0, 0, 1, 10]); // whitelist, Fuel category
        let mut fuel_only = FluidContainer::from_encoded(&encoded).unwrap();
        let mut water = FluidContainer::filled(1.0, "", "Water", 0.6).unwrap();
        assert!(game
            .transfer_fluid(&mut water, &mut fuel_only, 0.6)
            .is_none());
        assert!(game
            .transfer_fluid(&mut petrol, &mut fuel_only, 0.6)
            .is_some());
        assert_eq!(
            fuel_only.ingredients().collect::<Vec<_>>(),
            [(Some("Petrol"), 0.6)]
        );
    }

    #[test]
    fn collector_draw_and_bottle_update_are_atomic() {
        use crate::game::topology::{CollectorState, Form, Object};
        use nec_game::build_content::Collector;
        let assets = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
        let data = nec_game::GameData::load_default(&assets, "Muldraugh, KY").unwrap();
        let (store, fail_next) = store_with_failure_injection(Box::new(MemoryStore::new()));
        let mut game = Game::new(data.inventory(store, 42));
        game.set_world(data.world.clone());
        game.prepare_character(1, "owner", 0, &[], &[], &[])
            .unwrap();
        let at = (10744, 9459, 0);
        game.positions.insert(1, (10744.5, 9458.5, 0.0));
        let index = game.site(at).unwrap().sprites.len() as i16;
        let mut state = CollectorState::new(Collector {
            capacity: 400.0,
            rain_factor: 0.4,
        });
        state.water = 3.25;
        state.tainted = true;
        game.commit_topology(
            at,
            vec![Object {
                id: 1,
                name: "RainCollector".into(),
                sprite: data.world.tiles().sprite_id("carpentry_02_122").unwrap(),
                health: 100,
                max_health: 100,
                form: Form::RainCollector(state),
            }],
            &[],
            vec![],
        )
        .unwrap();
        let root = ContainerId::PlayerInventory { player: 1 };
        let registry = game.inventory.catalog().lookup("Base.WaterBottle").unwrap();
        let item = game.inventory.build_item(registry, 12).unwrap();
        let empty = FluidContainer::filled(1.0, "", "Water", 0.0).unwrap();
        game.inventory
            .insert_item(&root, empty.write_item(&item).unwrap())
            .unwrap();
        let object = ObjectRef {
            x: at.0,
            y: at.1,
            z: 0,
            index,
        };
        let job = Job {
            source: Source::Collector(object, 1),
            target: Source::Item(
                ItemRef {
                    container: root.clone(),
                    id: 12,
                },
                registry,
            ),
            source_target: 2.65,
            pour: None,
            duration: 480,
        };
        fail_next();
        assert!(game.finish_fluid_transfer(1, &job).is_err());
        assert_eq!(game.collector_at(at, index as usize).unwrap().water, 3.25);
        let bottle = game.own_inventory_item(1, &root, 12).unwrap();
        assert_eq!(game.inventory_fluid(&bottle).unwrap().amount(), 0.0);
        game.finish_fluid_transfer(1, &job).unwrap();
        assert!((game.collector_at(at, index as usize).unwrap().water - 2.65).abs() < 0.0001);
        let bottle = game.own_inventory_item(1, &root, 12).unwrap();
        let fluid = game.inventory_fluid(&bottle).unwrap();
        assert_eq!(
            fluid.ingredients().collect::<Vec<_>>(),
            [(Some("TaintedWater"), 0.6)]
        );

        let clean = game.inventory.build_item(registry, 13).unwrap();
        let clean = FluidContainer::filled(1.0, "", "Water", 0.6)
            .unwrap()
            .write_item(&clean)
            .unwrap();
        game.inventory.insert_item(&root, clean).unwrap();
        let reverse = Job {
            source: Source::Item(
                ItemRef {
                    container: root.clone(),
                    id: 13,
                },
                registry,
            ),
            target: Source::Collector(object, 1),
            source_target: 0.0,
            pour: None,
            ..job.clone()
        };
        fail_next();
        assert!(game.finish_fluid_transfer(1, &reverse).is_err());
        assert!((game.collector_at(at, index as usize).unwrap().water - 2.65).abs() < 0.0001);
        let clean = game.own_inventory_item(1, &root, 13).unwrap();
        assert!((game.inventory_fluid(&clean).unwrap().amount() - 0.6).abs() < 0.0001);
        game.finish_fluid_transfer(1, &reverse).unwrap();
        let mixed = game.collector_fluid(at, 1).unwrap();
        assert_eq!(mixed.ingredients().count(), 2);
        assert!((mixed.amount() - 3.25).abs() < 0.0001);
        let stored = serde_json::to_vec(&game.objects_on_site(at)).unwrap();
        let restored: Vec<Object> = serde_json::from_slice(&stored).unwrap();
        let Form::RainCollector(restored) = &restored[0].form else {
            panic!("missing collector")
        };
        assert_eq!(
            restored.fluid().ingredients().collect::<Vec<_>>(),
            mixed.ingredients().collect::<Vec<_>>()
        );
    }
}

impl Game {
    pub(in crate::game) fn purify_tainted_water(
        &self,
        fluid: &mut nec_proto::fluid::FluidContainer,
        limit: f32,
    ) -> Option<()> {
        let amount = fluid.remove_builtin("TaintedWater", limit)?;
        if let Some(mut water) = nec_proto::fluid::FluidContainer::filled(amount, "", "Water", amount) {
            if self.fluid_blend_allowed(&water, fluid) {
                let _ = self.transfer_fluid(&mut water, fluid, amount);
            }
        }
        Some(())
    }

    pub(super) fn transfer_fluid(
        &self,
        source: &mut nec_proto::fluid::FluidContainer,
        target: &mut nec_proto::fluid::FluidContainer,
        amount: f32,
    ) -> Option<()> {
        const CATEGORIES: [&str; 12] = [
            "Beverage",
            "Alcoholic",
            "Hazardous",
            "Medical",
            "Industrial",
            "Colors",
            "Dyes",
            "HairDyes",
            "Paint",
            "Fuel",
            "Poisons",
            "Water",
        ];
        let catalog = self.inventory.catalog();
        source.transfer_mixture_with_categories(target, amount, |name, category| {
            let Some(category) = category
                .checked_sub(1)
                .and_then(|index| CATEGORIES.get(index as usize))
            else {
                return false;
            };
            name.and_then(|name| catalog.fluid_properties(name))
                .is_some_and(|fluid| {
                    fluid
                        .categories
                        .iter()
                        .any(|value| value.eq_ignore_ascii_case(category))
                })
        })
    }

    pub(in crate::game) fn fluid_blend_allowed(
        &self,
        source: &nec_proto::fluid::FluidContainer,
        target: &nec_proto::fluid::FluidContainer,
    ) -> bool {
        for (incoming, _) in source.ingredients() {
            for (existing, _) in target.ingredients() {
                let (Some(incoming), Some(existing)) = (incoming, existing) else {
                    return false;
                };
                if incoming.eq_ignore_ascii_case(existing) {
                    continue;
                }
                let catalog = self.inventory.catalog();
                let (Some(a), Some(b)) = (
                    catalog.fluid_properties(incoming),
                    catalog.fluid_properties(existing),
                ) else {
                    return false;
                };
                if !a.allows_blend(existing, b) || !b.allows_blend(incoming, a) {
                    return false;
                }
            }
        }
        true
    }

    fn transfer_collector(
        &self,
        actor: i16,
        object: ObjectRef,
    ) -> Result<CollectorSource, &'static str> {
        let at = (object.x, object.y, i32::from(object.z));
        if !self.near_site(actor, at, 2.75)
            || !self.house_interaction_allowed(actor, object.x, object.y)
        {
            return Err("collector is inaccessible");
        }
        self.collector_at(
            at,
            usize::try_from(object.index).map_err(|_| "invalid collector index")?,
        )
        .ok_or("collector is missing")
    }

    // A ground vessel is a square object in 42.23. Its index can be
    // reused after a pickup, so retain the item identity until commit.
    fn ground_vessel(&self, actor: i16, object: ObjectRef) -> Option<nec_game::inventory::FloorItem> {
        let at = (object.x, object.y, i32::from(object.z));
        if !self.near_site(actor, at, 2.75) || !self.house_interaction_allowed(actor, at.0, at.1) {
            return None;
        }
        self.floor_object_at(object).filter(|item| self.inventory_fluid(&item.record).is_some())
    }

    fn world_fluid_source(&self, actor: i16, object: ObjectRef) -> Result<Source, &'static str> {
        if let Some(item) = self.ground_vessel(actor, object) {
            return Ok(Source::Ground(object, item.record.id(), item.record.registry_id()));
        }
        if let Ok((host, _)) = self.reachable_trough_fluid(actor, object) {
            return Ok(Source::Trough(object, host));
        }
        let collector = self.transfer_collector(actor, object)?;
        Ok(Source::Collector(object, collector.id))
    }

    fn ground_fluid_edit(
        &self, actor: i16, object: ObjectRef, id: i32, registry: i16, fluid: &FluidContainer,
    ) -> Result<(ItemEdit, nec_proto::inventory::SyncIsoObject), Reject> {
        let item = self.ground_vessel(actor, object)
            .filter(|item| item.record.id() == id && item.record.registry_id() == registry)
            .ok_or(Reject::NotOnTheFloor)?;
        Self::ground_vessel_update(object, &item, fluid)
    }

    pub(in crate::game) fn ground_vessel_update(
        object: ObjectRef, item: &nec_game::inventory::FloorItem, fluid: &FluidContainer,
    ) -> Result<(ItemEdit, nec_proto::inventory::SyncIsoObject), Reject> {
        let ObjectRef { x, y, z, index } = object;
        let id = item.record.id();
        let container = nec_proto::inventory::ContainerId::WorldObject { x, y, z, world_item_id: id };
        let updated = fluid.write_item(&item.record).ok_or_else(|| refused("invalid ground fluid"))?;
        let edit = ItemEdit { container, remove: Some(id), insert: Some(updated) };
        let mut body = Vec::new();
        for v in [item.offset.0, item.offset.1, item.offset.2] {
            body.extend(v.to_be_bytes());
        }
        body.push(1);
        body.extend(fluid.encode());
        Ok((edit, nec_proto::inventory::SyncIsoObject {
            x, y, z: i32::from(z), index: index as i8, exist: 1, state: 1,
            class_id: nec_proto::world_item::WORLD_INVENTORY_ITEM,
            body,
        }))
    }

    fn fluid_item_source(
        &mut self,
        actor: i16,
        value: Option<&Argument>,
    ) -> Result<Source, &'static str> {
        let Some(Argument::Item(container, id)) = value else {
            return Err("unsupported fluid item");
        };
        let reference = self
            .credentialed_item(actor, Some(ItemRef { container: container.clone(), id: *id }))?
            .ok_or("missing fluid item reference")?;
        let registry = self.own_inventory_item(actor, &reference.container, reference.id)
            .ok_or("fluid item is missing")?.registry_id();
        Ok(Source::Item(reference, registry))
    }

    fn transfer_source_fluid(
        &mut self,
        actor: i16,
        source: &Source,
    ) -> Result<nec_proto::fluid::FluidContainer, &'static str> {
        match source {
            Source::Item(reference, registry) => {
                let item = self
                    .own_inventory_item(actor, &reference.container, reference.id)
                    .ok_or("source moved")?;
                if item.registry_id() != *registry {
                    return Err("source replaced");
                }
                self.inventory_fluid(&item).ok_or("missing source fluid")
            }
            Source::Ground(object, id, registry) => {
                let item = self.ground_vessel(actor, *object)
                    .filter(|item| item.record.id() == *id && item.record.registry_id() == *registry)
                    .ok_or("ground fluid moved or replaced")?;
                self.inventory_fluid(&item.record).ok_or("missing ground fluid")
            }
            Source::Trough(object, expected) => {
                let (host, fluid) = self.reachable_trough_fluid(actor, *object)?;
                if host != *expected {
                    return Err("feeding trough was replaced");
                }
                Ok(fluid)
            }
            Source::Collector(object, id) => {
                let collector = self.transfer_collector(actor, *object)?;
                if collector.id != *id {
                    return Err("collector replaced");
                }
                self.collector_fluid(collector.at, collector.id)
                    .ok_or("invalid collector fluid")
            }
        }
    }

    pub(in crate::game) fn prepare_fluid_transfer(
        &mut self,
        actor: i16,
        request: &TimedRequest,
    ) -> Result<Job, &'static str> {
        let args = arguments(&request.arguments).map_err(|_| "invalid fluid transfer arguments")?;
        if !matches!(Argument::named(&args, "character"), Some(Argument::Player(id, 0)) if self.wire_player_is(actor, *id))
        {
            return Err("wrong fluid transfer actor");
        }
        if !self.medical_range(actor, actor) {
            return Err("invalid fluid transfer");
        }
        let pouring = request.kind == "ISAddFluidFromItemAction";
        let (source, target) = if pouring {
            let Some(Argument::Object(object)) = Argument::named(&args, "objectTo") else {
                return Err("missing pour destination");
            };
            (self.fluid_item_source(actor, Argument::named(&args, "itemFrom"))?,
             self.world_fluid_source(actor, *object)?)
        } else {
            let mut endpoint = |name| match Argument::named(&args, name) {
                Some(Argument::Object(object)) => self.world_fluid_source(actor, *object),
                value => self.fluid_item_source(actor, value),
            };
            (endpoint("sourceFluidObject")?, endpoint("targetFluidObject")?)
        };
        if source == target {
            return Err("invalid fluid transfer");
        }
        if self.timed.iter().any(|action| {
            matches!(&action.effect, Effect::FluidTransfer(job)
                if job.source == source || job.target == target
                    || job.source == target || job.target == source)
                || matches!(&action.effect, Effect::FluidEmpty(job)
                    if job.target == source || job.target == target)
                || matches!(&action.effect, Effect::EmptyCollector(job)
                    if [&source, &target].iter().any(|endpoint|
                        matches!(endpoint, Source::Collector(object, id)
                            if job.targets((object.x, object.y, i32::from(object.z)), *id))))
                || matches!(&action.effect, Effect::Animal(job)
                    if [&source, &target].iter().any(|endpoint|
                        matches!(endpoint, Source::Trough(object, _) if job.targets_trough(*object))))
        }) {
            return Err("fluid container already in use");
        }
        let mut fluid = self.transfer_source_fluid(actor, &source)?;
        let mut dest = self.transfer_source_fluid(actor, &target)?;
        if !self.fluid_blend_allowed(&fluid, &dest) {
            return Err("fluids cannot be mixed");
        }
        if pouring {
            // The context menu has no amount field. Bound the total by both
            // authoritative endpoints before the first animation event.
            if !fluid.can_player_empty() {
                return Err("cannot pour from this vessel");
            }
            let initial = f64::from(fluid.amount());
            let amount = transferable_amount(&fluid, &dest, fluid.amount());
            self.transfer_fluid(&mut fluid, &mut dest, amount)
                .ok_or("destination cannot accept fluid")?;
            return Ok(Job {
                source,
                target,
                source_target: initial - f64::from(amount),
                pour: Some(ItemPour { started: 0, initial }),
                duration: (amount.max(6.0) * 7.0 * nec_proto::timed_action::DURATION_UNIT_MS as f32) as i64,
            });
        }
        let amount = Argument::named(&args, "amount")
            .and_then(Argument::number)
            .filter(|value| value.is_finite() && *value > 0.0 && *value <= f32::MAX as f64)
            .ok_or("invalid transfer amount")? as f32;
        // Bound the timer by the largest request the stock UI could select for
        // these capacities, even if the contents changed after selection.
        let maximum = fluid.capacity().min(dest.capacity());
        let rounded_maximum = (maximum * 100.0).round() / 100.0;
        if amount > maximum.max(rounded_maximum) {
            return Err("amount exceeds the vessel capacities");
        }
        // Lua computes the target and the final difference as doubles before
        // handing the result back to FluidContainer.Transfer as a float.
        let source_target = f64::from(fluid.amount()) - f64::from(amount);
        let possible = transferable_amount(&fluid, &dest, amount);
        self.transfer_fluid(&mut fluid, &mut dest, possible)
            .ok_or("destination cannot accept fluid")?;
        Ok(Job {
            source,
            target,
            source_target,
            pour: None,
            duration: ((amount * 40.0).max(20.0) * 20.0).round() as i64,
        })
    }

    // ISAddFluidFromItemAction schedules addFluid every 100 real ms.
    // Recompute the cumulative goal, so a late tick or storage retry
    // never repeats a withdrawal. Cancellation retains committed steps.
    pub(in crate::game) fn advance_item_pour(
        &mut self, actor: i16, job: &Job, now: u64,
    ) -> Option<Result<Option<u64>, Reject>> {
        let pour = job.pour.as_ref()?;
        let duration = job.duration.max(0) as u64;
        let elapsed = now.saturating_sub(pour.started);
        if elapsed >= duration {
            return Some(self.finish_fluid_transfer(actor, job).map(|()| None));
        }
        let progress = elapsed as f64 / duration as f64;
        let mut step = job.clone();
        step.source_target = pour.initial - (pour.initial - job.source_target) * progress;
        Some(self.finish_fluid_transfer(actor, &step)
            .map(|()| Some(FLUID_STEP_MS.min(duration - elapsed))))
    }

    // Dedicated NetTimedAction skips Lua update(). ISFluidTransferAction
    // moves the remaining difference only in complete(), unlike emptying.
    pub(in crate::game) fn finish_fluid_transfer(
        &mut self,
        actor: i16,
        job: &Job,
    ) -> Result<(), Reject> {
        if !self.medical_range(actor, actor) {
            return Err(refused("fluid transfer actor unavailable"));
        }
        let mut from = self
            .transfer_source_fluid(actor, &job.source)
            .map_err(refused)?;
        let mut to = self
            .transfer_source_fluid(actor, &job.target)
            .map_err(refused)?;
        if job.pour.is_some() && !from.can_player_empty() {
            return Err(refused("cannot pour from this vessel"));
        }
        if !self.fluid_blend_allowed(&from, &to) {
            return Err(refused("fluids cannot be mixed"));
        }
        let remaining = (f64::from(from.amount()) - job.source_target) as f32;
        let amount = transferable_amount(&from, &to, remaining);
        if amount <= 0.000001 {
            return Ok(());
        }
        self.transfer_fluid(&mut from, &mut to, amount)
            .ok_or_else(|| refused("destination cannot accept fluid"))?;
        let mut updates = Vec::new();
        let mut edits = Vec::new();
        let mut collectors = Vec::new();
        let mut troughs = Vec::new();
        let mut ground = Vec::new();
        for (endpoint, fluid) in [(&job.source, &from), (&job.target, &to)] {
            match endpoint {
                Source::Item(reference, registry) => {
                    let (edit, update) = self.fluid_item_edit(actor, reference, *registry, fluid)?;
                    edits.push(edit);
                    updates.push(update);
                }
                Source::Ground(object, id, registry) => {
                    let (edit, packet) = self.ground_fluid_edit(actor, *object, *id, *registry, fluid)?;
                    edits.push(edit);
                    ground.push(packet);
                }
                Source::Trough(object, host) => troughs.push((*object, *host, fluid)),
                Source::Collector(object, id) => collectors.push((
                    (object.x, object.y, i32::from(object.z)),
                    *id,
                    fluid.clone(),
                )),
            }
        }
        if !troughs.is_empty() {
            self.commit_trough_fluids(&troughs, &collectors, &edits)?;
        } else if collectors.is_empty() {
            self.inventory.apply_item_edits(&edits, Vec::new())?;
        } else {
            self.commit_collector_fluids(&collectors, &edits)?;
        }
        for packet in ground {
            self.announce_m8_square((packet.x, packet.y, packet.z), PacketType::SyncIsoObject, packet.encode());
        }
        for (packet, data) in updates {
            self.push(Target::Player(actor), packet, data);
        }
        self.sync_carry_change(actor);
        Ok(())
    }

    fn fluid_item_edit(
        &mut self,
        actor: i16,
        reference: &ItemRef,
        registry: i16,
        fluid: &FluidContainer,
    ) -> Result<(ItemEdit, (PacketType, Vec<u8>)), Reject> {
        let item = self
            .own_inventory_item(actor, &reference.container, reference.id)
            .filter(|item| item.registry_id() == registry)
            .ok_or_else(|| refused("fluid container moved or replaced"))?;
        let updated = fluid.write_item(&item)
            .ok_or_else(|| refused("fluid update failed"))?;
        let script = &self.inventory.catalog().info(registry)
            .ok_or_else(|| refused("unknown fluid container"))?.script;
        let update = consumption::fluid_item_update(actor, &reference.container, &updated, script, fluid);
        Ok((consumption::edited(reference.clone(), updated), update))
    }

    pub(in crate::game) fn prepare_fluid_empty(
        &mut self,
        actor: i16,
        request: &TimedRequest,
    ) -> Result<EmptyJob, &'static str> {
        let args = arguments(&request.arguments).map_err(|_| "invalid fluid empty arguments")?;
        if !matches!(Argument::named(&args, "character"), Some(Argument::Player(id, 0)) if self.wire_player_is(actor, *id))
            || !self.medical_range(actor, actor)
        {
            return Err("invalid fluid empty actor");
        }
        let target = match Argument::named(&args, "containerObject") {
            Some(Argument::Object(object)) => self.world_fluid_source(actor, *object)?,
            Some(Argument::Resource(..)) => return Err("fluid entity resources are not modeled"),
            value => self.fluid_item_source(actor, value)?,
        };
        if self.timed.iter().any(|action| match &action.effect {
            Effect::FluidEmpty(job) => job.target == target,
            Effect::FluidTransfer(job) => job.source == target || job.target == target,
            Effect::EmptyCollector(job) => matches!(&target,
                Source::Collector(object, id)
                    if job.targets((object.x, object.y, i32::from(object.z)), *id)),
            Effect::Animal(job) => matches!(&target, Source::Trough(object, _)
                if job.targets_trough(*object)),
            _ => false,
        }) {
            return Err("fluid container already in use");
        }
        let fluid = self.transfer_source_fluid(actor, &target)?;
        let amount = fluid.reported_amount();
        if !fluid.can_player_empty() || amount <= 0.0 {
            return Err("container cannot be emptied");
        }
        let rate = match &target {
            Source::Item(_, registry) | Source::Ground(_, _, registry) => self.inventory.catalog()
                .info(*registry)
                .and_then(|info| info.script.fluid.as_ref())
                .map_or(1.0, |script| script.transfer_rate),
            _ => 1.0,
        };
        let mut units = f64::from(amount) * 40.0;
        if rate > 0.0 {
            units /= f64::from(rate);
        }
        let duration = (units.max(20.0) as f32 * nec_proto::timed_action::DURATION_UNIT_MS as f32) as i64;
        let started = self.now_ms();
        Ok(EmptyJob {
            target,
            amount,
            started,
            next: started.saturating_add(FLUID_STEP_MS),
            duration,
        })
    }

    fn reachable_trough_fluid(
        &self,
        actor: i16,
        object: ObjectRef,
    ) -> Result<(TroughHost, FluidContainer), &'static str> {
        let at = (object.x, object.y, i32::from(object.z));
        if !self.near_site(actor, at, 2.75) || !self.house_interaction_allowed(actor, at.0, at.1) {
            return Err("feeding trough is out of reach");
        }
        self.trough_fluid(object).ok_or("target has no modeled world fluid")
    }

    pub(in crate::game) fn tick_fluid_empty(&mut self, now: u64) {
        let mut index = 0;
        while index < self.timed.len() {
            let action = &self.timed[index];
            let Effect::FluidEmpty(job) = &action.effect else {
                index += 1;
                continue;
            };
            if now < job.next || now >= action.due_ms {
                index += 1;
                continue;
            }
            let actor = action.online_id;
            let job = job.clone();
            match self.advance_fluid_empty(actor, &job, now, false) {
                Ok(()) => {
                    let Effect::FluidEmpty(job) = &mut self.timed[index].effect else {
                        unreachable!()
                    };
                    job.next = now.saturating_add(FLUID_STEP_MS);
                    index += 1;
                }
                Err(_) => {
                    let action = self.timed.remove(index);
                    self.push(Target::Player(actor), PacketType::NetTimedAction,
                        NetTimedAction::reject(action.id, actor).encode());
                }
            }
        }
    }

    pub(in crate::game) fn advance_fluid_empty(
        &mut self,
        actor: i16,
        job: &EmptyJob,
        now: u64,
        completing: bool,
    ) -> Result<(), Reject> {
        if !self.medical_range(actor, actor) {
            return Err(refused("fluid empty actor unavailable"));
        }
        let mut fluid = self.transfer_source_fluid(actor, &job.target).map_err(refused)?;
        if !fluid.can_player_empty() {
            return Err(refused("container can no longer be emptied"));
        }
        let progress = if completing {
            1.0
        } else {
            now.saturating_sub(job.started) as f32 / job.duration.max(1) as f32
        };
        let remaining = f64::from(job.amount) * (1.0 - f64::from(progress.clamp(0.0, 1.0)));
        // Other world consumers can draw from a vessel between animation events.
        // Emptying must not restore liquid that was already removed.
        fluid.adjust_amount((remaining as f32).min(fluid.reported_amount()))
            .ok_or_else(|| refused("invalid fluid amount"))?;
        match &job.target {
            Source::Item(reference, registry) => {
                let (edit, (packet, data)) = self.fluid_item_edit(actor, reference, *registry, &fluid)?;
                self.inventory.apply_item_edits(&[edit], Vec::new())?;
                // IngameState runs AnimEventEmulator before ActionManager.
                // A due emptyFluid event and complete() both sync zero on
                // that frame. Persist once before publishing either packet.
                if completing && now >= job.next {
                    self.push(Target::Player(actor), packet, data.clone());
                }
                self.push(Target::Player(actor), packet, data);
                self.sync_carry_change(actor);
                Ok(())
            }
            Source::Ground(object, id, registry) => {
                let (edit, packet) = self.ground_fluid_edit(actor, *object, *id, *registry, &fluid)?;
                self.inventory.apply_item_edits(&[edit], Vec::new())?;
                self.announce_m8_square((packet.x, packet.y, packet.z), PacketType::SyncIsoObject, packet.encode());
                Ok(())
            }
            Source::Collector(object, id) => self.commit_collector_fluids(
                &[((object.x, object.y, i32::from(object.z)), *id, fluid)], &[],
            ),
            Source::Trough(object, host) => self.commit_trough_fluids(&[(*object, *host, &fluid)], &[], &[]),
        }
    }
}
