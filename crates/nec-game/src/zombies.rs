//! The zombie registry: which zombies exist, who owns each, and what must be said to
//! whom when that changes (`docs/M5-ZOMBIES.md` sections 2, 3 and 6).
//!
//! The server is an arbiter, not a simulator. Nothing here moves a zombie: the owner
//! client reports (`ZombieSimulation*`), the registry keeps the last state it reported,
//! and relays it to the other clients. Every method takes the current connections and
//! returns [`Event`]s; the server turns those into packets. Nothing here owns a clock
//! or a socket.
//!
//! **No zombie exists until something inserts one** ([`ZombieWorld::insert`]); this
//! round has no spawner, so against the real client the registry stays empty.

mod recipients;
pub use recipients::worker_counts;

use std::collections::{BTreeMap, HashMap};

use nec_proto::zombie::ZombiePacket;

use crate::zombie_owner::{
    choose_owner, move_zombie, round_robin, ConnId, Connection, Move, ZombieState,
};

/// The most zombies one request answer carries.
pub const REQUEST_BATCH: usize = 300;

/// `ZOMBIE_LIST_REFRESH_INTERVAL`: a connection that owns zombies is told its list again
/// every 3 seconds (the client keeps a hash of the last list it received), and only while
/// the list has entries (`M5-ZOMBIES.md` section 3).
pub const LIST_REFRESH_MS: u64 = 3_000;

/// The most zombies alive at once: **the id space**, not a tuning value. A zombie id is a
/// non-negative `i16` (`M5-ZOMBIES.md` 4), so there are 32 768 of them; nothing despawns yet,
/// and a registry that cannot hand out another id stops spawning. (An earlier 4 000 was a
/// convention of mine and starved a second player's area of zombies.)
pub const MAX_LIVE_ZOMBIES: usize = i16::MAX as usize + 1;

/// `calcCountPlayersInRelevantPosition`: another connection's player within this many
/// squares (in both axes) of one of this connection's players. A fixed 120, **not** a
/// multiple of `relevantRange`.
pub const NEIGHBOR_RADIUS: f32 = 120.0;

/// Something the server has to say.
#[derive(Debug, Clone, PartialEq)]
pub enum Event {
    /// `ZombieList`: exactly the ids this connection owns.
    List { to: ConnId, ids: Vec<i16> },
    /// `ZombieSynchronization*`: zombies the receiver does not own. `reliable` mirrors
    /// the packet it answers or relays.
    Synchronize {
        to: ConnId,
        has_neighbor_player: bool,
        zombies: Vec<ZombiePacket>,
        reliable: bool,
    },
    /// `ZombieDeleteOnClient`: forget these.
    Delete { to: ConnId, ids: Vec<i16> },
}

/// What was refused or ignored, so the gap is measurable.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ZombieStats {
    /// Updates for an id the registry does not have.
    pub unknown_updates: u64,
    /// Updates from a connection that is not the zombie's owner.
    pub not_owner_updates: u64,
    /// Requested ids that do not exist.
    pub unknown_requests: u64,
    pub ownership_changes: u64,
}

/// Persisted ordinary-zombie state. The durable ID is independent of the
/// connection-visible online ID encoded in the packet.
#[derive(Debug, Clone, PartialEq)]
pub struct OrdinarySnapshot {
    pub identity: u64,
    pub packet: Vec<u8>,
    pub health: f32,
}

#[derive(Debug, Clone)]
struct Record {
    burn_sample_ms: u64,
    state: ZombieState,
    /// The last full state the owner reported (or the one it was inserted with).
    packet: ZombiePacket,
    health: f32,
    incarnation: u64,
    random_strength: Option<u8>,
    durable_identity: Option<u64>,
}

#[derive(Debug, Clone, Default)]
pub struct ZombieWorld {
    now_ms: u64,
    zombies: BTreeMap<i16, Record>,
    next_incarnation: u64,
    ordinary_live: HashMap<u64,i16>,
    // Saving a final pose on cell unload and an accepted burn tick
    // must not depend on the periodic movement checkpoint.
    urgent_ordinary: std::collections::BTreeSet<u64>,
    /// The list each connection was last sent, and when.
    listed: HashMap<ConnId, (Vec<i16>, u64)>,
    /// `switchZombiesOwnershipEachUpdate`: round-robin instead of arbitration.
    pub switch_each_update: bool,
    pub stats: ZombieStats,
}

impl ZombieWorld {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn len(&self) -> usize {
        self.zombies.len()
    }

    pub fn is_empty(&self) -> bool {
        self.zombies.is_empty()
    }

    pub fn has_ordinary_zombies(&self) -> bool {
        // The reanimation store restores both players and awakened zombie
        // corpses before the ordinary population. Only the former have the
        // player ownership/removal exemption. Both carry a server-owned link.
        self.zombies.values().any(|record| record.packet.reanimated_body.is_none())
    }

    pub fn contains(&self, id: i16) -> bool {
        self.zombies.contains_key(&id)
    }

    /// Introduce a zombie, unowned. The next [`tick`](Self::tick) gives it an owner.
    pub fn insert(&mut self, packet: ZombiePacket) {
        self.next_incarnation = self.next_incarnation.checked_add(1).expect("zombie incarnation exhausted");
        let (x, y, _) = packet.current_position();
        let mut state = ZombieState::new(packet.id, x, y);
        state.reanimated_player = packet.reanimated_body.is_some();
        state.grappled_by = packet.grapple.as_ref().map(|grapple| (grapple.grappled_by, 0));
        let health = f32::from(packet.health) / nec_proto::zombie::HEALTH_SCALE;
        self.remove_record(packet.id);
        self.zombies.insert(
            packet.id,
            Record {
                burn_sample_ms: self.now_ms,
                state,
                packet,
                health,
                incarnation: self.next_incarnation,
                random_strength: None,
                durable_identity: None,
            },
        );
    }

    pub fn living(&self) -> impl Iterator<Item = (&ZombieState, i8)> {
        self.zombies.values().filter(|r| !r.state.dead)
            .map(|r| (&r.state, r.packet.current_position().2))
    }

    pub fn ordinary_ids(&self) -> Vec<i16> {
        self.zombies.iter().filter_map(|(&id,record)| (!record.state.dead && record.durable_identity.is_some()).then_some(id)).collect()
    }

    /// Queue durable identities, never frozen packets or recyclable online IDs.
    pub fn stage_unloaded_cells(&mut self, departed: &std::collections::HashSet<(i32, i32)>) {
        if departed.is_empty() { return; }
        for record in self.zombies.values() {
            if record.state.dead { continue; }
            let (x, y, _) = record.packet.current_position();
            if departed.contains(&((x.floor() as i32).div_euclid(64), (y.floor() as i32).div_euclid(64))) {
                self.urgent_ordinary.extend(record.durable_identity);
            }
        }
    }

    pub fn pending_ordinary(&self) -> impl Iterator<Item = u64> + '_ {
        self.urgent_ordinary.iter().copied()
    }

    pub fn acknowledge_ordinary(&mut self, identities: &[u64]) {
        for identity in identities {
            self.urgent_ordinary.remove(identity);
        }
    }

    pub fn population_by_chunk(&self) -> HashMap<(i32, i32), u32> {
        let mut counts = HashMap::new();
        for record in self.zombies.values().filter(|record| {
            record.durable_identity.is_some() && !record.state.dead && record.health > 0.0
        }) {
            let x = (record.state.x.floor() as i32).div_euclid(8);
            let y = (record.state.y.floor() as i32).div_euclid(8);
            *counts.entry((x, y)).or_default() += 1;
        }
        counts
    }

    pub fn ordinary_online_id(&self, identity: u64) -> Option<i16> {
        self.ordinary_live.get(&identity).copied()
    }

    pub fn ordinary_identity(&self, id: i16) -> Option<u64> {
        self.zombies.get(&id)?.durable_identity
    }

    pub fn bind_ordinary_identity(&mut self, id: i16, identity: u64) -> Result<(), &'static str> {
        if identity == 0 || self.ordinary_live.get(&identity).is_some_and(|&other| other != id) {
            return Err("duplicate or invalid zombie identity");
        }
        let record = self.zombies.get_mut(&id).ok_or("zombie missing")?;
        if record.state.reanimated_player || record.durable_identity.is_some_and(|old| old != identity) {
            return Err("zombie identity changed");
        }
        record.durable_identity = Some(identity);
        self.ordinary_live.insert(identity,id);
        Ok(())
    }

    pub fn ordinary_snapshot(&self, id: i16) -> Option<OrdinarySnapshot> {
        let record = self.zombies.get(&id)?;
        if record.state.dead || record.state.reanimated_player { return None; }
        Some(OrdinarySnapshot { identity: record.durable_identity?, packet: record.packet.encode(), health: record.health })
    }

    /// ZombieStaggerPacket checks squared planar distance. HitReactionNetworkAI
    /// keeps the current floor and ignores drops on either zero coordinate.
    pub fn apply_stagger(&mut self, id: i16, [x, y, _, angle]: [f32; 4]) -> bool {
        let Some(record) = self.zombies.get_mut(&id) else { return false };
        let dx = x - record.state.x;
        let dy = y - record.state.y;
        if !(dx * dx + dy * dy <= 15.0) || !angle.is_finite() {
            return false;
        }
        if x != 0.0 && y != 0.0 {
            record.state.x = x;
            record.state.y = y;
            record.packet.x = x;
            record.packet.y = y;
            if let Some(moving) = &mut record.packet.moving {
                moving.real_x = x;
                moving.real_y = y;
            }
            let (sin, cos) = angle.sin_cos();
            if sin.abs() >= 1.0e-7 && cos.abs() >= 1.0e-7 {
                record.packet.dir_angle_rads = angle;
            }
        }
        true
    }

    /// Apply a committed offscreen movement while preserving the record's identity.
    pub fn relocate_unowned(&mut self, packet: ZombiePacket) {
        let record = self.zombies.get_mut(&packet.id).expect("planned zombie still exists");
        debug_assert!(record.state.owner.is_none() && record.durable_identity.is_some());
        record.state.x = packet.x;
        record.state.y = packet.y;
        record.packet = packet;
    }

    pub fn restore_ordinary(&mut self, saved: &OrdinarySnapshot, online_id: i16) -> Result<(), &'static str> {
        if saved.identity == 0 || online_id < 0 || self.zombies.contains_key(&online_id)
            || self.ordinary_live.contains_key(&saved.identity)
            || !saved.health.is_finite() || saved.health <= 0.0 {
            return Err("invalid or duplicate zombie snapshot");
        }
        let mut packet = ZombiePacket::decode(&saved.packet).map_err(|_| "invalid zombie snapshot packet")?;
        packet.stop_prediction();
        if packet.reanimated_body.is_some() || !packet.x.is_finite() || !packet.y.is_finite() { return Err("invalid ordinary zombie snapshot"); }
        packet.id = online_id;
        // Saved player targets and path intentions refer to runtime identities.
        packet.target = None;
        packet.pfb = None;
        self.insert(packet);
        let record = self.zombies.get_mut(&online_id).expect("inserted zombie");
        record.health = saved.health;
        record.packet.health = ((saved.health * nec_proto::zombie::HEALTH_SCALE) as i16).max(1);
        record.durable_identity = Some(saved.identity);
        self.ordinary_live.insert(saved.identity,online_id);
        Ok(())
    }

    /// Distinguishes a reused online ID within this world instance. Persisted
    /// references must also include a server-session identifier.
    pub fn incarnation(&self, id: i16) -> Option<u64> {
        self.zombies.get(&id).map(|record| record.incarnation)
    }

    pub fn health(&self, id: i16) -> Option<f32> {
        self.zombies.get(&id).filter(|record| !record.state.dead).map(|record| record.health)
    }

    pub fn owner_of(&self, id: i16) -> Option<ConnId> {
        self.zombies.get(&id)?.state.owner
    }

    /// The ids a connection owns, ascending.
    pub fn owned_by(&self, connection: ConnId) -> Vec<i16> {
        self.zombies
            .values()
            .filter(|record| record.state.owner == Some(connection))
            .map(|record| record.state.id)
            .collect()
    }

    /// Where a zombie last said it was and which way it faced (`dirAngleRads`): what the side
    /// test of the bite model reads.
    pub fn facing(&self, id: i16) -> Option<((f32, f32), f32)> {
        let record = self.zombies.get(&id)?;
        Some((
            (record.state.x, record.state.y),
            record.packet.dir_angle_rads,
        ))
    }

    /// IsoMovingObject.getSurroundingThumpers includes the attacker and idle
    /// zombies. Stock tests a strict horizontal radius without a floor check.
    pub fn door_thump_damage(&mut self, id: i16, lore: u8, roll: impl FnOnce() -> u8) -> Option<i32> {
        let attacker = &self.zombies.get(&id)?.state;
        if attacker.dead {
            return None;
        }
        let count = self.zombies.values().filter(|row| {
            let other = &row.state;
            !other.dead && (other.x - attacker.x).hypot(other.y - attacker.y) < 1.5
        }).count() as i32;
        Some(match lore {
            _ if count < 2 => 0,
            1 => 5 + count * 2,
            3 => 1,
            4 => i32::from(*self.zombies.get_mut(&id)?.random_strength.get_or_insert_with(roll)),
            _ => 3,
        })
    }

    /// The living zombies within `radius` squares of `(x, y)`, nearest first: `(id, x, y)`.
    pub fn near(&self, x: f32, y: f32, radius: f32) -> Vec<(i16, f32, f32)> {
        let mut found: Vec<(i16, f32, f32)> = self
            .zombies
            .values()
            .filter(|record| !record.state.dead)
            .filter(|record| (record.state.x - x).hypot(record.state.y - y) <= radius)
            .map(|record| (record.state.id, record.state.x, record.state.y))
            .collect();
        found.sort_by(|a, b| {
            (a.1 - x)
                .hypot(a.2 - y)
                .total_cmp(&(b.1 - x).hypot(b.2 - y))
        });
        found
    }

    /// Living zombies whose current authoritative square is in the given
    /// blast area. Unlike `near`, this respects floor height and exact squares.
    pub fn in_blast_squares(&self, squares: &[(i32, i32, i32)]) -> Vec<i16> {
        let squares: std::collections::HashSet<_> = squares.iter().copied().collect();
        self.zombies.values().filter(|record| !record.state.dead)
            .filter(|record| squares.contains(&(record.state.x.floor() as i32,
                record.state.y.floor() as i32, i32::from(record.packet.current_position().2))))
            .map(|record| record.state.id).collect()
    }

    /// Stock smoke traps clear targets and enter ZombieIdleState for zombies
    /// standing on the affected square. Return snapshots for synchronization.
    pub fn disorient_in_smoke(&mut self, squares: &[(i32, i32, i32)]) -> Vec<ZombiePacket> {
        let ids = self.in_blast_squares(squares);
        ids.into_iter().filter_map(|id| {
            let record = self.zombies.get_mut(&id)?;
            record.state.target = None;
            record.packet.target = Some(nec_proto::zombie::TargetBlock {
                target: -1, time_since_seen_flesh: 0, sm_param_target_angle: 0,
            });
            record.packet.real_state = Some(0); // NetworkVariables.ZombieState.Idle.
            Some(record.packet.clone())
        }).collect()
    }

    /// The last synchronized appearance and pose of a living zombie.
    pub fn packet(&self, id: i16) -> Option<&ZombiePacket> {
        self.zombies.get(&id).map(|record| &record.packet)
    }

    /// Apply the hit in game health units, rounding only when writing a wire snapshot.
    /// `Some((x, y, z, dead))` for a living zombie of the registry, `None` for an unknown one.
    pub fn take_health(&mut self, id: i16, loss: f32) -> Option<(f32, f32, i8, bool)> {
        let record = self.zombies.get_mut(&id)?;
        if record.state.dead {
            return None;
        }
        record.health = (record.health - loss).max(0.0);
        let dead = record.health == 0.0;
        let wire = (record.health * nec_proto::zombie::HEALTH_SCALE) as i16;
        record.packet.health = if dead { 0 } else { wire.max(1) };
        Some((
            record.state.x,
            record.state.y,
            record.packet.current_position().2,
            dead,
        ))
    }

    /// Apply a persisted, validated vehicle-contact correction to a living
    /// zombie. Keep the original wire value across ownership changes.
    pub fn reconcile_vehicle_health(&mut self, id: i16, wire: i16) {
        if let Some(record) = self.zombies.get_mut(&id) {
            if wire > 0 && !record.state.dead && record.health > 0.0 {
                record.health = f32::from(wire) / nec_proto::zombie::HEALTH_SCALE;
                record.packet.health = wire;
            }
        }
    }

    pub fn zombie(&self, id: i16) -> Option<&ZombieState> {
        self.zombies.get(&id).map(|record| &record.state)
    }

    /// Mutable access to the arbiter's view of a zombie (its target, grapple, death):
    /// what the packets that carry those will set.
    pub fn zombie_mut(&mut self, id: i16) -> Option<&mut ZombieState> {
        self.zombies.get_mut(&id).map(|record| &mut record.state)
    }

    /// Run the arbitration for every zombie and say what changed: a `ZombieList` to each
    /// connection whose owned set changed (and to each that owns something every
    /// [`LIST_REFRESH_MS`]), a `ZombieDeleteOnClient` for a zombie that died with no
    /// owner. **On a change the connection also gets a full `ZombieSynchronization*` of
    /// every zombie it owns**, in the same pass, so it can draw what it now simulates; a
    /// refresh alone sends the list only.
    pub fn tick(&mut self, now_ms: u64, connections: &[Connection]) -> Vec<Event> {
        self.tick_using(now_ms, connections, recipients::pool)
    }

    fn tick_using<'a>(
        &mut self,
        now_ms: u64,
        connections: &[Connection],
        workers: impl FnOnce() -> Option<&'a rayon::ThreadPool>,
    ) -> Vec<Event> {
        self.now_ms = now_ms;
        let mut events = Vec::new();
        let robin = self.switch_each_update && connections.len() > 1;
        let decide = |state: &ZombieState| {
            let owner = if robin && (state.owner.is_none()
                || now_ms.saturating_sub(state.last_change_ms) >= crate::zombie_owner::THROTTLE_MS)
            {
                round_robin(state, connections)
            } else {
                choose_owner(now_ms, state, connections)
            };
            (state.id, move_zombie(state, owner))
        };
        // Most nearby owners are still on cooldown. Only schedule work
        // when enough full distance scans are due to pay for the join.
        let threshold = 16_384usize.div_ceil(connections.len().max(1)).max(128);
        let busy = self.zombies.len() >= threshold && self.zombies.values()
            .filter(|r| r.state.owner.is_none() || now_ms.saturating_sub(r.state.last_change_ms)
                >= crate::zombie_owner::THROTTLE_MS)
            .nth(threshold - 1).is_some();
        let decisions: Vec<_> = if let Some(pool) = busy.then(workers).flatten() {
            use rayon::prelude::*;
            let states: Vec<_> = self.zombies.values().map(|r| &r.state).collect();
            let block = states.len().div_ceil(pool.current_num_threads() * 4);
            pool.install(|| states.par_iter().with_min_len(block).map(|s| decide(s)).collect())
        } else {
            self.zombies.values().map(|r| decide(&r.state)).collect()
        };
        // No mutation is possible until the borrowed snapshot has joined.
        for (id, decision) in decisions {
            match decision {
                Move::Die => {
                    let record = self.remove_record(id).expect("just read");
                    events.extend(delete_for(&[id], &record.state, connections));
                }
                Move::Owner(owner) => {
                    let record = self.zombies.get_mut(&id).expect("just read");
                    if record.state.owner != owner {
                        record.state.owner = owner;
                        if owner.is_none() {
                            record.packet.stop_prediction();
                        }
                        record.burn_sample_ms = now_ms;
                        // Set whenever the owner changes, a cleared owner included.
                        record.state.last_change_ms = now_ms;
                        self.stats.ownership_changes += 1;
                    }
                }
            }
        }
        // Who owns what now, against what each was last told.
        // Registry iteration is in ID order. Build the owner lists once
        // instead of scanning the entire registry for every connection.
        let mut lists = HashMap::<ConnId, Vec<i16>>::new();
        if connections.len() > 4 {
            for record in self.zombies.values() {
                if let Some(owner) = record.state.owner {
                    lists.entry(owner).or_default().push(record.state.id);
                }
            }
        }
        for connection in connections.iter().filter(|c| c.fully_connected).map(|c| c.id) {
            let owned = if connections.len() > 4 {
                lists.remove(&connection).unwrap_or_default()
            } else {
                self.owned_by(connection)
            };
            let (last, sent_at) = self
                .listed
                .get(&connection)
                .cloned()
                .unwrap_or((Vec::new(), now_ms));
            let changed = owned != last;
            let stale = !owned.is_empty() && now_ms.saturating_sub(sent_at) >= LIST_REFRESH_MS;
            if changed || stale {
                self.listed.insert(connection, (owned.clone(), now_ms));
                events.push(Event::List {
                    to: connection,
                    ids: owned.clone(),
                });
                if changed {
                    let neighbor = has_neighbor_player(connection, connections);
                    for batch in owned.chunks(REQUEST_BATCH) {
                        events.push(Event::Synchronize {
                            to: connection,
                            has_neighbor_player: neighbor,
                            zombies: batch
                                .iter()
                                .filter_map(|id| self.zombies.get(id))
                                .map(|record| record.packet.clone())
                                .collect(),
                            reliable: true,
                        });
                    }
                }
            }
        }
        events
    }

    /// `ZombieRequest`: the client saw ids it does not know. Each known zombie is
    /// answered with one full-state `ZombieSynchronization*` to the requester, up to
    /// [`REQUEST_BATCH`]. **Ownership does not change**: answering a request by adding
    /// the id to the requester's list would make it simulate a zombie somebody else owns.
    pub fn request(&mut self, from: ConnId, ids: &[i16], connections: &[Connection]) -> Vec<Event> {
        let mut zombies = Vec::new();
        for id in ids {
            match self.zombies.get(id) {
                Some(record) if zombies.len() < REQUEST_BATCH => {
                    zombies.push(record.packet.clone())
                }
                Some(_) => {}
                None => self.stats.unknown_requests += 1,
            }
        }
        if zombies.is_empty() {
            return Vec::new();
        }
        let has_neighbor_player = has_neighbor_player(from, connections);
        vec![Event::Synchronize {
            to: from,
            has_neighbor_player,
            zombies,
            reliable: true,
        }]
    }

    /// `ZombieSimulation*` from `from`: for every zombie `from` **owns**, keep the new
    /// state and relay it to every other connection it is relevant to. An update for a
    /// zombie that is unknown, or owned by someone else, is dropped and counted.
    pub fn simulation(
        &mut self,
        from: ConnId,
        packets: Vec<ZombiePacket>,
        reliable: bool,
        connections: &[Connection],
    ) -> Vec<Event> {
        let mut accepted = Vec::new();
        for mut packet in packets {
            match self.zombies.get_mut(&packet.id) {
                None => self.stats.unknown_updates += 1,
                Some(record) if record.state.owner != Some(from) => {
                    self.stats.not_owner_updates += 1;
                }
                Some(record) => {
                    let (x, y, _) = packet.current_position();
                    if !x.is_finite() || !y.is_finite() || !packet.x.is_finite() || !packet.y.is_finite() {
                        continue;
                    }
                    (record.state.x, record.state.y) = (x, y);
                    // NetworkZombiePacker resolves the online target before
                    // updateAuth. The server projects each online player as
                    // a separate owner connection with one player at slot 0.
                    record.state.target = packet.target.and_then(|block| {
                        connections.iter().find(|c| {
                            c.id == block.target && c.fully_connected && !c.players.is_empty()
                        }).map(|c| (c.id, 0))
                    });
                    // The stock parser resets absent blocks to defaults, including Idle,
                    // no target and floor zero. Keep the latest snapshot as written.
                    // A snapshot can already include damage from a pending hit.
                    // Burning also ticks on the owner without a separate hit.
                    // Bound the loss by elapsed time at stock's 0.0038/20 per
                    // 60 Hz update, allowing two wire units for tick rounding.
                    // A larger discrete loss belongs to the damage event.
                    let burning = |p: &ZombiePacket| p.boolean_variables.unwrap_or(0) & (1 << 6) != 0;
                    let elapsed = self.now_ms.saturating_sub(record.burn_sample_ms);
                    record.burn_sample_ms = self.now_ms;
                    let max_burn = 2.0 + elapsed as f32 * 0.0038 / 20.0 * 60.0;
                    // FireCheck and the first health tick can precede the
                    // first owner report with IsOnFire set.
                    if !record.state.dead && burning(&packet)
                        && packet.health > 0 && packet.health < record.packet.health
                        && f32::from(record.packet.health - packet.health) <= max_burn
                    {
                        record.health = f32::from(packet.health) / nec_proto::zombie::HEALTH_SCALE;
                        record.packet.health = packet.health;
                        self.urgent_ordinary.extend(record.durable_identity);
                    }
                    packet.health = record.packet.health;
                    if record.packet.reanimated_body.is_some() {
                        packet.outfit_id = record.packet.outfit_id;
                        packet.reanimated_body = record.packet.reanimated_body;
                    } else {
                        packet.reanimated_body = None;
                    }
                    record.packet = packet.clone();
                    accepted.push(packet);
                }
            }
        }
        recipients::relay(from, &accepted, reliable, connections)
    }

    /// A connection left: its zombies have no owner, and the next tick gives them one.
    pub fn connection_gone(&mut self, connection: ConnId, now_ms: u64) {
        for record in self.zombies.values_mut() {
            if record.state.target.is_some_and(|(id, _)| id == connection) {
                record.state.target = None;
            }
            if record.packet.target.is_some_and(|block| block.target == connection) {
                record.packet.target = None;
            }
            if record.state.owner == Some(connection) {
                record.state.owner = None;
                record.packet.stop_prediction();
                record.state.last_change_ms = now_ms;
            }
        }
        self.listed.remove(&connection);
    }

    /// `getSurroundingAttackingZombies` (6c2): the zombies whose target is `player`, within
    /// `DistToSquared < 0.81` of `(x, y)`, in the `Lunge`, `Attack`, `AttackNetwork` or
    /// `LungeNetwork` state (`enums.md`). Crawlers are not told apart (the spec does not
    /// say how), so none is left out.
    pub fn attackers_of(&self, player: i16, x: f32, y: f32) -> u32 {
        const LUNGE: u8 = 9;
        const ATTACK: u8 = 10;
        const ATTACK_NETWORK: u8 = 11;
        const LUNGE_NETWORK: u8 = 27;
        self.zombies
            .values()
            .filter(|r| {
                r.packet.target.is_some_and(|t| t.target == player)
                    && matches!(
                        r.packet.real_state,
                        Some(LUNGE | ATTACK | ATTACK_NETWORK | LUNGE_NETWORK)
                    )
                    && (r.state.x - x).powi(2) + (r.state.y - y).powi(2) < 0.81
            })
            .count() as u32
    }

    /// The ids of the zombies standing inside the box `(min_x, min_y, max_x, max_y)`.
    pub fn ids_inside(&self, (x0, y0, x1, y1): (f32, f32, f32, f32)) -> Vec<i16> {
        let mut ids: Vec<i16> = self
            .zombies
            .values()
            .filter(|r| {
                r.state.x >= x0 && r.state.x <= x1 && r.state.y >= y0 && r.state.y <= y1
            })
            .map(|r| r.state.id)
            .collect();
        ids.sort_unstable();
        ids
    }

    /// The owner reported the zombie dead: it leaves the registry with no
    /// `ZombieDeleteOnClient` (the relayed `ZombieDeath` is what tells the clients; a
    /// deletion would make them forget the body too). The next tick drops it from its
    /// owner's list. Returns whether it was known.
    fn remove_record(&mut self, id: i16) -> Option<Record> {
        let record=self.zombies.remove(&id)?;
        if let Some(identity)=record.durable_identity {
            self.ordinary_live.remove(&identity);
            self.urgent_ordinary.remove(&identity);
        }
        Some(record)
    }

    pub fn kill(&mut self, id: i16) -> bool {
        self.remove_record(id).is_some()
    }

    /// A zombie is gone (not dead: gone): every connection that could see it forgets it.
    pub fn remove(&mut self, id: i16, connections: &[Connection]) -> Vec<Event> {
        self.remove_many(&[id], connections)
    }

    /// Retire a population batch and combine its removal notices for each recipient.
    pub fn remove_many(&mut self, ids: &[i16], connections: &[Connection]) -> Vec<Event> {
        let mut recipients = BTreeMap::<ConnId, Vec<i16>>::new();
        for &id in ids {
            if let Some(record) = self.remove_record(id) {
                for to in deletion_recipients(&record.state, connections) {
                    recipients.entry(to).or_default().push(id);
                }
            }
        }
        let mut events = Vec::new();
        for (to, ids) in recipients {
            events.extend(ids.chunks(REQUEST_BATCH).map(|batch| Event::Delete {
                to,
                ids: batch.to_vec(),
            }));
        }
        events
    }
}

/// `ZombieDeleteOnClient` to the owner and every connection the zombie is relevant to.
fn delete_for(ids: &[i16], state: &ZombieState, connections: &[Connection]) -> Vec<Event> {
    deletion_recipients(state, connections)
        .map(|to| Event::Delete { to, ids: ids.to_vec() })
        .collect()
}

fn deletion_recipients<'a>(
    state: &'a ZombieState,
    connections: &'a [Connection],
) -> impl Iterator<Item = ConnId> + 'a {
    connections
        .iter()
        .filter(move |c| {
            c.fully_connected && (state.owner == Some(c.id) || c.in_range_of(state.x, state.y))
        })
        .map(|c| c.id)
}

/// The flag of `ZombieSynchronization*`: whether any other fully connected connection has
/// a player within [`NEIGHBOR_RADIUS`] squares of one of `connection`'s own players
/// (`RelevantTo(px, py, 120)`), player to player. The client turns it into its send
/// period (`true` 200 ms, `false` 4000 ms).
pub fn has_neighbor_player(connection: ConnId, connections: &[Connection]) -> bool {
    let Some(me) = connections.iter().find(|c| c.id == connection) else {
        return false;
    };
    let radius = NEIGHBOR_RADIUS;
    connections.iter().any(|other| {
        other.id != connection
            && other.fully_connected
            && me.players.iter().any(|mine| {
                other.players.iter().any(|theirs| {
                    (theirs.x - mine.x).abs() <= radius && (theirs.y - mine.y).abs() <= radius
                })
            })
    })
}

#[cfg(test)]
mod tests {
    #[test]
    fn reused_zombie_online_id_gets_a_new_incarnation() {
        let mut world = super::ZombieWorld::new();
        world.insert(nec_proto::zombie::ZombiePacket::new(7, 10.0, 10.0));
        let first = world.incarnation(7).unwrap();
        world.kill(7);
        world.insert(nec_proto::zombie::ZombiePacket::new(7, 10.0, 10.0));
        assert_ne!(world.incarnation(7), Some(first));
    }
    #[test]
    fn blast_selection_uses_exact_square_and_floor_and_excludes_dead() {
        let mut world = super::ZombieWorld::new();
        let mut upper = nec_proto::zombie::ZombiePacket::new(2, 10.2, 10.3);
        upper.z = Some(1);
        world.insert(nec_proto::zombie::ZombiePacket::new(1, 10.2, 10.3));
        world.insert(upper);
        world.insert(nec_proto::zombie::ZombiePacket::new(3, 11.2, 10.3));
        assert_eq!(world.in_blast_squares(&[(10, 10, 0)]), [1]);
        assert_eq!(world.in_blast_squares(&[(10, 10, 1), (11, 10, 0)]), [2, 3]);
        world.kill(1);
        assert!(world.in_blast_squares(&[(10, 10, 0)]).is_empty());
    }
    use super::*;

    const RANGE: u8 = 12;

    fn conn(id: ConnId, x: f32, y: f32) -> Connection {
        Connection::at(id, RANGE, x, y)
    }

    fn zombie(id: i16, x: f32, y: f32) -> ZombiePacket {
        ZombiePacket::new(id, x, y)
    }

    fn lists(events: &[Event]) -> Vec<(ConnId, Vec<i16>)> {
        events
            .iter()
            .filter_map(|event| match event {
                Event::List { to, ids } => Some((*to, ids.clone())),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn an_empty_world_says_nothing() {
        let mut world = ZombieWorld::new();
        assert!(world.is_empty());
        assert!(world.tick(0, &[conn(1, 0.0, 0.0)]).is_empty());
        assert!(world.tick(100_000, &[conn(1, 0.0, 0.0)]).is_empty());
    }

    #[test]
    fn a_zombie_goes_to_the_nearest_connection_and_only_that_one_is_told() {
        let mut world = ZombieWorld::new();
        world.insert(zombie(7, 0.0, 0.0));
        let connections = [conn(1, 50.0, 0.0), conn(2, 10.0, 0.0)];
        let events = world.tick(0, &connections);
        assert_eq!(
            lists(&events),
            [(2, vec![7])],
            "exactly one list holds the id"
        );
        assert_eq!(world.owner_of(7), Some(2));
        // Nothing more to say on the next tick.
        assert!(world.tick(100, &connections).is_empty());
    }

    #[test]
    fn the_id_is_in_exactly_one_list_through_a_handover_and_it_needs_the_ratio_and_two_seconds() {
        let mut world = ZombieWorld::new();
        world.insert(zombie(7, 0.0, 0.0));
        let mut connections = [conn(1, 10.0, 0.0), conn(2, 40.0, 0.0)];
        world.tick(0, &connections);
        assert_eq!(world.owner_of(7), Some(1));
        // Connection 2 gets closer, but not by the golden ratio (10 > 9 * 1.618 is
        // false): no change, however long it waits.
        connections[1].players[0].x = 9.0;
        world.tick(1_000, &connections);
        world.tick(4_000, &connections);
        assert_eq!(world.owner_of(7), Some(1));
        assert_eq!(
            world.stats.ownership_changes, 1,
            "only the first assignment"
        );
        // Now past the ratio (10 > 5 * 1.618), but 1.9 s after the last change: held.
        let mut fresh = ZombieWorld::new();
        fresh.insert(zombie(7, 0.0, 0.0));
        fresh.tick(0, &[conn(1, 10.0, 0.0), conn(2, 40.0, 0.0)]);
        connections[1].players[0].x = 5.0;
        assert!(fresh.tick(1_900, &connections).is_empty(), "throttled");
        assert_eq!(fresh.owner_of(7), Some(1));
        // At 2 s it moves, and both connections are told: the old owner loses the id
        // and the new owner gets it.
        let events = fresh.tick(2_000, &connections);
        assert_eq!(lists(&events), [(1, vec![]), (2, vec![7])]);
        assert_eq!(fresh.owner_of(7), Some(2));
        let holders: usize = [1, 2].iter().map(|c| fresh.owned_by(*c).len()).sum();
        assert_eq!(holders, 1, "never in two lists at once");
    }

    #[test]
    fn leaving_the_range_clears_the_owner_and_a_new_connection_adopts_it_at_once() {
        let mut world = ZombieWorld::new();
        world.insert(zombie(7, 0.0, 0.0));
        world.tick(0, &[conn(1, 10.0, 0.0)]);
        // The owner walks 150 away: out of the 100-square connection radius.
        let events = world.tick(5_000, &[conn(1, 150.0, 0.0)]);
        assert_eq!(world.owner_of(7), None);
        assert_eq!(lists(&events), [(1, vec![])]);
        // Someone else turns up: an unowned zombie is not throttled.
        let events = world.tick(5_001, &[conn(1, 150.0, 0.0), conn(2, 20.0, 0.0)]);
        assert_eq!(world.owner_of(7), Some(2));
        assert_eq!(lists(&events), [(2, vec![7])]);
    }

    #[test]
    fn a_disconnect_hands_the_zombies_to_the_connection_still_there() {
        let mut world = ZombieWorld::new();
        world.insert(zombie(7, 0.0, 0.0));
        world.insert(zombie(8, 1.0, 0.0));
        world.tick(0, &[conn(1, 5.0, 0.0), conn(2, 60.0, 0.0)]);
        assert_eq!(world.owned_by(1), [7, 8]);
        world.connection_gone(1, 100);
        assert_eq!(world.owned_by(1), Vec::<i16>::new());
        let events = world.tick(101, &[conn(2, 60.0, 0.0)]);
        assert_eq!(world.owned_by(2), [7, 8]);
        assert_eq!(lists(&events), [(2, vec![7, 8])]);
    }

    #[test]
    fn on_a_change_the_new_owner_also_gets_a_full_sync_of_each_owned_zombie_in_batches() {
        let mut world = ZombieWorld::new();
        for id in 0..350 {
            world.insert(zombie(id, f32::from(id % 50), 0.0));
        }
        let connections = [conn(1, 10.0, 0.0)];
        let events = world.tick(0, &connections);
        // The list first, then every owned zombie in packets of at most 300.
        assert!(matches!(&events[0], Event::List { to: 1, ids } if ids.len() == 350));
        let syncs: Vec<usize> = events[1..]
            .iter()
            .map(|event| match event {
                Event::Synchronize { to, zombies, .. } => {
                    assert_eq!(*to, 1, "to the new owner itself");
                    zombies.len()
                }
                other => panic!("{other:?}"),
            })
            .collect();
        assert_eq!(syncs, [300, 50]);
        // The owner's list does not change on the next tick: neither list nor state.
        assert!(world.tick(100, &connections).is_empty());
    }

    #[test]
    fn the_list_is_sent_again_periodically_while_a_connection_owns_something() {
        let mut world = ZombieWorld::new();
        world.insert(zombie(7, 0.0, 0.0));
        let connections = [conn(1, 10.0, 0.0), conn(2, 3000.0, 0.0)];
        world.tick(0, &connections);
        assert!(world.tick(LIST_REFRESH_MS - 1, &connections).is_empty());
        let events = world.tick(LIST_REFRESH_MS, &connections);
        // A refresh is the list alone: the state was sent when ownership changed.
        assert_eq!(events.len(), 1);
        assert_eq!(LIST_REFRESH_MS, 3_000);
        assert_eq!(
            lists(&events),
            [(1, vec![7])],
            "the owner only, not the empty one"
        );
        assert!(world.tick(LIST_REFRESH_MS + 1, &connections).is_empty());
    }

    #[test]
    fn a_request_gets_one_full_state_and_leaves_the_owner_alone() {
        let mut world = ZombieWorld::new();
        let mut state = zombie(7, 3.0, 4.0);
        state.health = 55;
        world.insert(state.clone());
        let connections = [conn(1, 10.0, 0.0), conn(2, 20.0, 0.0)];
        world.tick(0, &connections);
        let owner_before = world.owner_of(7);
        let events = world.request(2, &[7, 999], &connections);
        assert_eq!(
            events,
            [Event::Synchronize {
                to: 2,
                has_neighbor_player: true,
                zombies: vec![state],
                reliable: true,
            }]
        );
        assert_eq!(world.owner_of(7), owner_before, "a request grants nothing");
        assert_eq!(world.owned_by(2), Vec::<i16>::new());
        assert_eq!(world.stats.unknown_requests, 1);
        // Only unknown ids: nothing is sent.
        assert!(world.request(2, &[500], &connections).is_empty());
    }

    #[test]
    fn a_request_answer_is_capped_at_three_hundred() {
        let mut world = ZombieWorld::new();
        for id in 0..400 {
            world.insert(zombie(id, 0.0, 0.0));
        }
        let ids: Vec<i16> = (0..400).collect();
        let events = world.request(1, &ids, &[conn(1, 0.0, 0.0)]);
        let Event::Synchronize { zombies, .. } = &events[0] else {
            panic!("a synchronization");
        };
        assert_eq!(zombies.len(), REQUEST_BATCH);
    }

    #[test]
    fn owner_updates_cannot_drop_or_invent_a_fake_dead_origin() {
        let body = nec_proto::zombie::BodyId { id: 33, type_index: 4 };
        let mut world = ZombieWorld::new();
        let mut raised = zombie(7, 0.0, 0.0);
        raised.outfit_id = 123;
        raised.reanimated_body = Some(body);
        world.insert(raised);
        world.zombie_mut(7).unwrap().reanimated_player = false;
        world.insert(zombie(8, 0.0, 0.0));
        let connections = [conn(1, 5.0, 0.0), conn(2, 60.0, 0.0)];
        world.tick(0, &connections);
        let mut ordinary = zombie(8, 1.0, 0.0);
        ordinary.reanimated_body = Some(body);
        world.simulation(1, vec![zombie(7, 1.0, 0.0), ordinary], false, &connections);
        let packet = world.packet(7).unwrap();
        assert_eq!(packet.x, 1.0);
        assert_eq!(packet.outfit_id, 123);
        assert_eq!(packet.reanimated_body, Some(body));
        assert_eq!(world.packet(8).unwrap().x, 1.0);
        assert_eq!(world.packet(8).unwrap().reanimated_body, None);
    }

    #[test]
    fn horde_prediction_origin_does_not_move_the_owner_or_saved_zombie() {
        let mut world = ZombieWorld::new();
        let mut fresh = zombie(382, 10592.0, 10383.0);
        fresh.health = 1000;
        world.insert(fresh.clone());
        world.bind_ordinary_identity(382, 42).unwrap();
        let peers = [conn(1, 10592.0, 10383.0), conn(2, 10606.0, 10380.0), conn(3, 0.0, 0.0)];
        world.tick(0, &peers);
        let mut update = fresh;
        update.x = 0.0;
        update.y = 0.0;
        update.moving = Some(nec_proto::zombie::MovingBlock {
            real_x: 10592.1, real_y: 10383.8, real_z: 0, speed_mod: 1000, prediction_type: 2,
        });
        let events = world.simulation(1, vec![update.clone()], false, &peers);
        assert!(matches!(events.as_slice(), [Event::Synchronize { to: 2, zombies, .. }]
            if zombies == &[update.clone()]));
        world.tick(3000, &peers);
        assert_eq!(world.owner_of(382), Some(1));
        assert_eq!(world.ids_inside((10590.0, 10380.0, 10600.0, 10390.0)), [382]);
        let mut saved = world.ordinary_snapshot(382).unwrap();
        // Also recover pre-fix saves that kept the prediction in the header.
        saved.packet = update.encode();
        let mut restored = ZombieWorld::new();
        restored.restore_ordinary(&saved, 12).unwrap();
        assert_eq!(restored.zombie(12).unwrap().x, 10592.1);
        assert_eq!(restored.zombie(12).unwrap().y, 10383.8);
    }

    #[test]
    fn the_owners_update_is_kept_and_relayed_to_the_others_in_range_but_not_back() {
        let mut world = ZombieWorld::new();
        let mut fresh = zombie(7, 0.0, 0.0);
        fresh.health = 100;
        world.insert(fresh);
        // 1 owns; 2 is in range; 3 is far outside the 100-square radius.
        let connections = [conn(1, 5.0, 0.0), conn(2, 60.0, 0.0), conn(3, 500.0, 0.0)];
        world.tick(0, &connections);
        let mut moved = zombie(7, 4.0, 2.0);
        moved.health = 100;
        let events = world.simulation(1, vec![moved.clone()], false, &connections);
        assert_eq!(
            events,
            [Event::Synchronize {
                to: 2,
                has_neighbor_player: true,
                zombies: vec![moved.clone()],
                reliable: false,
            }],
            "the owner gets no copy of its own, the far client none at all"
        );
        // The registry kept it: a later request returns the new state, not the old.
        let answer = world.request(3, &[7], &connections);
        let Event::Synchronize { zombies, .. } = &answer[0] else {
            panic!("a synchronization");
        };
        assert_eq!(zombies[0], moved);
        assert_eq!(world.zombie(7).unwrap().x, 4.0);
    }

    #[test]
    fn an_update_from_a_connection_that_does_not_own_the_zombie_is_dropped() {
        let mut world = ZombieWorld::new();
        world.insert(zombie(7, 0.0, 0.0));
        let connections = [conn(1, 5.0, 0.0), conn(2, 60.0, 0.0)];
        world.tick(0, &connections);
        let events = world.simulation(
            2,
            vec![zombie(7, 99.0, 99.0), zombie(8, 0.0, 0.0)],
            true,
            &connections,
        );
        assert!(events.is_empty());
        assert_eq!(world.zombie(7).unwrap().x, 0.0, "unchanged");
        assert_eq!(world.stats.not_owner_updates, 1);
        assert_eq!(world.stats.unknown_updates, 1);
    }

    #[test]
    fn accepted_snapshot_target_controls_ownership_until_cleared() {
        let mut world = ZombieWorld::new();
        let standing = zombie(7, 0.0, 0.0);
        let mut chasing = standing.clone();
        chasing.target = Some(nec_proto::zombie::TargetBlock {
            target: 2, time_since_seen_flesh: 0, sm_param_target_angle: 0,
        });
        let connections = [conn(1, 1.0, 0.0), conn(2, 8.0, 0.0)];
        world.insert(standing.clone());
        world.tick(0, &connections);
        assert_eq!(world.owner_of(7), Some(1));
        world.simulation(2, vec![chasing.clone()], false, &connections);
        assert_eq!(world.zombie(7).unwrap().target, None);
        world.simulation(1, vec![chasing.clone()], true, &connections);
        world.tick(1_999, &connections);
        assert_eq!(world.owner_of(7), Some(1));
        world.tick(2_000, &connections);
        assert_eq!(world.owner_of(7), Some(2));
        world.simulation(2, vec![standing], false, &connections);
        world.tick(4_000, &connections);
        assert_eq!(world.owner_of(7), Some(1));
        world.simulation(1, vec![chasing.clone()], false, &connections[..1]);
        assert_eq!(world.zombie(7).unwrap().target, None);
        world.simulation(1, vec![chasing], false, &connections);
        assert_eq!(world.zombie(7).unwrap().target, Some((2, 0)));
        world.connection_gone(2, 4_001);
        assert_eq!(world.zombie(7).unwrap().target, None);
        assert!(world.packet(7).unwrap().target.is_none());
    }

    #[test]
    fn an_idle_snapshot_clears_the_previous_pose_and_target() {
        let mut world = ZombieWorld::new();
        let standing = zombie(7, 0.0, 0.0);
        world.insert(standing.clone());
        let connections = [conn(1, 5.0, 0.0), conn(2, 6.0, 0.0)];
        world.tick(0, &connections);

        let mut knocked_down = standing.clone();
        knocked_down.real_state = Some(28); // OnGround.
        knocked_down.boolean_variables = Some(1 << 8); // IsOnFloor.
        knocked_down.target = Some(nec_proto::zombie::TargetBlock {
            target: 1,
            time_since_seen_flesh: 0,
            sm_param_target_angle: 0,
        });
        let knocked_down_relay =
            world.simulation(1, vec![knocked_down.clone()], true, &connections);
        assert!(matches!(
            &knocked_down_relay[0],
            Event::Synchronize { to: 2, zombies, .. } if zombies == &[knocked_down]
        ));

        world.simulation(1, vec![standing.clone()], false, &connections);
        let snapshot = world.request(2, &[7], &connections);
        assert!(matches!(
            &snapshot[0],
            Event::Synchronize { to: 2, zombies, .. } if zombies == &[standing]
        ));
    }

    #[test]
    fn the_neighbour_flag_is_true_only_when_another_player_is_within_range_of_the_receiver() {
        // A fixed 120 squares in both axes, whatever the connection's relevantRange.
        let near = [conn(1, 0.0, 0.0), conn(2, 119.0, 119.0)];
        assert!(has_neighbor_player(1, &near));
        assert!(has_neighbor_player(2, &near));
        assert!(has_neighbor_player(
            1,
            &[conn(1, 0.0, 0.0), conn(2, 120.0, 0.0)]
        ));
        let far = [conn(1, 0.0, 0.0), conn(2, 121.0, 0.0)];
        assert!(!has_neighbor_player(1, &far));
        // Not a multiple of relevantRange: a range-30 connection has the same 120.
        let wide = [
            Connection::at(1, 30, 0.0, 0.0),
            Connection::at(2, 30, 121.0, 0.0),
        ];
        assert!(!has_neighbor_player(1, &wide));
        let tiny = [
            Connection::at(1, 3, 0.0, 0.0),
            Connection::at(2, 3, 119.0, 0.0),
        ];
        assert!(has_neighbor_player(1, &tiny));
        // A lone player has no neighbour, and its own players do not count.
        let mut two_players = conn(1, 0.0, 0.0);
        two_players
            .players
            .push(crate::zombie_owner::Player::alive_at(5.0, 5.0));
        assert!(!has_neighbor_player(1, &[two_players]));
        assert!(!has_neighbor_player(9, &near), "an unknown connection");
        // A connection that is not fully connected is not a neighbour.
        let mut half = conn(2, 5.0, 0.0);
        half.fully_connected = false;
        assert!(!has_neighbor_player(1, &[conn(1, 0.0, 0.0), half]));
    }

    #[test]
    fn the_flag_in_a_relay_follows_the_receivers_neighbours_not_the_senders() {
        let mut world = ZombieWorld::new();
        world.insert(zombie(7, 0.0, 0.0));
        // 1 owns. 2 is in range of the zombie but 150 from 1: its own neighbour test
        // (against 1 and 3) decides. 3 sits next to 2.
        let connections = [conn(1, -40.0, 0.0), conn(2, 70.0, 0.0), conn(3, 75.0, 0.0)];
        world.tick(0, &connections);
        let events = world.simulation(1, vec![zombie(7, 0.0, 1.0)], true, &connections);
        let flags: Vec<(ConnId, bool)> = events
            .iter()
            .filter_map(|e| match e {
                Event::Synchronize {
                    to,
                    has_neighbor_player,
                    ..
                } => Some((*to, *has_neighbor_player)),
                _ => None,
            })
            .collect();
        assert_eq!(flags, [(2, true), (3, true)]);
        // Now only 1 and 2, 150 apart (both still in range of the zombie): past the fixed 120.
        let mut apart = ZombieWorld::new();
        apart.insert(zombie(7, 0.0, 0.0));
        let pair = [conn(1, -75.0, 0.0), conn(2, 75.0, 0.0)];
        apart.tick(0, &pair);
        let owner = apart.owner_of(7).unwrap();
        let events = apart.simulation(owner, vec![zombie(7, 0.0, 1.0)], true, &pair);
        let Event::Synchronize {
            has_neighbor_player,
            ..
        } = &events[0]
        else {
            panic!("a synchronization");
        };
        assert!(
            !has_neighbor_player,
            "150 apart is outside the fixed 120 squares"
        );
    }

    #[test]
    fn a_dead_zombie_with_no_owner_dies_at_once_and_the_clients_in_range_forget_it() {
        let mut world = ZombieWorld::new();
        world.insert(zombie(7, 0.0, 0.0));
        world.zombie_mut(7).unwrap().dead = true;
        let events = world.tick(0, &[conn(1, 10.0, 0.0), conn(2, 900.0, 0.0)]);
        assert!(world.is_empty());
        assert_eq!(
            events,
            [Event::Delete {
                to: 1,
                ids: vec![7]
            }]
        );
    }

    #[test]
    fn a_dead_zombie_keeps_its_owner_until_it_is_on_the_ground() {
        let mut world = ZombieWorld::new();
        world.insert(zombie(7, 0.0, 0.0));
        let connections = [conn(1, 10.0, 0.0), conn(2, 30.0, 0.0)];
        world.tick(0, &connections);
        world.zombie_mut(7).unwrap().dead = true;
        // The closer challenger does not take a dead zombie.
        let swapped = [conn(1, 90.0, 0.0), conn(2, 1.0, 0.0)];
        world.tick(10_000, &swapped);
        assert_eq!(world.owner_of(7), Some(1));
        world.zombie_mut(7).unwrap().on_ground = true;
        world.tick(10_001, &swapped);
        assert_eq!(world.owner_of(7), None);
    }

    #[test]
    fn a_removed_zombie_is_deleted_on_the_owner_and_the_clients_that_can_see_it() {
        let mut world = ZombieWorld::new();
        world.insert(zombie(7, 0.0, 0.0));
        let connections = [conn(1, 10.0, 0.0), conn(2, 60.0, 0.0), conn(3, 900.0, 0.0)];
        world.tick(0, &connections);
        let events = world.remove(7, &connections);
        let to: Vec<ConnId> = events
            .iter()
            .map(|event| match event {
                Event::Delete { to, .. } => *to,
                other => panic!("{other:?}"),
            })
            .collect();
        assert_eq!(to, [1, 2]);
        assert!(world.remove(7, &connections).is_empty());
    }

    #[test]
    fn a_population_removal_batch_combines_only_each_recipients_visible_ids() {
        let mut world = ZombieWorld::new();
        for (id, x) in [(7, 0.0), (8, 0.0), (9, 900.0)] {
            world.insert(zombie(id, x, 0.0));
        }
        let connections = [conn(1, 0.0, 0.0), conn(2, 900.0, 0.0)];
        world.tick(0, &connections);
        assert_eq!(
            world.remove_many(&[7, 8, 9], &connections),
            [
                Event::Delete { to: 1, ids: vec![7, 8] },
                Event::Delete { to: 2, ids: vec![9] },
            ],
        );
        assert!(world.is_empty());
    }

    #[test]
    fn round_robin_obeys_the_same_owner_change_throttle_as_normal_arbitration() {
        let mut world = ZombieWorld::new();
        world.switch_each_update = true;
        world.insert(zombie(7, 0.0, 0.0));
        let connections = [conn(1, 10.0, 0.0), conn(2, 10.0, 0.0)];
        let mut owners = Vec::new();
        for now in [0, 10, 1999, 2000, 3999, 4000, 6000] {
            world.tick(now, &connections);
            owners.push(world.owner_of(7).unwrap());
        }
        assert_eq!(owners, [1, 1, 1, 2, 2, 1, 2]);
        // With one player the option does nothing.
        let mut solo = ZombieWorld::new();
        solo.switch_each_update = true;
        solo.insert(zombie(7, 0.0, 0.0));
        solo.tick(0, &[conn(1, 10.0, 0.0)]);
        solo.tick(5, &[conn(1, 10.0, 0.0)]);
        assert_eq!(solo.owner_of(7), Some(1));
    }

    #[test]
    fn burning_owner_updates_relay_small_losses_but_do_not_apply_discrete_hits() {
        let mut world = ZombieWorld::new();
        let mut packet = zombie(7, 0., 0.);
        packet.health = 1000;
        world.insert(packet.clone());
        packet.boolean_variables = Some(1 << 6);
        let peers = [conn(1, 0., 0.), conn(2, 20., 0.)];
        world.tick(0, &peers);
        world.tick(1000, &peers);
        packet.health = 990;
        let events = world.simulation(1, vec![packet.clone()], false, &peers);
        assert!(matches!(&events[..], [Event::Synchronize { to: 2, zombies, .. }] if zombies[0].health == 990));
        assert_eq!(world.health(7), Some(0.99));
        world.tick(2000, &peers);
        packet.health = 980;
        world.simulation(1, vec![packet.clone()], false, &peers);
        for health in [1000, 0, 700] {
            packet.health = health;
            world.simulation(1, vec![packet.clone()], false, &peers);
            assert_eq!(world.health(7), Some(0.98));
        }
        world.take_health(7, 0.28).unwrap();
        assert!((world.health(7).unwrap() - 0.7).abs() < 0.0001);
    }

    #[test]
    fn owner_snapshots_neither_restore_health_nor_charge_the_same_hit_twice() {
        let mut world = ZombieWorld::new();
        let mut fresh = zombie(7, 0.0, 0.0);
        fresh.health = 100;
        world.insert(fresh);
        let connections = [conn(1, 0.0, 0.0)];
        world.tick(0, &connections);
        let mut update = zombie(7, 0.0, 0.0);
        update.health = 40; // A snapshot can already reflect the preceding swing.
        world.simulation(1, vec![update], false, &connections);
        assert_eq!(world.take_health(7, 0.060), Some((0.0, 0.0, 0, false)));
        let mut update = zombie(7, 1.0, 1.0);
        update.health = 100; // the owner still says 100
        world.simulation(1, vec![update], false, &connections);
        assert_eq!(
            world.take_health(7, 0.060),
            Some((1.0, 1.0, 0, true)),
            "100 - 60 - 60"
        );
    }
}

#[cfg(test)]
mod smoke_trap_tests {
    use super::*;
    #[test]
    fn smoke_disorients_only_zombies_on_affected_floor_and_square() {
        let mut world = ZombieWorld::default();
        for (id,z) in [(1,0),(2,1)] {
            let mut packet = ZombiePacket::new(id,10.5,20.5);
            packet.z = Some(z);
            packet.real_state = Some(10);
            world.insert(packet);
        }
        let affected = world.disorient_in_smoke(&[(10,20,0)]);
        assert_eq!(affected.len(),1);
        assert_eq!(affected[0].id,1);
        assert_eq!(affected[0].real_state,Some(0));
        assert_eq!(affected[0].target.unwrap().target,-1);
        assert_eq!(world.packet(2).unwrap().real_state,Some(10));
    }
}

#[cfg(test)]
mod ordinary_snapshot_tests {
    use super::*;
    #[test]
    fn zombie_stagger_checks_planar_distance_and_keeps_the_current_floor() {
        let mut world = ZombieWorld::new();
        let mut packet = ZombiePacket::new(7, 1.0, 20.0);
        packet.z = Some(2);
        world.insert(packet);
        assert!(world.apply_stagger(7, [0.0, 21.0, 2.0, 1.0]));
        assert_eq!(world.packet(7).unwrap().y, 20.0);
        assert!(!world.apply_stagger(7, [4.0, 22.5, 2.0, 1.0]));
        assert!(world.apply_stagger(7, [4.0, 22.4, 3.0, 1.0]));
        let packet = world.packet(7).unwrap();
        assert_eq!((packet.x, packet.y, packet.z), (4.0, 22.4, Some(2)));
    }

    #[test]
    fn ordinary_snapshot_preserves_health_and_identity_under_id_remap() {
        let mut world = ZombieWorld::new();
        let mut packet = ZombiePacket::new(7,10.5,20.5);
        packet.health=1000;
        world.insert(packet);
        world.bind_ordinary_identity(7,42).unwrap();
        world.take_health(7,0.123456);
        let saved=world.ordinary_snapshot(7).unwrap();
        let health=world.health(7).unwrap();
        let mut restored=ZombieWorld::new();
        restored.restore_ordinary(&saved,9).unwrap();
        assert_eq!(restored.health(9),Some(health));
        assert_eq!(restored.ordinary_snapshot(9).unwrap().identity,42);
        assert_eq!(restored.owner_of(9),None);
        assert!(restored.restore_ordinary(&saved,10).is_err());
        assert!(restored.bind_ordinary_identity(9,43).is_err());
        restored.kill(9);
        assert_eq!(restored.ordinary_online_id(42),None);
        restored.restore_ordinary(&saved,10).unwrap();
        assert_eq!(restored.ordinary_online_id(42),Some(10));
        restored.insert(ZombiePacket::new(10,1.0,2.0));
        assert_eq!(restored.ordinary_online_id(42),None);
        restored.restore_ordinary(&saved,11).unwrap();
        restored.remove(11,&[]);
        assert_eq!(restored.ordinary_online_id(42),None);
    }
}
