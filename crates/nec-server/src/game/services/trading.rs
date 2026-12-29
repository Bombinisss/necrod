//! Session-scoped trades. Only the server inventory can supply offered items.
use super::{Game, Target};
use nec_game::inventory::ItemEdit;
use nec_proto::inventory::{self, ContainerId};
use nec_proto::item::ItemRecord;
use nec_proto::PacketType::{self, *};
use std::collections::{BTreeMap, BTreeSet};

const CLOSE: u8 = 0;
const SEAL: u8 = 1;
const UNSEAL: u8 = 2;
const FINALIZE: u8 = 3;
const MAX_ITEMS: usize = 20; // ISTradingUI.MaxItems

#[derive(Default)]
pub(super) struct Trades {
    pending: BTreeSet<(i16, i16)>,
    active: BTreeMap<[i16; 2], Deal>,
}

#[derive(Default)]
struct Deal {
    offers: [Vec<ItemRecord>; 2],
    sealed: [bool; 2],
}

fn message(sender: i16, destination: i16, data: &[u8]) -> Vec<u8> {
    [&sender.to_be_bytes()[..], &destination.to_be_bytes(), data].concat()
}

impl Game {
    pub(in crate::game) fn cancel_trades(&mut self, player: i16) {
        self.services
            .trades
            .pending
            .retain(|&(a, b)| a != player && b != player);
        let pair = self
            .services
            .trades
            .active
            .keys()
            .find(|p| p.contains(&player))
            .copied();
        if let Some(pair) = pair {
            self.services.trades.active.remove(&pair);
            let other = if pair[0] == player { pair[1] } else { pair[0] };
            self.push(
                Target::Player(other),
                TradingUIUpdateState,
                message(player, other, &[CLOSE]),
            );
        }
    }

    pub(crate) fn on_trade(&mut self, owner: i16, kind: PacketType, data: &[u8]) {
        let [a, b, c, d, tail @ ..] = data else {
            return;
        };
        let Ok(slot) = u8::try_from(i16::from_be_bytes([*a, *b])) else {
            return;
        };
        let Some(actor) = self.local_player(owner, slot) else {
            return;
        };
        let other = i16::from_be_bytes([*c, *d]);
        let pair = [actor.min(other), actor.max(other)];
        let side = usize::from(actor != pair[0]);
        if actor == other
            || pair.iter().any(|id| {
                !self.bodies.contains_key(id)
                    || self.dead.contains(id)
                    || self.pending_player_deaths.contains_key(id)
                    || !self
                        .services
                        .online
                        .get(&self.connection_owner(*id))
                        .is_some_and(|p| p.joined)
            })
        {
            return;
        }
        let mut reply = message(actor, other, tail);
        let trades = &mut self.services.trades;
        match (kind, tail) {
            (RequestTrading, []) => {
                if trades
                    .active
                    .keys()
                    .any(|p| p.contains(&actor) || p.contains(&other))
                {
                    return;
                }
                trades.pending.insert((actor, other));
            }
            (AcceptTrading | RejectTrading, []) => {
                if !trades.pending.remove(&(other, actor)) {
                    return;
                }
                if kind == AcceptTrading {
                    if trades
                        .active
                        .keys()
                        .any(|p| p.contains(&actor) || p.contains(&other))
                    {
                        return;
                    }
                    trades
                        .pending
                        .retain(|(a, b)| !pair.contains(a) && !pair.contains(b));
                    trades.active.insert(pair, Deal::default());
                }
            }
            (TradingUIUpdateState, [CLOSE]) => {
                trades.pending.remove(&(actor, other));
                if trades.active.remove(&pair).is_none() {
                    return;
                }
            }
            (TradingUIUpdateState, [SEAL | UNSEAL]) => {
                let Some(deal) = trades.active.get_mut(&pair) else {
                    return;
                };
                deal.sealed[side] = tail[0] == SEAL;
            }
            (TradingUIUpdateState, [FINALIZE]) => {
                if !trades
                    .active
                    .get(&pair)
                    .is_some_and(|d| d.sealed == [true, true])
                {
                    return;
                }
                let deal = trades.active.remove(&pair).unwrap();
                if !self.settle_trade(pair, deal, actor, other) {
                    for (a, b) in [(actor, other), (other, actor)] {
                        self.push(
                            Target::Player(b),
                            TradingUIUpdateState,
                            message(a, b, &[CLOSE]),
                        );
                    }
                }
                return;
            }
            (TradingUIAddItem | TradingUIRemoveItem, [_, _, _, _]) => {
                let id = i32::from_be_bytes(tail.try_into().unwrap());
                if !trades.active.contains_key(&pair) {
                    return;
                }
                let item = if kind == TradingUIAddItem {
                    if self.craft_item_is_worn_or_equipped(actor, id) {
                        return;
                    }
                    let Ok(items) = self
                        .inventory
                        .items_in(&ContainerId::PlayerInventory { player: actor })
                    else {
                        return;
                    };
                    let Some(item) = items.into_iter().find(|i| i.id() == id) else {
                        return;
                    };
                    Some(item)
                } else {
                    None
                };
                let deal = self.services.trades.active.get_mut(&pair).unwrap();
                let offer = &mut deal.offers[side];
                if let Some(item) = item {
                    if offer.len() >= MAX_ITEMS || offer.iter().any(|i| i.id() == id) {
                        return;
                    }
                    reply.truncate(4);
                    reply.extend((item.as_bytes().len() as i32).to_be_bytes());
                    reply.extend(item.as_bytes());
                    offer.push(item);
                } else {
                    offer.retain(|i| i.id() != id);
                }
                deal.sealed = [false, false];
            }
            _ => return,
        }
        self.push(Target::Player(other), kind, reply);
    }

    fn settle_trade(&mut self, pair: [i16; 2], deal: Deal, actor: i16, other: i16) -> bool {
        let roots = pair.map(|player| ContainerId::PlayerInventory { player });
        let mut edits = Vec::new();
        // Recheck both snapshots before changing either inventory. An item may
        // have moved, changed condition or been used since the UI offered it.
        for (i, items) in deal.offers.iter().enumerate() {
            let Ok(current) = self.inventory.items_in(&roots[i]) else {
                return false;
            };
            for item in items {
                if !current.contains(item)
                    || self.craft_item_is_worn_or_equipped(pair[i], item.id())
                {
                    return false;
                }
                edits.push(ItemEdit {
                    container: roots[i].clone(),
                    remove: Some(item.id()),
                    insert: None,
                });
            }
        }
        if edits.is_empty() {
            return false;
        }
        for (i, items) in deal.offers.iter().enumerate() {
            for item in items {
                edits.push(ItemEdit {
                    container: roots[1 - i].clone(),
                    remove: None,
                    insert: Some(item.clone()),
                });
            }
        }
        // The atomic move ages carried food. Deliver the records actually
        // committed for each recipient, not the earlier offer snapshots.
        self.sample_carried_food_clock();
        let Ok(committed) = self.inventory.commit_item_edits(&edits, vec![]) else {
            return false;
        };
        let mut received = [Vec::new(), Vec::new()];
        for edit in committed {
            if let Some(item) = edit.insert {
                let side = usize::from(edit.container == roots[1]);
                received[side].push(item);
            }
        }
        self.push(
            Target::Player(other),
            TradingUIUpdateState,
            message(actor, other, &[FINALIZE]),
        );
        for i in 0..2 {
            let ids: Vec<_> = deal.offers[i].iter().map(ItemRecord::id).collect();
            self.push(
                Target::Player(pair[i]),
                RemoveInventoryItemFromContainer,
                inventory::encode_remove_items(&roots[i], &ids),
            );
        }
        for i in 0..2 {
            self.push(
                Target::Player(pair[i]),
                AddInventoryItemToContainer,
                inventory::encode_add_items(&roots[i], &received[i]),
            );
            self.sync_carry_change(pair[i]);
        }
        true
    }
}
