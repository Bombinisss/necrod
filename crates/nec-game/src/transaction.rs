//! `ItemTransaction` (120) as the server sees it.
//!
//! **Who does what**, from `TransactionManager` and `ItemTransactionPacket`
//! (this corrects `docs/M4-PERSISTENCE.md` section 4, which had the client
//! sending `Done`):
//!
//! 1. The client sends `Request`.
//! 2. The server checks it. If it is consistent the server answers `Accept`
//!    (with a duration) and queues it; if not, `Reject`.
//! 3. When the duration has passed **the server** carries the move out, writes it,
//!    sends the item changes, and then sends `Done` to the client. The client
//!    never sends `Accept` or `Done`; it sends `Reject` only to cancel.
//!
//! So until the timer fires nothing has been applied, and a client that
//! disconnects in the meantime leaves nothing to roll back: its queued
//! transactions are simply dropped.

use nec_persist::StoreWrite;
use nec_proto::inventory::{ItemTransaction, TransactionEntry, TransactionState};

use crate::inventory::{Inventory, ItemCatalog, Move, Notice, Reject};
use nec_proto::item::ItemRecord;

/// Actor state used by stock Transaction.getDuration at request time.
#[derive(Clone, Copy, Default)]
pub struct TransferTiming {
    pub instant: bool,
    pub dextrous: bool,
    pub all_thumbs: bool,
    pub awkward_gloves: bool,
}

impl TransferTiming {
    pub fn multiplier(self) -> f32 {
        if self.instant {
            return 0.0;
        }
        let speed = if self.dextrous { 0.5 } else { 1.0 };
        if self.all_thumbs || self.awkward_gloves { speed * 2.0 } else { speed }
    }
}

/// Identifies a connection to the transaction queue.
pub type Owner = u64;

#[derive(Debug, Clone)]
pub struct Pending {
    owner: Owner,
    id: i8,
    due_ms: u64,
    packet: ItemTransaction,
    moves: Vec<Move>,
}

impl Pending {
    /// Resolve ordinary player drops at completion. Keep the original
    /// transaction envelope intact for the client's Done response.
    pub fn prepare_floor_drops(
        &mut self,
        mut offset: impl FnMut((i32, i32, i32)) -> (f32, f32, f32),
    ) {
        use nec_proto::inventory::ContainerId;
        for entry in &mut self.moves {
            if let (ContainerId::PlayerInventory { .. }, ContainerId::Floor { x, y, z, squares }) =
                (&entry.source, &entry.destination)
            {
                let (x, y) = squares.first().copied().unwrap_or((*x, *y));
                entry.offset.get_or_insert_with(|| offset((x, y, i32::from(*z))));
            }
        }
    }

    pub fn owner(&self) -> Owner {
        self.owner
    }

    pub fn packet(&self) -> &ItemTransaction {
        &self.packet
    }
}

/// What to send back, and what the move changed.
#[derive(Debug, Clone, PartialEq)]
pub struct Finished {
    pub owner: Owner,
    /// `Done`, or `Reject` if the move could no longer be made.
    pub reply: ItemTransaction,
    pub notices: Vec<Notice>,
}

/// Per-player TransactionManager.LightweightData. The counter changes
/// when quoting a request. Only a committed move refreshes the clock.
#[derive(Debug, Default)]
struct Lightweight {
    last_type: Option<i16>,
    last_ms: Option<u64>,
    count: u8,
}

impl Lightweight {
    fn free_pickup(&mut self, registry: i16, now: u64) -> bool {
        if self.last_ms.is_some_and(|last| now.saturating_sub(last) >= 2000) {
            return false;
        }
        if self.last_type == Some(registry) && self.count < 19 {
            self.count += 1;
            return true;
        }
        self.count = 0;
        self.last_type = None;
        false
    }

    fn completed(&mut self, registry: i16, now: u64) {
        if self.last_type != Some(registry) {
            self.count = 0;
        }
        self.last_type = Some(registry);
        self.last_ms = Some(now);
    }
}

#[derive(Debug, Default)]
pub struct Transactions {
    pending: Vec<Pending>,
    lightweight: std::collections::HashMap<Owner, Lightweight>,
}

impl Transactions {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn pending(&self) -> usize {
        self.pending.len()
    }

    /// `ItemTransactionPacket.processServer` for a `Request`: validate, and either
    /// queue and `Accept` or `Reject`. **Nothing is written here.**
    pub fn request(
        &mut self,
        inventory: &mut Inventory,
        owner: Owner,
        now_ms: u64,
        packet: ItemTransaction,
    ) -> ItemTransaction {
        self.request_with_timing(inventory, owner, now_ms, packet, TransferTiming::default())
    }

    pub fn request_with_timing(
        &mut self,
        inventory: &mut Inventory,
        owner: Owner,
        now_ms: u64,
        packet: ItemTransaction,
        timing: TransferTiming,
    ) -> ItemTransaction {
        if packet.state != TransactionState::Request || packet.entries.is_empty() {
            return reject(packet.id);
        }
        // A transaction number already in use by this client is not a new one.
        if self
            .pending
            .iter()
            .any(|pending| pending.owner == owner && pending.id == packet.id)
        {
            return reject(packet.id);
        }
        let moves = moves_of(&packet.entries, packet.offset);
        let others: Vec<Move> = self
            .pending
            .iter()
            .flat_map(|pending| pending.moves.iter().cloned())
            .collect();
        // Every entry must pass; the dry run applies them in order to copies.
        if let Err(reason) = inventory.apply(&moves, &others, false) {
            eprintln!("m4: transaction {} rejected: {reason:?}", packet.id);
            return reject(packet.id);
        }
        let duration = duration_ms(
            inventory, &moves, timing, self.lightweight.entry(owner).or_default(), now_ms,
        );
        let mut accepted = packet.clone();
        accepted.state = TransactionState::Accept;
        accepted.duration = Some(duration as i64);
        self.pending.push(Pending {
            owner,
            id: packet.id,
            due_ms: now_ms + duration,
            packet: accepted.clone(),
            moves,
        });
        accepted
    }

    /// The client cancelled (it sent `Reject`): forget the transaction.
    pub fn cancel(&mut self, owner: Owner, id: i8) {
        self.pending
            .retain(|pending| !(pending.owner == owner && pending.id == id));
    }

    /// The client is gone. Nothing was applied, so dropping its transactions is
    /// the whole rollback. Returns how many were dropped.
    pub fn disconnect(&mut self, owner: Owner) -> usize {
        self.lightweight.remove(&owner);
        let before = self.pending.len();
        self.pending.retain(|pending| pending.owner != owner);
        before - self.pending.len()
    }

    pub fn vehicle_removed(&mut self, id: i16) -> Vec<(Owner, ItemTransaction)> {
        use nec_proto::inventory::ContainerId;
        let removed = |c: &ContainerId| matches!(c,
            ContainerId::Vehicle { vehicle, .. } | ContainerId::ObjectInVehicle { vehicle, .. }
                if *vehicle == id);
        self.pending
            .extract_if(.., |p| p.moves.iter().any(|m| removed(&m.source) || removed(&m.destination)))
            .map(|p| (p.owner, reject(p.id)))
            .collect()
    }

    /// Corpses use object-list indices, so removing one invalidates pending moves
    /// involving that body or a later body on the same square.
    pub fn corpse_removed(
        &mut self,
        square: nec_persist::CorpseSquare,
    ) -> Vec<(Owner, ItemTransaction)> {
        let uses_shifted_index = |id: &nec_proto::inventory::ContainerId| {
            matches!(id, nec_proto::inventory::ContainerId::DeadBody { x, y, z, index }
                if (*x, *y, i32::from(*z)) == (square.x, square.y, square.z) && *index >= square.index)
        };
        self.pending
            .extract_if(.., |pending| {
                pending.moves.iter().any(|item| {
                    uses_shifted_index(&item.source) || uses_shifted_index(&item.destination)
                })
            })
            .map(|pending| (pending.owner, reject(pending.id)))
            .collect()
    }

    pub fn objects_replaced(
        &mut self,
        at: (i32, i32, i32),
        indices: &[usize],
    ) -> Vec<(Owner, ItemTransaction)> {
        self.invalidate_object_access(at, |index| indices.contains(&index))
    }

    pub fn object_removed(
        &mut self,
        at: (i32, i32, i32),
        removed: usize,
    ) -> Vec<(Owner, ItemTransaction)> {
        self.invalidate_object_access(at, |index| index >= removed)
    }

    fn invalidate_object_access(
        &mut self,
        at: (i32, i32, i32),
        contains: impl Fn(usize) -> bool,
    ) -> Vec<(Owner, ItemTransaction)> {
        let replaced = |id: &nec_proto::inventory::ContainerId| {
            matches!(id, nec_proto::inventory::ContainerId::ObjectContainer { x, y, z, index, .. }
                if (*x, *y, i32::from(*z)) == at && *index >= 0 && contains(*index as usize))
        };
        self.pending
            .extract_if(.., |pending| {
                pending
                    .moves
                    .iter()
                    .any(|item| replaced(&item.source) || replaced(&item.destination))
            })
            .map(|pending| (pending.owner, reject(pending.id)))
            .collect()
    }

    /// Carry out every accepted transaction whose time has come
    /// (`TransactionManager.update`). Each is re-checked against the state it now
    /// finds, applied and written as one batch; a transaction that no longer holds
    /// is rejected and changes nothing.
    pub fn due(&mut self, inventory: &mut Inventory, now_ms: u64) -> Vec<Finished> {
        self.due_if(inventory, now_ms, |_, _| true)
    }

    pub fn due_if(
        &mut self,
        inventory: &mut Inventory,
        now_ms: u64,
        allowed: impl Fn(Owner, &ItemTransaction) -> bool,
    ) -> Vec<Finished> {
        std::iter::from_fn(|| {
            let pending = self.take_due(now_ms)?;
            let valid = allowed(pending.owner, &pending.packet);
            Some(self.finish(inventory, pending, valid, Vec::new(), now_ms))
        })
        .collect()
    }

    /// Take one due transaction so its caller can derive dependent state after
    /// every preceding commit, even if several moves are due on the same tick.
    pub fn take_due(&mut self, now_ms: u64) -> Option<Pending> {
        let index = self.pending.iter().position(|item| item.due_ms <= now_ms)?;
        Some(self.pending.remove(index))
    }

    pub fn finish(
        &mut self,
        inventory: &mut Inventory,
        pending: Pending,
        allowed: bool,
        records: Vec<StoreWrite>,
        now_ms: u64,
    ) -> Finished {
        self.finish_with_item_update(inventory, pending, allowed, records, now_ms, |_, _, _, _| Ok(()))
    }

    pub fn finish_with_item_update(
        &mut self,
        inventory: &mut Inventory,
        mut pending: Pending,
        allowed: bool,
        records: Vec<StoreWrite>,
        now_ms: u64,
        update_item: impl FnMut(
            &Move,
            &mut ItemRecord,
            &ItemCatalog,
            Option<[i32; 3]>,
        ) -> Result<(), Reject>,
    ) -> Finished {
        if allowed {
            let others: Vec<Move> = self
                .pending
                .iter()
                .flat_map(|other| other.moves.iter().cloned())
                .collect();
            match inventory.commit_moves(&pending.moves, &others, records, update_item) {
                Ok(notices) => {
                    use nec_proto::inventory::ContainerId;
                    // Ordinary player drops take the early Lua branch in
                    // Transaction.updateItem and do not prime the next pickup.
                    for notice in &notices {
                        if let crate::inventory::Change::Add { items, .. } = &notice.change {
                            for item in items {
                                self.lightweight.entry(pending.owner).or_default()
                                    .completed(item.registry_id(), now_ms);
                            }
                        }
                    }
                    // Transaction.updateItem clears ground sources when moving into
                    // storage. By Done the client has already applied the removal.
                    for entry in &mut pending.packet.entries {
                        if matches!(
                            entry.source,
                            ContainerId::WorldObject { .. } | ContainerId::Floor { .. }
                        ) && !matches!(entry.destination, ContainerId::Floor { .. })
                        {
                            entry.source = ContainerId::Undefined;
                        }
                    }
                    pending.packet.state = TransactionState::Done;
                    return Finished {
                        owner: pending.owner,
                        reply: pending.packet,
                        notices,
                    };
                }
                Err(reason) => eprintln!(
                    "m4: transaction {} failed at commit: {reason:?}",
                    pending.id
                ),
            }
        }
        Finished {
            owner: pending.owner,
            reply: reject(pending.id),
            notices: Vec::new(),
        }
    }
}

fn reject(id: i8) -> ItemTransaction {
    ItemTransaction {
        id,
        state: TransactionState::Reject,
        player: -1,
        entries: Vec::new(),
        extra: None,
        direction: None,
        duration: None,
        offset: None,
    }
}

fn moves_of(entries: &[TransactionEntry], offset: Option<(f32, f32, f32)>) -> Vec<Move> {
    entries
        .iter()
        .map(|entry| Move {
            item_id: entry.item_id,
            source: entry.source.clone(),
            destination: entry.destination.clone(),
            offset,
        })
        .collect()
}

/// How long the client's action takes, in milliseconds
/// Stock base route and weight contribution. The longest entry decides,
/// and a tick is 20 ms.
fn duration_ms(
    inventory: &mut Inventory,
    moves: &[Move],
    timing: TransferTiming,
    history: &mut Lightweight,
    now_ms: u64,
) -> u64 {
    if timing.instant {
        return 0;
    }
    use nec_proto::inventory::ContainerId::{InventoryContainer, PlayerInventory};
    let mut longest = 0.0f32;
    for entry in moves {
        let source_is_character = matches!(
            entry.source,
            PlayerInventory { .. } | InventoryContainer { .. }
        );
        let destination_is_character = matches!(
            entry.destination,
            PlayerInventory { .. } | InventoryContainer { .. }
        );
        let source_is_main = matches!(entry.source, PlayerInventory { .. });
        let mut ticks = if (source_is_main && !destination_is_character)
            || (!source_is_character && destination_is_character)
        {
            50.0
        } else {
            120.0
        };
        if entry.item_id == -1 && matches!(entry.source, nec_proto::inventory::ContainerId::WorldObject { .. }) {
            // getItemWithID(-1) finds no item, so keep the unscaled route time.
            if inventory.light_world_type(entry).is_some_and(|id| history.free_pickup(id, now_ms)) {
                continue;
            }
        } else {
            ticks *= inventory.moved_weight(entry).min(3.0);
        }
        if source_is_main && matches!(entry.destination, InventoryContainer { .. }) {
            ticks *= inventory.bag_fill_fraction(&entry.destination).unwrap_or(1.0).max(0.4);
        }
        if matches!(entry.destination, nec_proto::inventory::ContainerId::Floor { .. }) {
            if source_is_main {
                ticks *= 0.1;
            } else if !source_is_character {
                ticks *= 0.2;
            }
        }
        longest = longest.max(ticks * timing.multiplier());
    }
    (longest * 20.0) as u64
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fixtures::*;
    use nec_proto::inventory::ContainerId;

    fn request(id: i8, entries: Vec<TransactionEntry>) -> ItemTransaction {
        ItemTransaction {
            id,
            state: TransactionState::Request,
            player: 1,
            entries,
            extra: None,
            direction: None,
            duration: None,
            offset: None,
        }
    }

    fn take(item_id: i32) -> TransactionEntry {
        TransactionEntry {
            item_id,
            source: crate_id(0),
            destination: ContainerId::PlayerInventory { player: 1 },
        }
    }

    #[test]
    fn vehicle_removed_cancels_both_directions_but_keeps_other_cars() {
        let mut tx = Transactions::default();
        for id in 1..=3 {
            let mut item = take(17);
            item.source = if id == 1 {
                ContainerId::ObjectInVehicle {
                    x: 10, y: 10, z: 0, vehicle: 7, part: 0, world_item_id: 3,
                }
            } else {
                ContainerId::Vehicle {
                    x: 10, y: 10, z: 0, vehicle: if id == 2 { 7 } else { 8 }, part: 0,
                }
            };
            if id == 2 {
                std::mem::swap(&mut item.source, &mut item.destination);
            }
            let packet = request(id, vec![item]);
            tx.pending.push(Pending {
                owner: 1, id, due_ms: 10, moves: moves_of(&packet.entries, None), packet,
            });
        }
        let rejected = tx.vehicle_removed(7);
        assert_eq!(rejected.len(), 2);
        assert!(rejected.iter().all(|(_, p)| p.state == TransactionState::Reject));
        assert_eq!(tx.pending(), 1);
        assert_eq!(tx.pending[0].id, 3);
    }

    #[test]
    fn floor_transfer_timing_uses_stock_source_and_actor_factors() {
        let normal = TransferTiming::default();
        for (timing, ms) in [
            (normal, 150),
            (TransferTiming { dextrous: true, ..normal }, 75),
            (TransferTiming { all_thumbs: true, ..normal }, 300),
            (TransferTiming { awkward_gloves: true, ..normal }, 300),
            (TransferTiming { all_thumbs: true, awkward_gloves: true, ..normal }, 300),
            (TransferTiming { dextrous: true, awkward_gloves: true, ..normal }, 150),
            (TransferTiming { instant: true, ..normal }, 0),
        ] {
            let mut world = World::new();
            let item_id = world.give_player(plain(28, 0).with_custom_weight(1.5).unwrap());
            let mut manager = Transactions::new();
            let drop = TransactionEntry {
                item_id,
                source: ContainerId::PlayerInventory { player: 1 },
                destination: ContainerId::Floor { x: 10, y: 10, z: 0, squares: vec![] },
            };
            let reply = manager.request_with_timing(
                &mut world.inventory, 1, 1000, request(1, vec![drop]), timing,
            );
            assert_eq!(reply.duration, Some(ms));
            let deadline = 1000 + ms as u64;
            assert!(manager.due(&mut world.inventory, deadline - 1).is_empty());
            assert_eq!(manager.due(&mut world.inventory, deadline)[0].reply.state, TransactionState::Done);
        }

        let mut world = World::new();
        let bag = world.give_player(bag_item(1, 10));
        let floor = ContainerId::Floor { x: 10, y: 10, z: 0, squares: vec![] };
        let from_bag = Move {
            item_id: world.put_in_player_bag(bag, plain(7, 0)),
            source: ContainerId::InventoryContainer { player: 1, world_item_id: bag },
            destination: floor.clone(), offset: None,
        };
        let from_crate = Move {
            item_id: world.put_in_crate(0, plain(7, 0)), source: crate_id(0),
            destination: floor, offset: None,
        };
        assert_eq!(duration_ms(&mut world.inventory, &[from_crate], normal, &mut Lightweight::default(), 0), 480);
        assert_eq!(duration_ms(&mut world.inventory, &[from_bag], normal, &mut Lightweight::default(), 0), 2400);
    }

    #[test]
    fn grouped_light_items_use_pre_transfer_bag_fill_and_cancel_together() {
        for (loaded, expected) in [(0, 48), (6, 72)] {
            let mut world = World::new();
            let bag = world.give_player(bag_item(1, 10));
            for _ in 0..loaded {
                world.put_in_player_bag(bag, plain(7, 0));
            }
            let original = world.bag_ids(bag);
            let entries: Vec<_> = (0..20).map(|_| TransactionEntry {
                item_id: world.give_player(plain(28, 0).with_custom_weight(0.05).unwrap()),
                source: ContainerId::PlayerInventory { player: 1 },
                destination: ContainerId::InventoryContainer { player: 1, world_item_id: bag },
            }).collect();
            let before = world.player_ids();
            let mut manager = Transactions::new();
            let reply = manager.request(&mut world.inventory, 1, 0, request(1, entries.clone()));
            assert_eq!(reply.state, TransactionState::Accept);
            assert_eq!(reply.duration, Some(expected));
            manager.cancel(1, 1);
            assert!(manager.due(&mut world.inventory, 1000).is_empty());
            assert_eq!(world.player_ids(), before);
            assert_eq!(world.bag_ids(bag), original);
            let retry = manager.request(&mut world.inventory, 1, 1000, request(2, entries));
            assert_eq!(retry.duration, Some(expected));
            assert_eq!(manager.due(&mut world.inventory, 2000)[0].reply.state, TransactionState::Done);
            assert_eq!(world.bag_ids(bag).len(), original.len() + 20);
        }
    }

    #[test]
    fn ordinary_transfer_between_world_containers_uses_the_stock_base_time() {
        let mut world = World::new();
        let item = world.put_in_crate(0, plain(7, 0));
        let mut manager = Transactions::new();
        let transfer = TransactionEntry {
            item_id: item,
            source: crate_id(0),
            destination: crate_id(1),
        };
        let reply = manager.request(&mut world.inventory, 1, 1_000, request(5, vec![transfer]));
        assert_eq!(reply.state, TransactionState::Accept);
        assert_eq!(reply.duration, Some(2400));
        assert!(manager.due(&mut world.inventory, 3399).is_empty());
        assert_eq!(
            manager.due(&mut world.inventory, 3400)[0].reply.state,
            TransactionState::Done
        );
    }

    #[test]
    fn accept_does_not_write_and_the_timer_does() {
        let mut world = World::new();
        let item = world.put_in_crate(0, plain(7, 0));
        let before = world.store_writes();
        let mut manager = Transactions::new();
        let reply = manager.request(&mut world.inventory, 1, 1_000, request(5, vec![take(item)]));
        assert_eq!(reply.state, TransactionState::Accept);
        assert!(reply.duration.unwrap() > 0, "the server sets the duration");
        // Accepted, not applied: the item is still in the crate, and the store has
        // not been written.
        assert_eq!(world.crate_ids(0), [item]);
        assert!(world.player_ids().is_empty());
        assert_eq!(world.store_writes(), before, "Accept writes nothing");
        // Before the due time nothing happens.
        assert!(manager.due(&mut world.inventory, 1_000).is_empty());
        let finished = manager.due(&mut world.inventory, 1_000 + reply.duration.unwrap() as u64);
        assert_eq!(finished.len(), 1);
        assert_eq!(finished[0].reply.state, TransactionState::Done);
        assert_eq!(finished[0].reply.id, 5);
        assert_eq!(world.crate_ids(0), Vec::<i32>::new());
        assert_eq!(world.player_ids(), [item]);
        assert_eq!(
            world.store_writes(),
            before + 1,
            "one batch for the whole move"
        );
        // The client is told item by item, then Done.
        assert_eq!(finished[0].notices.len(), 2);
    }

    #[test]
    fn a_rejected_move_changes_nothing() {
        let mut world = World::new();
        let item = world.put_in_crate(0, plain(7, 0));
        let writes = world.store_writes();
        let mut manager = Transactions::new();
        // An item that is not there.
        let reply = manager.request(&mut world.inventory, 1, 0, request(1, vec![take(item + 1)]));
        assert_eq!(reply.state, TransactionState::Reject);
        assert_eq!(
            reply.encode(),
            [1, 0],
            "a rejection is only the id and the state"
        );
        assert_eq!(world.crate_ids(0), [item]);
        assert_eq!(world.store_writes(), writes);
        assert_eq!(manager.pending(), 0);
    }

    #[test]
    fn one_bad_entry_rejects_the_whole_transaction() {
        let mut world = World::new();
        let a = world.put_in_crate(0, plain(7, 0));
        let mut manager = Transactions::new();
        let reply = manager.request(
            &mut world.inventory,
            1,
            0,
            request(2, vec![take(a), take(a + 99)]),
        );
        assert_eq!(reply.state, TransactionState::Reject);
        assert_eq!(
            world.crate_ids(0),
            [a],
            "the valid first entry did not move"
        );
    }

    #[test]
    fn a_disconnect_after_accept_leaves_nothing_half_applied() {
        let mut world = World::new();
        let item = world.put_in_crate(0, plain(7, 0));
        let mut manager = Transactions::new();
        let reply = manager.request(&mut world.inventory, 1, 0, request(3, vec![take(item)]));
        assert_eq!(reply.state, TransactionState::Accept);
        assert_eq!(manager.disconnect(1), 1);
        world.inventory.player_left(1);
        let finished = manager.due(&mut world.inventory, 1_000_000);
        assert!(finished.is_empty());
        assert_eq!(world.crate_ids(0), [item], "still in the crate");
        // Reconnecting shows an empty inventory and the crate as it was.
        world.inventory.player_joined(1, "bob", 0);
        assert!(world.player_ids().is_empty());
    }

    #[test]
    fn a_client_cancel_drops_the_transaction() {
        let mut world = World::new();
        let item = world.put_in_crate(0, plain(7, 0));
        let mut manager = Transactions::new();
        manager.request(&mut world.inventory, 1, 0, request(4, vec![take(item)]));
        manager.cancel(1, 4);
        assert!(manager.due(&mut world.inventory, 1_000_000).is_empty());
        assert_eq!(world.crate_ids(0), [item]);
    }

    #[test]
    fn two_players_cannot_both_take_the_same_item() {
        let mut world = World::new();
        world.inventory.player_joined(2, "alice", 0);
        let item = world.put_in_crate(0, plain(7, 0));
        let mut manager = Transactions::new();
        let first = manager.request(&mut world.inventory, 1, 0, request(1, vec![take(item)]));
        assert_eq!(first.state, TransactionState::Accept);
        let mut second_entry = take(item);
        second_entry.destination = ContainerId::PlayerInventory { player: 2 };
        let mut second = request(1, vec![second_entry]);
        second.player = 2;
        let reply = manager.request(&mut world.inventory, 2, 0, second);
        assert_eq!(
            reply.state,
            TransactionState::Reject,
            "the item is already being moved"
        );
        let finished = manager.due(&mut world.inventory, 1_000_000);
        assert_eq!(finished.len(), 1);
        assert_eq!(world.player_ids(), [item]);
    }

    #[test]
    fn a_transaction_that_stopped_holding_is_rejected_at_commit() {
        let mut world = World::new();
        let item = world.put_in_crate(0, plain(7, 0));
        let mut manager = Transactions::new();
        manager.request(&mut world.inventory, 1, 0, request(1, vec![take(item)]));
        // Someone else empties the crate in the meantime (an admin, a script).
        world.remove_from_crate(0, item);
        let finished = manager.due(&mut world.inventory, 1_000_000);
        assert_eq!(finished[0].reply.state, TransactionState::Reject);
        assert!(finished[0].notices.is_empty());
        assert!(world.player_ids().is_empty(), "nothing was duplicated");
    }

    #[test]
    fn an_accepted_move_survives_a_restart_exactly_once() {
        let mut world = World::persistent("restart");
        let item = world.put_in_crate(0, plain(7, 0));
        let mut manager = Transactions::new();
        let reply = manager.request(&mut world.inventory, 1, 0, request(1, vec![take(item)]));
        manager.due(&mut world.inventory, reply.duration.unwrap() as u64);
        let mut world = world.restart();
        assert_eq!(world.crate_ids(0), Vec::<i32>::new(), "not in the crate");
        assert_eq!(world.player_ids(), [item], "in the inventory, once");
        // A second restart changes nothing.
        let mut world = world.restart();
        assert_eq!(world.player_ids(), [item]);
        assert_eq!(world.crate_ids(0), Vec::<i32>::new());
    }

    #[test]
    fn a_rejected_move_is_not_on_disk_either() {
        let mut world = World::persistent("rejected");
        let item = world.put_in_crate(0, plain(7, 0));
        let mut manager = Transactions::new();
        manager.request(&mut world.inventory, 1, 0, request(1, vec![take(item + 5)]));
        manager.due(&mut world.inventory, 1_000_000);
        let mut world = world.restart();
        assert_eq!(world.crate_ids(0), [item]);
        assert!(world.player_ids().is_empty());
    }

    #[test]
    fn a_bag_cannot_be_put_inside_itself() {
        let mut world = World::new();
        let bag = world.give_player(bag_item(1, 10));
        let mut manager = Transactions::new();
        let into_itself = TransactionEntry {
            item_id: bag,
            source: ContainerId::PlayerInventory { player: 1 },
            destination: ContainerId::InventoryContainer {
                player: 1,
                world_item_id: bag,
            },
        };
        let reply = manager.request(&mut world.inventory, 1, 0, request(1, vec![into_itself]));
        assert_eq!(reply.state, TransactionState::Reject);
    }

    #[test]
    fn a_bag_cannot_go_into_its_own_pocket() {
        let mut world = World::new();
        let outer = world.give_player(bag_item(1, 10));
        let inner = world.put_in_player_bag(outer, bag_item(2, 5));
        let mut manager = Transactions::new();
        let entry = TransactionEntry {
            item_id: outer,
            source: ContainerId::PlayerInventory { player: 1 },
            destination: ContainerId::InventoryContainer {
                player: 1,
                world_item_id: inner,
            },
        };
        let reply = manager.request(&mut world.inventory, 1, 0, request(1, vec![entry]));
        assert_eq!(reply.state, TransactionState::Reject);
    }

    #[test]
    fn items_move_in_and_out_of_a_bag_and_the_contents_are_kept() {
        let mut world = World::new();
        let bag = world.give_player(bag_item(1, 10));
        let item = world.put_in_crate(0, plain(7, 0));
        let mut manager = Transactions::new();
        let into_bag = TransactionEntry {
            item_id: item,
            source: crate_id(0),
            destination: ContainerId::InventoryContainer {
                player: 1,
                world_item_id: bag,
            },
        };
        let reply = manager.request(&mut world.inventory, 1, 0, request(1, vec![into_bag]));
        assert_eq!(reply.state, TransactionState::Accept);
        manager.due(&mut world.inventory, 1_000_000);
        assert_eq!(world.bag_ids(bag), [item]);
        // Moving the bag itself carries what is in it.
        let bag_to_crate = TransactionEntry {
            item_id: bag,
            source: ContainerId::PlayerInventory { player: 1 },
            destination: crate_id(0),
        };
        manager.request(
            &mut world.inventory,
            1,
            2_000_000,
            request(2, vec![bag_to_crate]),
        );
        manager.due(&mut world.inventory, 4_000_000);
        assert_eq!(world.crate_ids(0), [bag]);
        assert!(world.player_ids().is_empty());
    }

    #[test]
    fn a_full_container_refuses_and_a_roomy_one_accepts() {
        let mut world = World::new();
        // Item 8 weighs 40: a crate of capacity 50 holds one, not two.
        world.put_in_crate(1, plain(8, 0));
        let second = world.give_player(plain(8, 0));
        let mut manager = Transactions::new();
        let put = |item, crate_number| TransactionEntry {
            item_id: item,
            source: ContainerId::PlayerInventory { player: 1 },
            destination: crate_id(crate_number),
        };
        let reply = manager.request(&mut world.inventory, 1, 0, request(1, vec![put(second, 1)]));
        assert_eq!(reply.state, TransactionState::Reject, "40 + 40 > 50");
        let reply = manager.request(&mut world.inventory, 1, 0, request(2, vec![put(second, 2)]));
        assert_eq!(
            reply.state,
            TransactionState::Accept,
            "an empty crate has room"
        );
    }

    #[test]
    fn a_nested_loaded_bag_uses_its_full_weight_in_storage() {
        let mut world = World::new();
        world.put_in_crate(1, plain(8, 0)); // 40 of 50 capacity.
        let shell = world.inventory.build_item(25, 82).unwrap();
        let mut inner = shell.bag().unwrap();
        inner.weight_reduction = 80;
        inner.contents.items = vec![plain(8, 83)];
        let inner = shell.with_bag(&inner).unwrap();
        let shell = world.inventory.build_item(25, 84).unwrap();
        let mut outer = shell.bag().unwrap();
        outer.weight_reduction = 80;
        outer.contents.items = vec![inner];
        let bag = world.give_player(shell.with_bag(&outer).unwrap());
        let entry = |n| TransactionEntry {
            item_id: bag,
            source: ContainerId::PlayerInventory { player: 1 },
            destination: crate_id(n),
        };
        let mut manager = Transactions::new();
        let reply = manager.request(&mut world.inventory, 1, 0, request(1, vec![entry(1)]));
        assert_eq!(reply.state, TransactionState::Reject);
        assert_eq!(world.player_ids(), [bag]);
        let reply = manager.request(&mut world.inventory, 1, 0, request(2, vec![entry(2)]));
        assert_eq!(reply.state, TransactionState::Accept);
        assert_eq!(manager.due(&mut world.inventory, 1_000_000)[0].reply.state, TransactionState::Done);
        assert_eq!(world.crate_ids(2), [bag]);
    }

    #[test]
    fn the_ground_is_on_by_default_and_can_be_switched_off() {
        let mut world = World::new();
        world.inventory.set_ground_enabled(false);
        let item = world.give_player(plain(7, 0));
        let drop = TransactionEntry {
            item_id: item,
            source: ContainerId::PlayerInventory { player: 1 },
            destination: ContainerId::Floor {
                x: 10,
                y: 10,
                z: 0,
                squares: Vec::new(),
            },
        };
        let mut manager = Transactions::new();
        let reply = manager.request(&mut world.inventory, 1, 0, request(1, vec![drop.clone()]));
        assert_eq!(reply.state, TransactionState::Reject);
        world.inventory.set_ground_enabled(true);
        let reply = manager.request(&mut world.inventory, 1, 0, request(2, vec![drop]));
        assert_eq!(reply.state, TransactionState::Accept);
        let finished = manager.due(&mut world.inventory, 1_000_000);
        assert_eq!(finished[0].reply.entries, reply.entries);
        assert!(world.player_ids().is_empty());
        // Pick it up again from a one-square floor container.
        let pick = TransactionEntry {
            item_id: item,
            source: ContainerId::Floor {
                x: 10,
                y: 10,
                z: 0,
                squares: Vec::new(),
            },
            destination: ContainerId::PlayerInventory { player: 1 },
        };
        let reply = manager.request(&mut world.inventory, 1, 0, request(3, vec![pick]));
        assert_eq!(reply.state, TransactionState::Accept);
        let finished = manager.due(&mut world.inventory, 1_000_000);
        assert_eq!(finished[0].reply.entries[0].source, ContainerId::Undefined);
        assert_eq!(world.player_ids(), [item]);
    }

    #[test]
    fn same_square_bags_keep_distinct_contents_across_cancel_and_retry() {
        let mut world = World::new();
        let first = world.give_player(bag_item(1, 10));
        let second = world.give_player(bag_item(1, 10));
        let moved = world.put_in_player_bag(first, plain(7, 0));
        let kept = world.put_in_player_bag(second, plain(7, 0));
        let mut manager = Transactions::new();
        let drop = |item_id| TransactionEntry {
            item_id,
            source: ContainerId::PlayerInventory { player: 1 },
            destination: ContainerId::Floor {
                x: 10,
                y: 10,
                z: 0,
                squares: vec![],
            },
        };
        let drops = request(1, vec![drop(first), drop(second)]);
        assert_eq!(
            manager.request(&mut world.inventory, 1, 0, drops).state,
            TransactionState::Accept
        );
        assert_eq!(
            manager.due(&mut world.inventory, 1_000_000)[0].reply.state,
            TransactionState::Done
        );
        let bag = |world_item_id| ContainerId::WorldObject {
            x: 10,
            y: 10,
            z: 0,
            world_item_id,
        };
        let contents = |world: &mut World, id| {
            world
                .inventory
                .items_in(&bag(id))
                .unwrap()
                .iter()
                .map(|r| r.id())
                .collect::<Vec<_>>()
        };
        let transfer = |id| {
            request(
                id,
                vec![TransactionEntry {
                    item_id: moved,
                    source: bag(first),
                    destination: bag(second),
                }],
            )
        };
        let accept = manager.request(&mut world.inventory, 1, 0, transfer(2));
        assert_eq!(accept.state, TransactionState::Accept);
        manager.cancel(1, 2);
        assert!(manager.due(&mut world.inventory, 1_000_000).is_empty());
        assert_eq!(contents(&mut world, first), [moved]);
        assert_eq!(contents(&mut world, second), [kept]);

        let accept = manager.request(&mut world.inventory, 1, 0, transfer(3));
        assert_eq!(accept.state, TransactionState::Accept);
        assert_eq!(accept.entries[0].source, bag(first));
        let done = manager.due(&mut world.inventory, 1_000_000);
        assert_eq!(done.len(), 1);
        assert_eq!(done[0].reply.state, TransactionState::Done);
        assert_eq!(done[0].reply.entries[0].source, ContainerId::Undefined);
        assert_eq!(done[0].reply.entries[0].destination, bag(second));
        assert!(contents(&mut world, first).is_empty());
        assert_eq!(contents(&mut world, second), [kept, moved]);
        assert_eq!(
            manager
                .request(&mut world.inventory, 1, 0, transfer(4))
                .state,
            TransactionState::Reject
        );
    }

    #[test]
    fn lightweight_pickups_follow_stock_time_type_and_count_limits() {
        let mut data = Lightweight::default();
        assert!(!data.free_pickup(7, 0));
        data.completed(7, 1000);
        assert!(!data.free_pickup(7, 3000));
        data.completed(7, 4000);
        for n in 0..19 {
            assert!(data.free_pickup(7, 5999 + n));
            data.completed(7, 5999 + n);
        }
        assert!(!data.free_pickup(7, 6018));
        data.completed(7, 7018);
        assert!(data.free_pickup(7, 7100));
        assert!(!data.free_pickup(8, 7101));
        assert!(!data.free_pickup(7, 7102));
    }

    #[test]
    fn world_pickups_use_the_last_committed_type_per_connection() {
        let mut world = World::new();
        let mut manager = Transactions::new();
        let pickup = |id| request(1, vec![TransactionEntry {
            item_id: -1,
            source: ContainerId::WorldObject { x: 10, y: 10, z: 0, world_item_id: id },
            destination: ContainerId::PlayerInventory { player: 1 },
        }]);
        for id in 501..=508 {
            let kind = if id == 504 { 8 } else { 7 };
            world.inventory.drop_on_ground(10, 10, 0, plain(kind, id), (0.25, 0.5, 0.0)).unwrap();
            world.inventory.set_item_runtime_weight(id, if id == 507 { 0.101 } else { 0.1 });
        }
        let denied = manager.request(&mut world.inventory, 1, 0, pickup(501));
        assert_eq!(denied.duration, Some(1000));
        assert_eq!(manager.due_if(&mut world.inventory, 1000, |_, _| false)[0].reply.state, TransactionState::Reject);
        assert!(manager.lightweight[&1].last_ms.is_none());
        for (id, now, duration) in [
            (501, 1100, 1000), (502, 2400, 0), (503, 4800, 1000),
            (504, 5900, 1000), (505, 7000, 1000), (506, 8200, 0),
            (507, 8300, 1000), (508, 9400, 1000),
        ] {
            if id == 502 {
                let other = manager.request(&mut world.inventory, 2, now, pickup(id));
                assert_eq!(other.duration, Some(1000));
                manager.cancel(2, 1);
            }
            if id == 508 {
                manager.disconnect(1);
            }
            let reply = manager.request(&mut world.inventory, 1, now, pickup(id));
            assert_eq!(reply.duration, Some(duration), "pickup {id}");
            let finished = manager.due(&mut world.inventory, now + duration as u64);
            assert_eq!(finished[0].reply.state, TransactionState::Done);
        }
        assert_eq!(world.player_ids().len(), 8);
    }

    #[test]
    fn world_pickup_clears_the_removed_object_only_in_done() {
        let mut world = World::new();
        let item = world.give_player(plain(7, 0));
        let mut manager = Transactions::new();
        let player = ContainerId::PlayerInventory { player: 1 };
        let drop = TransactionEntry {
            item_id: item,
            source: player.clone(),
            destination: ContainerId::Floor {
                x: 10,
                y: 10,
                z: 0,
                squares: vec![],
            },
        };
        manager.request(&mut world.inventory, 1, 0, request(1, vec![drop]));
        manager.due(&mut world.inventory, 1_000_000);
        let pickup = TransactionEntry {
            item_id: -1,
            source: ContainerId::WorldObject {
                x: 10,
                y: 10,
                z: 0,
                world_item_id: item,
            },
            destination: player,
        };
        let mut expected =
            manager.request(&mut world.inventory, 1, 0, request(2, vec![pickup.clone()]));
        assert_eq!(expected.state, TransactionState::Accept);
        assert_eq!(expected.entries, [pickup]);
        let finished = manager.due(&mut world.inventory, 1_000_000);
        expected.state = TransactionState::Done;
        expected.entries[0].source = ContainerId::Undefined;
        assert_eq!(finished[0].reply.encode(), expected.encode());
        assert_eq!(world.player_ids(), [item]);
    }

    #[test]
    fn a_floor_item_must_really_be_on_the_floor() {
        let mut world = World::new();
        world.inventory.set_ground_enabled(true);
        let item = world.give_player(plain(7, 0));
        // The item is in the inventory, not on the floor: picking it up "from the
        // floor" is the duplication the check exists to stop.
        let fake_pick = TransactionEntry {
            item_id: item,
            source: ContainerId::Floor {
                x: 10,
                y: 10,
                z: 0,
                squares: Vec::new(),
            },
            destination: crate_id(0),
        };
        let mut manager = Transactions::new();
        let reply = manager.request(&mut world.inventory, 1, 0, request(1, vec![fake_pick]));
        assert_eq!(reply.state, TransactionState::Reject);
    }

    #[test]
    fn undefined_is_rejected_not_treated_as_the_floor() {
        let mut world = World::new();
        world.inventory.set_ground_enabled(true);
        let item = world.give_player(plain(7, 0));
        let entry = TransactionEntry {
            item_id: item,
            source: ContainerId::PlayerInventory { player: 1 },
            destination: ContainerId::Undefined,
        };
        let mut manager = Transactions::new();
        let reply = manager.request(&mut world.inventory, 1, 0, request(1, vec![entry]));
        assert_eq!(reply.state, TransactionState::Reject);
    }

    #[test]
    fn a_reused_transaction_number_is_refused() {
        let mut world = World::new();
        let a = world.put_in_crate(0, plain(7, 0));
        let b = world.put_in_crate(0, plain(7, 0));
        let mut manager = Transactions::new();
        assert_eq!(
            manager
                .request(&mut world.inventory, 1, 0, request(9, vec![take(a)]))
                .state,
            TransactionState::Accept
        );
        assert_eq!(
            manager
                .request(&mut world.inventory, 1, 0, request(9, vec![take(b)]))
                .state,
            TransactionState::Reject
        );
    }
}
