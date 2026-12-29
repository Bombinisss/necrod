use std::collections::{BTreeMap, HashMap};
use std::io;
use std::net::SocketAddr;
use std::time::{Duration, Instant};

use nec_proto::PacketType;

use crate::game::{Outgoing, Target};

const BYTES_PER_SECOND_PER_MBPS: f64 = 1_000_000.0 * 0.60 / 8.0;
const BURST_SECONDS: f64 = 0.010;
const POSE_LIFETIME: Duration = Duration::from_millis(250);
// 100 mutually visible players need 9,900 slots. Also cap work per server turn.
const MAX_PENDING: usize = 16_384;
const MAX_PER_FLUSH: usize = 1_024;

pub fn bytes_per_second(upload_mbps: f64) -> Option<f64> {
    let rate = upload_mbps * BYTES_PER_SECOND_PER_MBPS;
    (upload_mbps >= 0.0 && rate.is_finite()).then_some(rate)
}

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub struct Pair {
    pub observer: i16,
    pub mover: i16,
    pub vehicle: bool,
}

struct Pose {
    pair: Pair,
    payload: Vec<u8>,
    observed_at: Instant,
}

pub enum Route {
    Ready(SocketAddr),
    Backlogged,
    Discard,
}

pub struct MovementEgress {
    by_pair: HashMap<Pair, u64>,
    pending: BTreeMap<u64, Pose>,
    next_ticket: u64,
    bytes_per_second: f64,
    credit: f64,
    refilled_at: Instant,
}

impl MovementEgress {
    pub fn new(bytes_per_second: f64, now: Instant) -> Self {
        Self {
            by_pair: HashMap::new(),
            pending: BTreeMap::new(),
            next_ticket: 0,
            bytes_per_second,
            credit: bytes_per_second * BURST_SECONDS,
            refilled_at: now,
        }
    }

    pub fn is_empty(&self) -> bool {
        self.pending.is_empty()
    }

    fn queue(&mut self, pose: Pose) {
        let ticket = self.next_ticket;
        self.next_ticket += 1;
        self.by_pair.insert(pose.pair, ticket);
        self.pending.insert(ticket, pose);
    }

    fn offer(&mut self, pair: Pair, payload: Vec<u8>, now: Instant) {
        let pose = Pose {
            pair,
            payload,
            observed_at: now,
        };
        if let Some(&ticket) = self.by_pair.get(&pair) {
            // An active mover replaces the pose without cutting in front of waiting pairs.
            self.pending.insert(ticket, pose);
        } else if self.pending.len() < MAX_PENDING {
            self.queue(pose);
        }
    }

    fn discard_pair(&mut self, pair: Pair) {
        if let Some(ticket) = self.by_pair.remove(&pair) {
            self.pending.remove(&ticket);
        }
    }

    fn discard_player(&mut self, player: i16) {
        self.by_pair.retain(|pair, ticket| {
            if (!pair.vehicle && pair.mover == player) || pair.observer == player {
                self.pending.remove(ticket);
                false
            } else {
                true
            }
        });
    }

    /// Queue replaceable relays and let reliable messages continue on their original path.
    pub fn stage(&mut self, outgoing: Outgoing, now: Instant) -> Option<Outgoing> {
        use PacketType::*;
        let read_player = |offset| {
            outgoing
                .payload
                .get(offset..offset + 2)
                .map(|bytes| i16::from_be_bytes([bytes[0], bytes[1]]))
        };
        if let Target::Player(observer) = outgoing.target {
            if matches!(outgoing.kind, PlayerUpdateUnreliable | VehiclePhysicsUnreliable) {
                let vehicle = outgoing.kind == VehiclePhysicsUnreliable;
                if let Some(mover) = read_player(0) {
                    self.offer(Pair { observer, mover, vehicle }, outgoing.payload, now);
                }
                return None;
            }
            // Do not replay an old transform after reliable synchronization or a
            // lease change. VehicleUpdate has an id and xyz before its flags.
            let reset_vehicle = match outgoing.kind {
                VehiclePhysicsReliable | VehicleFullUpdate | VehicleRemove => true,
                VehicleUpdate => read_player(14).is_some_and(|mask| {
                    mask & (nec_proto::vehicle::AUTHORIZATION | nec_proto::vehicle::POSITION) != 0
                }),
                VehicleTowingAttach | VehicleTowingDetach => true,
                _ => false,
            };
            if reset_vehicle {
                if let Some(mover) = read_player(0) {
                    self.discard_pair(Pair { observer, mover, vehicle: true });
                }
            }
            let superseded = match outgoing.kind {
                PlayerUpdateReliable | PlayerTimeout => read_player(0),
                State => read_player(12), // The CharacterID follows the three position floats.
                VehicleEnter | VehicleExit | VehicleSwitchSeat => read_player(2),
                _ => None,
            };
            if let Some(mover) = superseded {
                self.discard_pair(Pair { observer, mover, vehicle: false });
            }
        }
        let relocated = match outgoing.kind {
            Teleport => read_player(0),
            PlayerDeath => outgoing
                .payload
                .get(..32)
                .and_then(|header| nec_proto::lifecycle::PlayerDeath::decode(header).ok())
                .map(|death| death.character.0),
            _ => None,
        };
        if let Some(player) = relocated {
            self.discard_player(player);
        }
        Some(outgoing)
    }

    pub fn drain(
        &mut self,
        now: Instant,
        mut route: impl FnMut(Pair, &[u8]) -> Route,
        mut send: impl FnMut(SocketAddr, PacketType, &[u8]) -> io::Result<()>,
    ) -> io::Result<()> {
        let burst = self.bytes_per_second * BURST_SECONDS;
        self.credit = (self.credit
            + self.bytes_per_second
                * now
                    .saturating_duration_since(self.refilled_at)
                    .as_secs_f64())
        .min(burst);
        self.refilled_at = now;
        for _ in 0..self.pending.len().min(MAX_PER_FLUSH) {
            let Some((ticket, pose)) = self.pending.pop_first() else {
                break;
            };
            if now.saturating_duration_since(pose.observed_at) > POSE_LIFETIME {
                self.by_pair.remove(&pose.pair);
                continue;
            }
            match route(pose.pair, &pose.payload) {
                Route::Discard => {
                    self.by_pair.remove(&pose.pair);
                }
                Route::Backlogged => self.queue(pose),
                Route::Ready(peer) => {
                    let (kind, bytes) = if pose.pair.vehicle {
                        // Plain unreliable frames omit the sequence and ordering fields.
                        (PacketType::VehiclePhysicsUnreliable, wire_bytes(pose.payload.len(), peer) - 7)
                    } else {
                        (PacketType::PlayerUpdateUnreliable, wire_bytes(pose.payload.len(), peer))
                    };
                    let bytes = bytes as f64;
                    // At low rates one pose can exceed a burst. Allow it to spend the
                    // full burst once and repay the rest before spending again.
                    if self.credit < bytes.min(burst) {
                        self.pending.insert(ticket, pose);
                        break;
                    }
                    send(peer, kind, &pose.payload)?;
                    self.by_pair.remove(&pose.pair);
                    self.credit -= bytes;
                }
            }
        }
        Ok(())
    }
}

fn wire_bytes(payload_len: usize, peer: SocketAddr) -> usize {
    // App marker and packet id, then the unfragmented sequenced RakNet header.
    // Even the longest validated PlayerUpdate fits in one RakNet datagram.
    const APP_HEADER: usize = 3;
    const RAKNET_HEADER: usize = 14;
    const UDP_HEADER: usize = 8;
    let ip_header = if peer.is_ipv4() { 20 } else { 40 };
    payload_len + APP_HEADER + RAKNET_HEADER + UDP_HEADER + ip_header
}

#[cfg(test)]
mod tests {
    use super::*;

    fn address(id: i16) -> SocketAddr {
        ([127, 0, 0, 1], 10_000 + id as u16).into()
    }

    fn movement(observer: i16, mover: i16, x: u8, kind: PacketType) -> Outgoing {
        let mut payload = vec![x; 45];
        payload[..2].copy_from_slice(&mover.to_be_bytes());
        Outgoing {
            target: Target::Player(observer),
            kind,
            payload,
            ordered_with_profile: false,
        }
    }

    #[test]
    fn vehicle_and_player_with_same_id_share_budget_but_not_queue_slots() {
        use PacketType::*;
        let now = Instant::now();
        let mut egress = MovementEgress::new(1_000.0, now);
        for (x, kind) in [(1, VehiclePhysicsUnreliable), (2, PlayerUpdateUnreliable),
                          (3, VehiclePhysicsUnreliable)] {
            assert!(egress.stage(movement(4, 1, x, kind), now).is_none());
        }
        let mut sent = Vec::new();
        for ms in [0, 82, 83] {
            egress.drain(now + Duration::from_millis(ms), |_, _| Route::Ready(address(4)),
                |_, kind, body| {
                    sent.push((kind, body[2], ms));
                    Ok(())
                }).unwrap();
        }
        assert_eq!(sent, [(VehiclePhysicsUnreliable, 3, 0), (PlayerUpdateUnreliable, 2, 83)]);
        for kind in [VehiclePhysicsReliable, VehicleRemove, VehicleFullUpdate, VehicleUpdate] {
            egress.stage(movement(4, 1, 4, VehiclePhysicsUnreliable), now);
            let mut sync = movement(4, 1, 5, kind);
            sync.payload[14..16].copy_from_slice(&nec_proto::vehicle::AUTHORIZATION.to_be_bytes());
            assert!(egress.stage(sync, now).is_some());
            assert!(egress.is_empty());
        }
    }

    #[test]
    fn low_budget_charges_each_observer_for_the_bytes_actually_sent() {
        let now = Instant::now();
        let mut egress = MovementEgress::new(bytes_per_second(0.02).unwrap(), now);
        let ipv6: SocketAddr = "[::1]:10003".parse().unwrap();
        let mut delivered = Vec::new();
        for observer in [2, 3, 4] {
            assert!(egress
                .stage(
                    movement(observer, 1, 1, PacketType::PlayerUpdateUnreliable),
                    now
                )
                .is_none());
        }
        for (elapsed, count) in [(0, 1), (59, 1), (60, 2), (133, 2), (134, 3)] {
            egress
                .drain(
                    now + Duration::from_millis(elapsed),
                    |pair, _| {
                        Route::Ready(if pair.observer == 3 {
                            ipv6
                        } else {
                            address(pair.observer)
                        })
                    },
                    |peer, _, payload| {
                        delivered.push((peer, wire_bytes(payload.len(), peer)));
                        Ok(())
                    },
                )
                .unwrap();
            assert_eq!(delivered.len(), count);
        }
        assert_eq!(delivered, [(address(2), 90), (ipv6, 110), (address(4), 90)]);
        assert!(egress.is_empty());
    }

    #[test]
    fn dense_fanout_serves_each_pair_with_its_latest_snapshot() {
        const PLAYERS: i16 = 100;
        let now = Instant::now();
        let mut egress = MovementEgress::new(bytes_per_second(100.0).unwrap(), now);
        let mut seen = std::collections::HashSet::new();
        for tick in 0..12 {
            let at = now + Duration::from_millis(10 * u64::from(tick));
            for observer in 0..PLAYERS {
                for mover in (0..PLAYERS).filter(|&mover| mover != observer) {
                    let message =
                        movement(observer, mover, tick, PacketType::PlayerUpdateUnreliable);
                    egress.stage(message, at);
                }
            }
            assert_eq!(egress.pending.len(), 9_900);
            assert_eq!(egress.by_pair.len(), 9_900);
            let mut sent = 0;
            egress
                .drain(
                    at,
                    |pair, _| Route::Ready(address(pair.observer)),
                    |peer, _, payload| {
                        assert_eq!(payload[2], tick);
                        let mover = i16::from_be_bytes([payload[0], payload[1]]);
                        seen.insert((peer, mover));
                        sent += wire_bytes(payload.len(), peer);
                        Ok(())
                    },
                )
                .unwrap();
            assert!(sent <= 75_000);
            assert!(sent > 74_900);
        }
        assert_eq!(seen.len(), 9_900);
        egress
            .drain(
                now + Duration::from_secs(1),
                |_, _| panic!("older poses must expire"),
                |_, _, _| panic!("older poses must not be sent"),
            )
            .unwrap();
        // Expiry work is bounded on each turn even with a dense queue.
        assert_eq!(egress.pending.len(), 9_900 - 833 - MAX_PER_FLUSH);
    }

    #[test]
    fn bounds_pending_pairs_without_freezing_updates_to_existing_pairs() {
        let now = Instant::now();
        let mut egress = MovementEgress::new(bytes_per_second(100.0).unwrap(), now);
        for id in 1..=MAX_PENDING as i16 + 10 {
            egress.stage(movement(0, id, 1, PacketType::PlayerUpdateUnreliable), now);
        }
        egress.stage(movement(0, 1, 2, PacketType::PlayerUpdateUnreliable), now);
        assert_eq!(egress.pending.len(), MAX_PENDING);
        assert_eq!(egress.by_pair.len(), MAX_PENDING);
        assert_eq!(egress.pending.first_key_value().unwrap().1.payload[2], 2);
    }

    #[test]
    fn reliable_pose_relocation_and_backpressure_leave_other_pairs_eligible() {
        let now = Instant::now();
        let mut egress = MovementEgress::new(bytes_per_second(20.0).unwrap(), now);
        for (observer, mover) in [(2, 1), (3, 1), (4, 1), (5, 1), (6, 5)] {
            egress.stage(
                movement(observer, mover, 1, PacketType::PlayerUpdateUnreliable),
                now,
            );
        }
        let reliable = movement(2, 1, 2, PacketType::PlayerUpdateReliable);
        assert_eq!(egress.stage(reliable.clone(), now), Some(reliable));
        let teleport = Outgoing {
            target: Target::Player(5),
            kind: PacketType::Teleport,
            payload: nec_proto::command::encode_teleport(5, 400.0, 400.0, 0.0),
            ordered_with_profile: false,
        };
        assert_eq!(egress.stage(teleport.clone(), now), Some(teleport));
        let mut delivered = Vec::new();
        egress
            .drain(
                now,
                |pair, _| {
                    if pair.observer == 3 {
                        Route::Backlogged
                    } else {
                        Route::Ready(address(pair.observer))
                    }
                },
                |peer, _, _| {
                    delivered.push(peer);
                    Ok(())
                },
            )
            .unwrap();
        assert_eq!(delivered, [address(4)]);
        egress
            .drain(
                now + Duration::from_millis(1),
                |pair, _| Route::Ready(address(pair.observer)),
                |peer, _, _| {
                    delivered.push(peer);
                    Ok(())
                },
            )
            .unwrap();
        assert_eq!(delivered, [address(4), address(3)]);
        assert!(egress.is_empty());
    }
}
