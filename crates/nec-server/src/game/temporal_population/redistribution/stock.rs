use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

use nec_game::loot::Rng;
use nec_persist::{Key, StoreWrite};
use nec_proto::zombie::{PfbData, ZombiePacket};
use serde::{Deserialize, Serialize};

use super::{
    Coord, EAST, Game, NORTH, SOUTH, WEST, cell_of, neighbors, square_chunk,
};
use crate::game::temporal_population::{SERVER_CELL_SIDE, SIDE, chunk_at};

const PREFIX: &str = "zombie:redistribution:route:";
const MIN_DONORS: usize = 6;
const MAX_GROUP: usize = 5;
const DIRECT_LOOK_AHEAD: i32 = 10;
const MAX_ROUTE_TILES: usize = 90_000;
const MOVEMENT_INTERVAL_MS: u64 = 100;
// Stock's open-ground step uses 0.06 × (60 / 10) × 0.8 per worker update.
const TILES_PER_UPDATE: f32 = 0.288;

#[derive(Clone, Debug, Deserialize, Serialize)]
pub(in crate::game::temporal_population) struct StockRoute {
    goal: Coord,
    // Reversed so that advancing the route can remove the next step cheaply.
    remaining: Vec<Coord>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    followers: Vec<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    segment_start: Option<Coord>,
    #[serde(default)]
    direct: bool,
    // Older saved routes can finish with the wall-following planner.
    #[serde(default)]
    direct_only: bool,
    #[serde(skip)]
    planned_from: Option<(Coord, u64)>,
    // The full member rows stay at the last handoff while this group travels.
    // A newer independent position always supersedes the shared pose.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pose: Option<GroupPose>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
struct GroupPose {
    base: (f32, f32),
    position: (f32, f32),
    angle: f32,
}

fn route_key(id: u64) -> Key {
    Key::Meta(format!("{PREFIX}{id}"))
}

fn tile(packet: &ZombiePacket) -> Coord {
    position_tile((packet.x, packet.y))
}

fn position_tile((x, y): (f32, f32)) -> Coord {
    (x.floor() as i32, y.floor() as i32)
}

fn center((x, y): Coord) -> (f32, f32) {
    (x as f32 + 0.5, y as f32 + 0.5)
}

fn chunk_center((x, y): Coord) -> Coord {
    (x * 8 + 4, y * 8 + 4)
}

fn server_cell_edge((x, y): Coord) -> bool {
    let side = SERVER_CELL_SIDE * 8;
    [x, y].into_iter().any(|coordinate| {
        let offset = coordinate.rem_euclid(side);
        offset == 0 || offset == side - 1
    })
}

fn destination_goals(
    chunks: Vec<Coord>,
    floor: &HashMap<Coord, u8>,
    counts: &HashMap<Coord, u32>,
) -> Vec<Coord> {
    // Stock scans the entire chunk with the solid, water and room mask.
    // The destination is still the center even if that square is blocked.
    let open_chunks: HashSet<_> = floor.keys().copied().map(square_chunk).collect();
    chunks
        .into_iter()
        .filter(|chunk| !counts.contains_key(chunk) && open_chunks.contains(chunk))
        .map(chunk_center)
        .collect()
}

impl StockRoute {
    pub(super) fn write(&self, id: u64) -> StoreWrite {
        StoreWrite::put(
            route_key(id),
            serde_json::to_vec(self).expect("integer route"),
        )
    }

    fn apply_goal(&self, packet: &mut ZombiePacket) {
        let (x, y) = center(self.goal);
        packet.pfb = Some(PfbData {
            goal: PfbData::GOAL_LOCATION,
            target: None,
            position: Some([x, y, 0.0]),
        });
        packet.target = None;
        packet.real_state = Some(3); // Stock ZombieState.PathFind.
        packet.moving = None;
    }

    fn members(&self, lead: u64) -> impl Iterator<Item = u64> + '_ {
        std::iter::once(lead).chain(self.followers.iter().copied())
    }
}

impl Game {
    // Stock creates the whole virtual population at first visit. Our compact
    // plans already have the tile rolls but need durable IDs before moving.
    // Defer the cell clock until all its dense donors have been considered.
    pub(super) fn prepare_virtual_donors(
        &mut self,
        population: &nec_game::population::Population,
        cell: Coord,
        loaded: &BTreeSet<Coord>,
        budget: &mut usize,
    ) -> bool {
        let row = &self.population_history.cells[&cell];
        let Some(quota) = &row.stock_quota else { return true };
        if row.cleared_initial {
            return true;
        }
        let candidates: Vec<_> = quota.initial.iter().enumerate()
            .filter(|&(_, &n)| n as usize >= MIN_DONORS)
            .map(|(i, &n)| (chunk_at(cell, i as u16), n as usize))
            .filter(|(at, _)| !loaded.contains(at) && !self.spawned_chunks.contains(at))
            .take(*budget + 1)
            .collect();
        let Some(map) = self.map.clone() else { return true };
        for ((wx, wy), count) in candidates {
            if *budget == 0 {
                return false;
            }
            if self.zombies.len() + count > nec_game::zombies::MAX_LIVE_ZOMBIES {
                // Existing donors can still migrate when IDs are exhausted.
                return true;
            }
            *budget -= 1;
            if let Some(chunk) = map.chunk(wx, wy) {
                self.spawn_chunk_zombies(population, wx, wy, &chunk);
                if self.chunk_needs_zombies(wx, wy) {
                    return false;
                }
            }
        }
        true
    }

    pub(super) fn stock_redistribution_occupancy(
        &self,
        loaded: &BTreeSet<Coord>,
        ordinary: &[i16],
    ) -> HashMap<Coord, u32> {
        let moving: HashSet<_> = self
            .population_history
            .redistribution_routes
            .iter()
            .flat_map(|(&lead, route)| route.members(lead))
            .collect();
        let mut counts = HashMap::new();
        for &id in ordinary {
            let Some(packet) = self.zombies.packet(id) else {
                continue;
            };
            let chunk = square_chunk(tile(packet));
            // Stock hands loaded chunks' records to Java and keeps active
            // offscreen groups in a separate worker list.
            if loaded.contains(&chunk)
                || self
                    .zombies
                    .ordinary_identity(id)
                    .is_some_and(|identity| moving.contains(&identity))
                || !self.zombies.health(id).is_some_and(|health| health > 0.0)
            {
                continue;
            }
            *counts.entry(chunk).or_default() += 1;
        }
        counts
    }

    pub(in crate::game::temporal_population) fn load_redistribution_routes(
        &mut self,
    ) -> std::io::Result<()> {
        let mut routes = BTreeMap::new();
        let mut stale = Vec::new();
        for (key, bytes) in self.inventory.store().meta_entries(PREFIX)? {
            let id = key[PREFIX.len()..]
                .parse::<u64>()
                .map_err(|_| std::io::Error::other("invalid redistribution route identity"))?;
            let mut route: StockRoute = serde_json::from_slice(&bytes)?;
            let cell = cell_of(square_chunk(route.goal));
            let valid_path = if route.direct {
                route.remaining.is_empty() && route.segment_start.is_none()
            } else {
                route.remaining.first() == Some(&route.goal)
            };
            if !valid_path
                || route.remaining.len() > MAX_ROUTE_TILES
                || route.followers.len() >= MAX_GROUP
                || route.followers.contains(&id)
                || route
                    .remaining
                    .iter()
                    .any(|&at| cell_of(square_chunk(at)) != cell)
                || route
                    .remaining
                    .iter()
                    .copied()
                    .zip(route.remaining.iter().copied().skip(1))
                    .any(|(a, b)| !adjacent(a, b))
            {
                return Err(std::io::Error::other("invalid redistribution route"));
            }
            if let Some(pose) = route.pose.take() {
                if !pose.angle.is_finite() || [pose.base, pose.position].into_iter().any(|at|
                    !at.0.is_finite() || !at.1.is_finite() || cell_of(square_chunk(position_tile(at))) != cell)
                {
                    return Err(std::io::Error::other("invalid redistribution pose"));
                }
                // Fold the last shared step into surviving members even when the
                // lead disappeared before route cleanup. Keep newer owner saves.
                let mut valid_lead = false;
                let mut restored = HashSet::new();
                for member in route.members(id) {
                    let Some(mut p) = self.idle_route_packet(member).cloned() else { continue };
                    if (p.x, p.y) != pose.base {
                        continue;
                    }
                    (p.x, p.y) = pose.position;
                    p.dir_angle_rads = pose.angle;
                    stale.push(self.ordinary_record_write(&p).map_err(std::io::Error::other)?);
                    self.zombies.relocate_unowned(p);
                    valid_lead |= member == id;
                    restored.insert(member);
                }
                if !valid_lead {
                    stale.push(StoreWrite::delete(route_key(id)));
                    continue;
                }
                route.followers.retain(|member| restored.contains(member));
                stale.push(route.write(id));
            }
            let Some(online) = self.zombies.ordinary_online_id(id) else {
                stale.push(StoreWrite::delete(route_key(id)));
                continue;
            };
            let Some(mut packet) = self.zombies.packet(online).cloned() else {
                continue;
            };
            let at = tile(&packet);
            let origin = route.segment_start.unwrap_or(at);
            if cell_of(square_chunk(origin)) != cell
                || route.remaining.last().is_some_and(|&next| {
                    !adjacent(origin, next)
                        || !(origin.0.min(next.0)..=origin.0.max(next.0)).contains(&at.0)
                        || !(origin.1.min(next.1)..=origin.1.max(next.1)).contains(&at.1)
                })
            {
                // Combat or an owner update may have saved a newer pose before the next
                // population tick could remove the old route.
                stale.push(StoreWrite::delete(route_key(id)));
                continue;
            }
            // A follower's own save may be newer than the virtual group's save.
            route.followers.retain(|&member| {
                self.idle_route_packet(member)
                    .is_some_and(|other| tile(other) == at)
            });
            for member in &route.followers {
                let mut follower = self
                    .idle_route_packet(*member)
                    .expect("retained follower")
                    .clone();
                route.apply_goal(&mut follower);
                self.zombies.relocate_unowned(follower);
            }
            route.apply_goal(&mut packet);
            self.zombies.relocate_unowned(packet);
            routes.insert(id, route);
        }
        if !stale.is_empty() {
            self.inventory.store_mut().commit(&stale)?;
        }
        self.population_history.redistribution_routes = routes;
        Ok(())
    }

    pub(super) fn plan_stock_routes(
        &self,
        cell: Coord,
        sources: &BTreeMap<Coord, Vec<&ZombiePacket>>,
        counts: &HashMap<Coord, u32>,
    ) -> Vec<(u64, StockRoute, Vec<ZombiePacket>)> {
        let first = chunk_at(cell, 0);
        let last = chunk_at(cell, (SIDE * SIDE - 1) as u16);
        let donors: Vec<_> = sources
            .range(first..=last)
            .filter(|&(&chunk, packets)| cell_of(chunk) == cell && packets.len() >= MIN_DONORS)
            .collect();
        if donors.is_empty() {
            return Vec::new();
        }

        let chunks: Vec<_> = (0..(SIDE * SIDE) as u16)
            .map(|i| chunk_at(cell, i))
            .collect();
        let floor = self.redistribution_walkable(chunks.iter().copied());
        // A reserved group in an unserved chunk occupies that destination
        // even when it is too small to donate.
        let quota = self.population_history.cells.get(&cell)
            .filter(|row| !row.cleared_initial)
            .and_then(|row| row.stock_quota.as_ref());
        let chunks = chunks.into_iter().enumerate().filter_map(|(i, chunk)| {
            (self.spawned_chunks.contains(&chunk) || quota.is_none_or(|q| q.initial[i] == 0))
                .then_some(chunk)
        }).collect();
        let goals = destination_goals(chunks, &floor, counts);
        if goals.is_empty() {
            return Vec::new();
        }
        let mut rng = Rng::new(
            self.zombie_seed
                ^ self.world_age.to_bits()
                ^ (u64::from(cell.0 as u32) << 32)
                ^ u64::from(cell.1 as u32),
        );
        let migrating: HashSet<_> = self
            .population_history
            .redistribution_routes
            .iter()
            .flat_map(|(&lead, route)| route.members(lead))
            .collect();
        let mut result = Vec::new();
        for (_, packets) in donors {
            let mut eligible: Vec<_> = packets
                .iter()
                .copied()
                .filter_map(|packet| {
                    let id = self.zombies.ordinary_identity(packet.id)?;
                    (packet.boolean_variables.unwrap_or(0) & 1 == 0
                        && floor.contains_key(&tile(packet))
                        && !migrating.contains(&id))
                    .then_some((id, packet))
                })
                .collect();
            if eligible.len() < MIN_DONORS {
                continue;
            }
            eligible.sort_unstable_by_key(|&(id, _)| id);
            for group in groups(&floor, eligible, |(_, packet)| tile(packet)) {
                let goal = goals[rng.below(goals.len() as u32) as usize];
                let (lead, packet) = group[0];
                // Stock dedicated servers do not enable Core.bLastStand.
                // Even a blocked direction is queued for the worker to settle.
                let route = StockRoute {
                    goal,
                    remaining: Vec::new(),
                    followers: group[1..].iter().map(|&(id, _)| id).collect(),
                    segment_start: None,
                    direct: true,
                    direct_only: true,
                    pose: None,
                    planned_from: None,
                };
                let packets = group
                    .into_iter()
                    .map(|(_, member)| {
                        let mut member = member.clone();
                        (member.x, member.y) = (packet.x, packet.y);
                        route.apply_goal(&mut member);
                        member
                    })
                    .collect();
                result.push((lead, route, packets));
            }
        }
        result
    }

    fn idle_route_packet(&self, identity: u64) -> Option<&ZombiePacket> {
        let online = self.zombies.ordinary_online_id(identity)?;
        let state = self.zombies.zombie(online)?;
        if state.owner.is_some()
            || state.on_ground
            || state.grappled_by.is_some()
            || state.target.is_some()
            || self.zombie_death_pending(online)
        {
            return None;
        }
        let packet = self.zombies.packet(online)?;
        (packet.z.unwrap_or(0) == 0).then_some(packet)
    }

    pub(in crate::game) fn tick_redistribution_groups(&mut self, now: u64) {
        let clock = &mut self.population_history.last_redistribution_move_ms;
        if self.population_history.redistribution_routes.is_empty() {
            *clock = None;
            self.population_history.route_floors.clear();
            return;
        }
        let elapsed = now.saturating_sub(*clock.get_or_insert(now));
        let distance = if elapsed >= MOVEMENT_INTERVAL_MS {
            // Stock advances once per worker update. Keep the fractional
            // interval for ordinary tick jitter and skip worker updates
            // missed during a stall.
            *clock = Some(now - elapsed % MOVEMENT_INTERVAL_MS);
            let scale = self.simulation_speed(self.clock_fast_forward);
            TILES_PER_UPDATE * scale as f32
        } else {
            0.0
        };
        self.advance_redistribution_routes(distance);
    }

    fn advance_redistribution_routes(&mut self, distance: f32) {
        // Most 0.288-tile updates reuse the same short collision corridor.
        // Keep only the preceding movement step, never a world-sized cache.
        let mut previous = if distance > 0.0 {
            std::mem::take(&mut self.population_history.route_floors)
        } else {
            HashMap::new()
        };
        let mut floors = HashMap::new();
        let mut changes = Vec::new();
        let mut packets = Vec::new();
        let mut travelling_ids = HashSet::new();
        let mut writes = Vec::new();
        for (&id, saved) in &self.population_history.redistribution_routes {
            let Some(lead) = self.idle_route_packet(id) else {
                if distance > 0.0 {
                    // A missing or interrupted lead ends the virtual group.
                    for &member in &saved.followers {
                        if let Some(packet) = self.idle_route_packet(member) {
                            let mut packet = packet.clone();
                            packet.pfb = None;
                            packet.real_state = None;
                            packets.push(packet);
                        }
                    }
                    writes.push(StoreWrite::delete(route_key(id)));
                    changes.push((id, None));
                }
                continue;
            };
            let at = tile(lead);
            // Stock hands off a lead already inside a loaded cell before
            // movement, or a lead on its edge after movement.
            let mut materialize = self.server_cell_loaded(at.0, at.1) && !server_cell_edge(at);
            let chunk = square_chunk(at);
            if !materialize
                && (distance == 0.0
                    || !self.loaded_server_cells.iter().any(|&(x, y)| {
                        cell_of((x * SERVER_CELL_SIDE, y * SERVER_CELL_SIDE)) == cell_of(chunk)
                    }))
            {
                continue;
            }

            let mut route = saved.clone();
            let mut position = (lead.x, lead.y);
            let mut budget = distance;
            let mut replanned = false;
            while !materialize && budget > 0.0 {
                let at = position_tile(position);
                if at == route.goal {
                    route.remaining.clear();
                    route.segment_start = None;
                    route.direct = false;
                    break;
                }
                let revision = self.population_history.redistribution_geometry;
                if !route.direct_only && route.planned_from != Some((at, revision)) {
                    route.planned_from = Some((at, revision));
                    route.segment_start = None;
                    if let Some(path) = self.path_from_current_tile(at, route.goal) {
                        route.remaining = path;
                        route.direct = false;
                    } else {
                        route.remaining.clear();
                        route.direct = true;
                    }
                }
                if route.direct {
                    let end = direct_ray(at, route.goal).last().unwrap_or(at);
                    let key = (square_chunk(at), square_chunk(end));
                    let floor = floors.entry(key).or_insert_with(|| {
                        previous.remove(&key).unwrap_or_else(|| self.route_floor(key))
                    });
                    let allowed = |(x, y)| !self.spawn_refused(x, y, 0);
                    let Some((next, consumed)) =
                        direct_step(floor, position, route.goal, budget, allowed)
                    else {
                        route.direct = false;
                        break;
                    };
                    position = next;
                    budget -= consumed;
                    let at = position_tile(position);
                    materialize = self.server_cell_loaded(at.0, at.1) && server_cell_edge(at);
                    if position == center(route.goal) {
                        route.direct = false;
                        break;
                    }
                    continue;
                }
                let Some(&next) = route.remaining.last() else {
                    break;
                };
                let origin = route.segment_start.unwrap_or(at);
                let key = (square_chunk(origin), square_chunk(next));
                let floor = floors.entry(key).or_insert_with(|| self.route_floor(key));
                let blocked = !can_walk_step(floor, origin, next);
                if blocked || self.spawn_refused(next.0, next.1, 0) {
                    route.remaining.clear();
                    route.segment_start = None;
                    // Stock builds a fresh route from the lead's current
                    // tile before trying the direct fallback. Reuse a cell
                    // grid across groups whose cached routes just closed.
                    let cell = cell_of(square_chunk(at));
                    if blocked && !replanned && cell == cell_of(square_chunk(route.goal)) {
                        replanned = true;
                        self.population_history
                            .redistribution_grids
                            .borrow_mut()
                            .remove(&cell);
                        route.planned_from = None;
                        continue;
                    }
                    route.direct = true;
                    continue;
                }
                let target = center(next);
                let delta = (target.0 - position.0, target.1 - position.1);
                let length = delta.0.hypot(delta.1);
                if budget >= length {
                    position = target;
                    budget -= length;
                    route.remaining.pop();
                    route.segment_start = None;
                } else {
                    let scale = budget / length;
                    position = (position.0 + delta.0 * scale, position.1 + delta.1 * scale);
                    budget = 0.0;
                    route.segment_start = Some(origin);
                }
                let at = position_tile(position);
                materialize = self.server_cell_loaded(at.0, at.1) && server_cell_edge(at);
            }
            let travelling = !materialize && (route.direct || !route.remaining.is_empty());
            if !travelling && !route.followers.is_empty() {
                let position = position_tile(position);
                let key = (square_chunk(position), square_chunk(position));
                let floor = floors
                    .entry(key)
                    .or_insert_with(|| self.redistribution_walkable([key.0]));
                let squares: Vec<_> = local_reachable(floor, position)
                    .into_iter()
                    .filter(|&(x, y)| !self.spawn_refused(x, y, 0))
                    .collect();
                let mut rng = Rng::new(self.zombie_seed ^ id ^ self.world_age.to_bits());
                for member in route.members(id) {
                    let Some(packet) = self.idle_route_packet(member).filter(|p| tile(p) == at)
                    else {
                        continue;
                    };
                    let selected = if squares.is_empty() {
                        position
                    } else {
                        squares[rng.below(squares.len() as u32) as usize]
                    };
                    packets.push(route_packet(packet.clone(), center(selected), materialize));
                }
            } else {
                route.followers.retain(|&member| {
                    self.idle_route_packet(member)
                        .is_some_and(|p| tile(p) == at)
                });
                for member in route.members(id) {
                    let packet = self.idle_route_packet(member).expect("retained member");
                    packets.push(route_packet(
                        packet.clone(),
                        position,
                        travelling || materialize,
                    ));
                }
            }

            writes.push(if travelling {
                let base = saved.pose.as_ref().map_or((lead.x, lead.y), |p| p.base);
                let angle = if position == (lead.x, lead.y) {
                    lead.dir_angle_rads
                } else {
                    (position.1 - lead.y).atan2(position.0 - lead.x)
                };
                route.pose = Some(GroupPose { base, position, angle });
                travelling_ids.extend(route.members(id).filter_map(|m| self.zombies.ordinary_online_id(m)));
                route.write(id)
            } else {
                StoreWrite::delete(route_key(id))
            });
            changes.push((id, travelling.then_some(route)));
        }
        if distance > 0.0 && floors.len() <= 512 {
            self.population_history.route_floors = floors;
        }
        if writes.is_empty() {
            return;
        }
        let updated: HashSet<_> = packets.iter().map(|packet| packet.id).collect();
        for packet in &packets {
            if travelling_ids.contains(&packet.id) {
                continue;
            }
            match self.ordinary_record_write(packet) {
                Ok(write) => writes.push(write),
                Err(error) => {
                    eprintln!("zombie redistribution movement pending: {error}");
                    return;
                }
            }
        }
        // A member that left a moving group for combat or ownership must
        // keep its current pose when the shared record no longer covers it.
        for (lead, _) in &changes {
            let saved = &self.population_history.redistribution_routes[lead];
            if saved.pose.is_none() {
                continue;
            }
            for identity in saved.members(*lead) {
                let Some(online) = self.zombies.ordinary_online_id(identity) else { continue };
                let Some(packet) = self.zombies.packet(online) else { continue };
                if updated.contains(&online) || self.zombie_death_pending(online) {
                    continue;
                }
                let Ok(write) = self.ordinary_record_write(packet) else { return };
                writes.push(write);
            }
        }
        if let Err(error) = self.inventory.store_mut().commit(&writes) {
            eprintln!("zombie redistribution movement pending: {error}");
            return;
        }
        for (id, route) in changes {
            if let Some(route) = route {
                self.population_history
                    .redistribution_routes
                    .insert(id, route);
            } else {
                self.population_history.redistribution_routes.remove(&id);
            }
        }
        for packet in packets {
            self.zombies.relocate_unowned(packet);
        }
        let active_cells: HashSet<_> = self
            .population_history
            .redistribution_routes
            .values()
            .map(|route| cell_of(square_chunk(route.goal)))
            .collect();
        self.population_history
            .redistribution_grids
            .get_mut()
            .retain(|cell, _| active_cells.contains(cell));
    }

    fn path_from_current_tile(&self, at: Coord, goal: Coord) -> Option<Vec<Coord>> {
        let cell = cell_of(square_chunk(at));
        if cell != cell_of(square_chunk(goal)) {
            return None;
        }
        let mut grids = self.population_history.redistribution_grids.borrow_mut();
        let grid = grids.entry(cell).or_insert_with(|| {
            let chunks = (0..(SIDE * SIDE) as u16).map(|i| chunk_at(cell, i));
            let (floor, blocked_edges) = self.route_collision(chunks);
            RouteGrid::new(&floor, blocked_edges)
        });
        grid.movement_path_to(at, goal)
    }

    fn route_floor(&self, ((ax, ay), (bx, by)): (Coord, Coord)) -> HashMap<Coord, u8> {
        self.redistribution_walkable(
            (ax.min(bx)..=ax.max(bx)).flat_map(|x| (ay.min(by)..=ay.max(by)).map(move |y| (x, y))),
        )
    }

    fn route_collision(
        &self,
        chunks: impl IntoIterator<Item = Coord>,
    ) -> (HashMap<Coord, u8>, HashMap<Coord, u8>) {
        let mut blocked_edges = HashMap::new();
        let floor = self.redistribution_collision(chunks, Some(&mut blocked_edges));
        (floor, blocked_edges)
    }
}

pub(in crate::game::temporal_population) fn walking_neighbors(
    floor: &HashMap<Coord, u8>,
    at: Coord,
) -> impl Iterator<Item = Coord> + '_ {
    neighbors(at).filter(move |&next| cardinal_step(floor, at, next))
}

fn cardinal_step(floor: &HashMap<Coord, u8>, at: Coord, next: Coord) -> bool {
    let (leave, enter) = match (next.0 - at.0, next.1 - at.1) {
        (-1, 0) => (WEST, EAST),
        (0, -1) => (NORTH, SOUTH),
        (0, 1) => (SOUTH, NORTH),
        (1, 0) => (EAST, WEST),
        _ => return false,
    };
    floor.get(&at).is_some_and(|edges| edges & leave == 0)
        && floor.get(&next).is_some_and(|edges| edges & enter == 0)
}

fn route_packet(mut packet: ZombiePacket, position: (f32, f32), keep_goal: bool) -> ZombiePacket {
    if position != (packet.x, packet.y) {
        packet.dir_angle_rads = (position.1 - packet.y).atan2(position.0 - packet.x);
        (packet.x, packet.y) = position;
    }
    if !keep_goal {
        packet.pfb = None;
        packet.real_state = None;
    }
    packet
}

fn local_reachable(floor: &HashMap<Coord, u8>, start: Coord) -> Vec<Coord> {
    let source = square_chunk(start);
    let mut reachable = Vec::from([start]);
    let mut visited = HashSet::from([start]);
    let mut cursor = 0;
    while let Some(&at) = reachable.get(cursor) {
        cursor += 1;
        reachable.extend(
            walking_neighbors(floor, at)
                .filter(|&next| square_chunk(next) == source && visited.insert(next)),
        );
    }
    reachable
}

fn groups<T>(
    floor: &HashMap<Coord, u8>,
    mut remaining: Vec<T>,
    position: impl Fn(&T) -> Coord,
) -> Vec<Vec<T>> {
    let mut groups = Vec::new();
    while !remaining.is_empty() {
        let lead = remaining.remove(0);
        let start = position(&lead);
        let reachable = local_reachable(floor, start);
        let mut group = vec![lead];
        while group.len() < MAX_GROUP {
            let Some(index) = remaining
                .iter()
                .position(|member| reachable.contains(&position(member)))
            else {
                break;
            };
            group.push(remaining.remove(index));
        }
        groups.push(group);
    }
    groups
}

fn adjacent(a: Coord, b: Coord) -> bool {
    a != b && a.0.abs_diff(b.0) <= 1 && a.1.abs_diff(b.1) <= 1
}

fn can_walk_step(floor: &HashMap<Coord, u8>, at: Coord, next: Coord) -> bool {
    if at.0 == next.0 || at.1 == next.1 {
        return cardinal_step(floor, at, next);
    }
    // Both sides of the corner must be open. The lead can start the diagonal
    // off-center or resume halfway through it after a save.
    [(at.0, next.1), (next.0, at.1)]
        .into_iter()
        .all(|side| cardinal_step(floor, at, side) && cardinal_step(floor, side, next))
}

fn next_goal_tile(at: Coord, goal: Coord) -> Coord {
    let (dx, dy) = (goal.0 - at.0, goal.1 - at.1);
    // The wall follower recomputes the slope from each tile center as it
    // walks toward the goal. The fallback ray instead keeps its initial slope.
    if dx.abs() > dy.abs() {
        (
            at.0 + dx.signum(),
            (at.1 as f32 + 0.5 + dy as f32 / dx.abs() as f32).floor() as i32,
        )
    } else {
        (
            (at.0 as f32 + 0.5 + dx as f32 / dy.abs() as f32).floor() as i32,
            at.1 + dy.signum(),
        )
    }
}

// The stock fallback accumulates a float from the center of the minor axis
// and truncates each sample. A negative slope at a half-tile tie therefore
// differs from rounding an unsigned offset and applying its sign afterward.
fn direct_ray(start: Coord, goal: Coord) -> impl Iterator<Item = Coord> {
    fixed_ray(start, goal, DIRECT_LOOK_AHEAD, |sample| sample as i32)
}

fn fixed_ray(
    start: Coord,
    goal: Coord,
    limit: i32,
    minor_tile: impl Fn(f32) -> i32,
) -> impl Iterator<Item = Coord> {
    let (dx, dy) = (goal.0 - start.0, goal.1 - start.1);
    let x_major = dx.abs() > dy.abs();
    let (major, minor, mut sample) = if x_major {
        (dx, dy, start.1 as f32 + 0.5)
    } else {
        (dy, dx, start.0 as f32 + 0.5)
    };
    let steps = major.abs();
    let slope = minor as f32 / steps.max(1) as f32;
    (1..=steps.min(limit)).map(move |step| {
        sample += slope;
        let offset = step * major.signum();
        if x_major {
            (start.0 + offset, minor_tile(sample))
        } else {
            (minor_tile(sample), start.1 + offset)
        }
    })
}

fn direct_clear(
    floor: &HashMap<Coord, u8>,
    start: Coord,
    goal: Coord,
    allowed: impl Fn(Coord) -> bool,
) -> bool {
    let mut at = start;
    for next in direct_ray(start, goal) {
        if !allowed(next) || !can_walk_step(floor, at, next) {
            return false;
        }
        at = next;
    }
    true
}

fn direct_step(
    floor: &HashMap<Coord, u8>,
    position: (f32, f32),
    goal: Coord,
    budget: f32,
    allowed: impl Fn(Coord) -> bool,
) -> Option<((f32, f32), f32)> {
    let at = position_tile(position);
    if !direct_clear(floor, at, goal, &allowed) {
        return None;
    }
    let target = center(goal);
    let delta = (target.0 - position.0, target.1 - position.1);
    let length = delta.0.hypot(delta.1);
    let consumed = length.min(budget).min(1.0);
    if consumed == length {
        return Some((target, consumed));
    }
    let scale = consumed / length;
    let next = (position.0 + delta.0 * scale, position.1 + delta.1 * scale);
    let tile = position_tile(next);
    (at == tile || (allowed(tile) && can_walk_step(floor, at, tile))).then_some((next, consumed))
}

const ROUTE_STEPS: [Coord; 8] = [
    (-1, 0),
    (0, -1),
    (0, 1),
    (1, 0),
    (-1, -1),
    (-1, 1),
    (1, -1),
    (1, 1),
];

pub(in crate::game::temporal_population) struct RouteGrid {
    origin: Coord,
    width: usize,
    height: usize,
    exits: Vec<u8>,
    edges: Vec<u8>,
    component: Vec<u32>,
}

impl RouteGrid {
    fn new(
        floor: &HashMap<Coord, u8>,
        blocked_edges: impl IntoIterator<Item = (Coord, u8)>,
    ) -> Self {
        let origin = (
            floor.keys().map(|p| p.0).min().unwrap_or_default(),
            floor.keys().map(|p| p.1).min().unwrap_or_default(),
        );
        let width = floor.keys().map(|p| p.0 - origin.0 + 1).max().unwrap_or(1) as usize;
        let height = floor.keys().map(|p| p.1 - origin.1 + 1).max().unwrap_or(1) as usize;
        let mut grid = Self {
            origin,
            width,
            height,
            exits: vec![0; width * height],
            edges: vec![0; width * height],
            component: vec![0; width * height],
        };
        for (&at, &edges) in floor {
            let index = grid.index(at).expect("known tile");
            grid.edges[index] = edges;
            for (step, (dx, dy)) in ROUTE_STEPS.into_iter().take(4).enumerate() {
                if cardinal_step(floor, at, (at.0 + dx, at.1 + dy)) {
                    grid.exits[index] |= 1 << step;
                }
            }
        }
        for (at, edges) in blocked_edges {
            if let Some(index) = grid.index(at) {
                grid.edges[index] = edges;
            }
        }
        for at in 0..grid.exits.len() {
            for (diagonal, (horizontal, vertical)) in
                [(0, 1), (0, 2), (3, 1), (3, 2)].into_iter().enumerate()
            {
                let mask = (1 << horizontal) | (1 << vertical);
                if grid.exits[at] & mask == mask
                    && grid.exits[grid.neighbor(at, horizontal)] & (1 << vertical) != 0
                    && grid.exits[grid.neighbor(at, vertical)] & (1 << horizontal) != 0
                {
                    grid.exits[at] |= 1 << (4 + diagonal);
                }
            }
        }
        let mut queue = Vec::new();
        let mut component = 0;
        for &tile in floor.keys() {
            let index = grid.index(tile).expect("known tile");
            if grid.component[index] != 0 {
                continue;
            }
            component += 1;
            grid.component[index] = component;
            queue.clear();
            queue.push(index);
            let mut cursor = 0;
            while let Some(&at) = queue.get(cursor) {
                cursor += 1;
                // Diagonals require both cardinal paths, so the cardinal edges
                // already describe every connected component.
                for step in 0..4 {
                    if grid.exits[at] & (1 << step) == 0 {
                        continue;
                    }
                    let next = grid.neighbor(at, step);
                    if grid.component[next] == 0 {
                        grid.component[next] = component;
                        queue.push(next);
                    }
                }
            }
        }
        grid
    }

    fn index(&self, (x, y): Coord) -> Option<usize> {
        let x = usize::try_from(x - self.origin.0).ok()?;
        let y = usize::try_from(y - self.origin.1).ok()?;
        (x < self.width && y < self.height).then(|| y * self.width + x)
    }

    fn neighbor(&self, index: usize, step: usize) -> usize {
        let (dx, dy) = ROUTE_STEPS[step];
        (index as isize + dx as isize + dy as isize * self.width as isize) as usize
    }

    fn open(&self, at: Coord, next: Coord) -> bool {
        let Some(index) = self.index(at) else {
            return false;
        };
        let delta = (next.0 - at.0, next.1 - at.1);
        ROUTE_STEPS
            .iter()
            .position(|&step| step == delta)
            .is_some_and(|step| self.exits[index] & (1 << step) != 0)
    }

    fn wall_step(&self, at: Coord, obstacle: Coord) -> (Coord, Coord) {
        let (dx, dy) = (obstacle.0 - at.0, obstacle.1 - at.1);
        let (step_x, step_y) = clockwise_step(dx, dy);
        let next = (at.0 + step_x, at.1 + step_y);
        if !self.open(at, next) {
            return (at, next);
        }

        // A wall on the shared cardinal edge can end at this step. If the
        // edge on its far side is open, pivot around the tile just vacated.
        let edge = match (dx, dy) {
            (1, 0) => Some((obstacle, WEST)),
            (0, 1) => Some((obstacle, NORTH)),
            (-1, 0) => Some((at, WEST)),
            (0, -1) => Some((at, NORTH)),
            _ => None,
        };
        let end_of_edge = edge.is_some_and(|(owner, flag)| {
            self.index(owner).is_some_and(|i| self.edges[i] & flag != 0)
                && self.open(next, (obstacle.0 + step_x, obstacle.1 + step_y))
        });
        (next, if end_of_edge { at } else { obstacle })
    }

    fn follow_wall(
        &self,
        start: Coord,
        contact: Coord,
        goal: Coord,
        path: &mut Vec<Coord>,
    ) -> Option<Coord> {
        let rejoin: HashSet<_> =
            fixed_ray(start, goal, i32::MAX, |sample| sample.floor() as i32).collect();
        let (dx, dy) = (contact.0 - start.0, contact.1 - start.1);
        let (step_x, step_y) = clockwise_step(dx, dy);
        let side = (start.0 + step_x, start.1 + step_y);
        let mut obstacle = if dx != 0 && dy != 0 && self.open(side, contact) {
            (contact.0 - step_x, contact.1 - step_y)
        } else {
            contact
        };
        let mut at = start;
        let mut visited = HashSet::new();
        let contact_length = path.len();
        let mut returns = 0;
        while path.len() < MAX_ROUTE_TILES && visited.insert((at, obstacle)) {
            let (next, new_obstacle) = self.wall_step(at, obstacle);
            obstacle = new_obstacle;
            if next != at {
                path.push(next);
                if rejoin.contains(&next) {
                    return Some(next);
                }
                at = next;
            }
            // Stock counts a tick on the contact tile after any progress,
            // including a tick spent rotating without moving.
            if at == start && path.len() != contact_length {
                returns += 1;
                if returns == 2 {
                    return None;
                }
            }
        }
        None
    }

    fn path_to(&self, start: Coord, goal: Coord) -> Option<Vec<Coord>> {
        let start_index = self.index(start)?;
        let goal_index = self.index(goal)?;
        if self.component[start_index] == 0
            || self.component[start_index] != self.component[goal_index]
        {
            return None;
        }
        let mut at = start;
        let mut path = Vec::new();
        let mut contacts = HashSet::new();
        while at != goal {
            if path.len() >= MAX_ROUTE_TILES {
                return None;
            }
            let next = next_goal_tile(at, goal);
            if self.open(at, next) {
                path.push(next);
                at = next;
            } else if (at != start || path.is_empty()) && contacts.insert(at) {
                at = self.follow_wall(at, next, goal, &mut path)?;
            } else {
                return None;
            }
        }
        path.reverse();
        Some(path)
    }

    fn movement_path_to(&self, start: Coord, goal: Coord) -> Option<Vec<Coord>> {
        let mut path = self.path_to(start, goal)?;
        // The worker skips to the waypoint after the first return to its
        // starting tile. The planner records the full loop.
        if let Some(first_return) = path.iter().rposition(|&waypoint| waypoint == start) {
            path.truncate(first_return);
        }
        Some(path)
    }
}

fn clockwise_step(dx: i32, dy: i32) -> Coord {
    match (dx, dy) {
        (_, 0) | (0, _) => (-dy, dx),
        _ if dx == dy => (0, dy),
        _ => (dx, 0),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dense_unvisited_chunks_join_offscreen_redistribution_only_once() {
        use crate::game::temporal_population::CellHistory;
        use nec_game::population::{ZombieCount, ZombiePopulation};
        let media = nec_game::find_media_dir().unwrap();
        let data = nec_game::GameData::load(&media, "Muldraugh, KY").unwrap();
        let mut game = Game::new(data.inventory(Box::new(nec_persist::MemoryStore::new()), 31));
        game.set_world(data.world.clone());
        let mut sandbox = data.population.sandbox.clone();
        sandbox.zombies = ZombiePopulation::Stock { selection: ZombieCount::Normal, multiplier: 2.0 };
        let timing = &mut sandbox.population_timing;
        timing.voronoi_noise = false;
        timing.uniform_distribution = false;
        timing.redistribute_hours = 1.0;
        timing.start_multiplier = 1.0;
        timing.peak_multiplier = 1.0;
        game.set_sandbox(sandbox);
        let cell = (32, 45);
        let mut row = CellHistory::new(2.0);
        row.last_redistribution = Some(2.0);
        row.stock_quota = game.build_stock_cell_quota(&game.sandbox, cell, 2.0);
        game.population_history.cells.insert(cell, row);
        game.loaded_server_cells.insert((131, 180));
        game.world_age = 2.9;
        game.redistribute_zombie_population(&data.population);
        assert!(game.spawned_chunks.is_empty());
        game.world_age = 3.1;
        for _ in 0..10 {
            let before = game.spawned_chunks.len();
            game.redistribute_zombie_population(&data.population);
            assert!(game.spawned_chunks.len() - before <= crate::game::temporal_population::OFFSCREEN_CHUNKS_PER_TICK);
        }
        assert!(!game.population_history.redistribution_routes.is_empty());
        let loaded = game.loaded_population_chunks();
        let quota = game.population_history.cells[&cell].stock_quota.as_ref().unwrap();
        for route in game.population_history.redistribution_routes.values() {
            let goal = square_chunk(route.goal);
            let index = crate::game::temporal_population::chunk_index(goal);
            assert!(game.spawned_chunks.contains(&goal) || quota.initial[usize::from(index)] == 0);
        }
        let mut expected = 0;
        for (i, &n) in quota.initial.iter().enumerate() {
            let chunk = chunk_at(cell, i as u16);
            let donor = n as usize >= MIN_DONORS && !loaded.contains(&chunk);
            assert_eq!(game.spawned_chunks.contains(&chunk), donor);
            if donor {
                expected += n as usize;
            }
        }
        assert_eq!(game.zombies.len(), expected);
        let mut restarted = Game::new(game.inventory);
        restarted.load_ordinary_zombies().unwrap();
        restarted.load_population_history().unwrap();
        assert_eq!(restarted.zombies.len(), expected);
        assert_eq!(restarted.spawned_chunks, game.spawned_chunks);
    }

    #[test]
    fn stock_dedicated_group_settles_when_its_direct_heading_is_blocked() {
        let media = nec_game::find_media_dir().unwrap();
        let data = nec_game::GameData::load(&media, "Muldraugh, KY").unwrap();
        let mut game = Game::new(data.inventory(Box::new(nec_persist::MemoryStore::new()), 31));
        game.set_world(data.world.clone());
        game.loaded_server_cells.insert((167, 162));
        let start = (10631.819_336_f32, 10286.362_305_f32);
        let packets = (1..=6)
            .map(|id| {
                let mut packet = ZombiePacket::new(id, start.0, start.1);
                packet.health = 825;
                packet
            })
            .collect();
        game.commit_population_batch(packets, Vec::new()).unwrap();
        let source = square_chunk(position_tile(start));
        let cell = cell_of(source);
        let goal = (10620, 10412);
        let counts = (0..(SIDE * SIDE) as u16)
            .map(|i| chunk_at(cell, i))
            .filter(|&chunk| chunk != square_chunk(goal))
            .map(|chunk| (chunk, 1))
            .collect();
        let donors = game
            .zombies
            .ordinary_ids()
            .into_iter()
            .map(|id| game.zombies.packet(id).unwrap())
            .collect();
        let routes = game.plan_stock_routes(cell, &BTreeMap::from([(source, donors)]), &counts);
        assert_eq!(routes.len(), 2);
        for (lead, route, packets) in routes {
            assert!(route.direct_only);
            assert_eq!(route.goal, goal);
            game.population_history.redistribution_routes.insert(lead, route);
            for packet in packets {
                game.zombies.relocate_unowned(packet);
            }
        }
        for frame in 0..=6 {
            game.tick_redistribution_groups(frame * 100);
        }
        let packet = game.zombies.packet(1).unwrap();
        assert_eq!((packet.x, packet.y), (10631.666_992, 10288.084_961));
        game.tick_redistribution_groups(700);
        assert!(game.population_history.redistribution_routes.is_empty());
        for id in 1..=5 {
            let packet = game.zombies.packet(id).unwrap();
            assert_eq!(square_chunk(tile(packet)), square_chunk((10631, 10288)));
            assert_eq!((packet.x, packet.y), center(tile(packet)));
            assert!(packet.pfb.is_none());
        }
    }

    #[test]
    fn stock_redistribution_movement_skips_a_loop_back_to_its_start() {
        let media = nec_game::find_media_dir().unwrap();
        let data = nec_game::GameData::load(&media, "Muldraugh, KY").unwrap();
        let mut game = Game::new(data.inventory(Box::new(nec_persist::MemoryStore::new()), 31));
        game.set_world(data.world.clone());
        let chunks = (0..(SIDE * SIDE) as u16).map(|i| chunk_at((41, 40), i));
        let (floor, blocked_edges) = game.route_collision(chunks);
        let grid = RouteGrid::new(&floor, blocked_edges);
        let start = (10628, 10280);
        let goal = (10631, 10273);
        let planned = grid.path_to(start, goal).unwrap();
        assert_eq!(planned.last(), Some(&(10628, 10279)));
        assert!(planned.contains(&start));
        let movement = grid.movement_path_to(start, goal).unwrap();
        assert_eq!(movement.last(), Some(&(10629, 10280)));
        assert_eq!(movement.first(), Some(&goal));
    }

    #[test]
    fn stock_destination_chunk_requires_any_open_square_and_no_zombies() {
        let chunks = vec![(0, 0), (1, 0), (2, 0), (3, 0)];
        let floor = HashMap::from([((0, 0), NORTH), ((8, 0), 0), ((28, 4), 0)]);
        let counts = HashMap::from([((1, 0), 1)]);
        assert_eq!(
            destination_goals(chunks, &floor, &counts),
            [(4, 4), (28, 4)]
        );
    }

    #[test]
    fn stock_destination_occupancy_uses_stationary_virtual_records() {
        let media = nec_game::find_media_dir().unwrap();
        let data = nec_game::GameData::load(&media, "Muldraugh, KY").unwrap();
        let mut game = Game::new(data.inventory(Box::new(nec_persist::MemoryStore::new()), 31));
        let mut packets = vec![
            ZombiePacket::new(1, 4.5, 4.5),
            ZombiePacket::new(2, 12.5, 4.5),
            ZombiePacket::new(3, 20.5, 4.5),
            ZombiePacket::new(4, 20.5, 4.5),
        ];
        for packet in &mut packets {
            packet.health = 825;
        }
        game.commit_population_batch(packets, Vec::new()).unwrap();
        let lead = game.zombies.ordinary_identity(3).unwrap();
        let follower = game.zombies.ordinary_identity(4).unwrap();
        game.population_history.redistribution_routes.insert(
            lead,
            StockRoute {
                goal: (28, 4),
                remaining: Vec::new(),
                followers: vec![follower],
                segment_start: None,
                direct: true,
                direct_only: false,
                pose: None,
                planned_from: None,
            },
        );
        let ordinary = game.zombies.ordinary_ids();
        let loaded = BTreeSet::from([(0, 0)]);
        assert_eq!(
            game.stock_redistribution_occupancy(&loaded, &ordinary),
            HashMap::from([((1, 0), 1)])
        );
        assert_eq!(
            game.stock_redistribution_occupancy(&BTreeSet::new(), &ordinary),
            HashMap::from([((0, 0), 1), ((1, 0), 1)])
        );
    }

    #[test]
    fn stock_destination_pool_matches_the_live_and_virtual_occupancy_swap() {
        let media = nec_game::find_media_dir().unwrap();
        let data = nec_game::GameData::load(&media, "Muldraugh, KY").unwrap();
        let mut game = Game::new(data.inventory(Box::new(nec_persist::MemoryStore::new()), 31));
        game.set_world(data.world.clone());
        game.set_relevant_range(1, 13);
        let donor = (1328, 1285);
        let other = (1341, 1307);
        let empty = (1342, 1307);
        let chunks = [donor, other, empty];
        let floor = game.redistribution_walkable(chunks);
        let packets = (1..=8)
            .map(|id| {
                let (x, y) = if id <= 6 {
                    (10631.5, 10286.5)
                } else {
                    (10729.5, 10461.5)
                };
                let mut packet = ZombiePacket::new(id, x, y);
                packet.health = 825;
                packet
            })
            .collect();
        game.commit_population_batch(packets, Vec::new()).unwrap();

        // The stock dedicated worker reported six virtual zombies in the
        // donor chunk while the observer saw two real zombies in the other.
        // After the observer returned, the stock counts were zero and two.
        for (pose, occupied, count, admitted) in [
            ((10725.0, 10455.0, 0.0), donor, 6, other),
            ((10631.0, 10286.0, 0.0), other, 2, donor),
        ] {
            game.positions.insert(1, pose);
            game.update_loaded_server_cells();
            let counts = game.stock_redistribution_occupancy(
                &game.loaded_population_chunks(),
                &game.zombies.ordinary_ids(),
            );
            assert_eq!(counts, HashMap::from([(occupied, count)]));
            assert_eq!(
                destination_goals(chunks.to_vec(), &floor, &counts),
                [chunk_center(admitted), chunk_center(empty)]
            );
        }
    }

    #[test]
    fn stock_redistribution_splits_connected_donors_into_groups_of_five() {
        let floor: HashMap<_, _> = (0..21)
            .map(|x| ((x, 0), if x == 6 { WEST } else { 0 }))
            .collect();
        let donors = vec![
            (1, 0),
            (6, 0),
            (2, 0),
            (2, 0),
            (3, 0),
            (4, 0),
            (5, 0),
            (7, 0),
        ];
        assert_eq!(
            groups(&floor, donors, |&at| at),
            [
                vec![(1, 0), (2, 0), (2, 0), (3, 0), (4, 0)],
                vec![(6, 0), (7, 0)],
                vec![(5, 0)],
            ]
        );
        assert!(
            RouteGrid::new(&floor, [])
                .path_to((1, 0), (20, 0))
                .is_none()
        );
        let path = RouteGrid::new(&floor, []).path_to((6, 0), (20, 0)).unwrap();
        assert_eq!(path.first(), Some(&(20, 0)));
        assert_eq!(path.last(), Some(&(7, 0)));
        assert_eq!(path.len(), 14);
    }

    #[test]
    fn stock_redistribution_uses_open_diagonals_and_routes_around_closed_corners() {
        let mut floor: HashMap<_, _> = (0..5)
            .flat_map(|x| (0..5).map(move |y| ((x, y), 0)))
            .collect();
        let goal = (4, 4);
        assert_eq!(
            RouteGrid::new(&floor, []).path_to((0, 0), goal).unwrap(),
            [(4, 4), (3, 3), (2, 2), (1, 1)],
        );
        // A wall that blocks one side of the diagonal forces a detour.
        floor.insert((1, 1), WEST);
        assert!(!can_walk_step(&floor, (0, 0), (1, 1)));
        let mut at = (0, 0);
        let path = RouteGrid::new(&floor, []).path_to(at, goal).unwrap();
        assert!(path.len() > 4);
        for &next in path.iter().rev() {
            assert!(can_walk_step(&floor, at, next));
            at = next;
        }
        assert_eq!(at, goal);
    }

    #[test]
    fn stock_redistribution_follows_obstacles_clockwise_back_to_the_goal_ray() {
        let floor: HashMap<_, _> = (10..=14)
            .flat_map(|x| (9..=13).map(move |y| ((x, y), 0)))
            .collect();
        let start = (10, 11);
        let goal = (14, 11);
        let mut blocked_square = floor.clone();
        blocked_square.remove(&(12, 11));
        assert_eq!(
            RouteGrid::new(&blocked_square, [])
                .path_to(start, goal)
                .unwrap(),
            [(14, 11), (13, 11), (13, 12), (12, 12), (11, 12), (11, 11)],
        );

        let mut wall = floor;
        for y in 10..=12 {
            wall.insert((12, y), WEST);
        }
        assert_eq!(
            RouteGrid::new(&wall, []).path_to(start, goal).unwrap(),
            [
                (14, 11),
                (13, 11),
                (12, 11),
                (12, 12),
                (12, 13),
                (11, 13),
                (11, 12),
                (11, 11)
            ],
        );
    }

    #[test]
    fn stock_redistribution_counts_pivots_at_the_contact_and_reads_blocked_tile_edges() {
        // Captured from the stock dedicated DLL with these exact chunk flags.
        let grid = |rows: [&[u8; 8]; 8], keep_blocked_edges: bool| {
            let mut floor = HashMap::new();
            let mut blocked_edges = HashMap::new();
            for (y, row) in rows.into_iter().enumerate() {
                for (x, &flags) in row.iter().enumerate() {
                    let at = (8 + x as i32, 8 + y as i32);
                    let edges = u8::from(flags & 2 != 0) * NORTH | u8::from(flags & 4 != 0) * WEST;
                    if flags & 0x19 == 0 {
                        floor.insert(at, edges);
                    } else if keep_blocked_edges && edges != 0 {
                        blocked_edges.insert(at, edges);
                    }
                }
            }
            RouteGrid::new(&floor, blocked_edges)
        };
        let border = &[1; 8];
        let contact_pivot = [
            border,
            &[1, 2, 0, 0, 1, 0, 1, 1],
            &[1, 1, 2, 0, 4, 1, 4, 1],
            &[1, 0, 0, 1, 4, 1, 4, 1],
            &[1, 0, 2, 0, 0, 0, 0, 1],
            &[1, 2, 4, 4, 0, 2, 1, 1],
            &[1, 0, 1, 0, 1, 2, 0, 1],
            border,
        ];
        assert!(
            grid(contact_pivot, true)
                .path_to((12, 13), (11, 10))
                .is_none()
        );

        let blocked_tile_edge = [
            border,
            &[1, 2, 5, 0, 14, 14, 4, 1],
            &[1, 0, 0, 0, 3, 18, 0, 1],
            &[1, 18, 2, 0, 18, 22, 0, 1],
            &[1, 18, 0, 4, 2, 0, 0, 1],
            &[1, 0, 0, 0, 16, 0, 0, 1],
            &[1, 0, 4, 0, 4, 14, 8, 1],
            border,
        ];
        assert!(
            grid(blocked_tile_edge, false)
                .path_to((10, 10), (11, 14))
                .is_some()
        );
        assert!(
            grid(blocked_tile_edge, true)
                .path_to((10, 10), (11, 14))
                .is_none()
        );
    }

    #[test]
    fn stock_redistribution_recalculates_the_goal_step_after_each_tile() {
        let floor: HashMap<_, _> = (10..=16)
            .flat_map(|x| (10..=12).map(move |y| ((x, y), 0)))
            .collect();
        let grid = RouteGrid::new(&floor, []);
        assert_eq!(
            grid.path_to((10, 10), (16, 12)).unwrap(),
            [(16, 12), (15, 12), (14, 11), (13, 11), (12, 10), (11, 10)],
        );
        assert_eq!(
            grid.path_to((16, 12), (10, 10)).unwrap(),
            [(10, 10), (11, 11), (12, 11), (13, 12), (14, 12), (15, 12)],
        );
    }

    #[test]
    fn stock_redistribution_fallback_looks_ten_tiles_ahead_and_moves_on_the_goal_heading() {
        let floor: HashMap<_, _> = (0..=20)
            .flat_map(|x| (0..=12).filter(move |_| x != 12).map(move |y| ((x, y), 0)))
            .collect();
        let start = (0, 0);
        let goal = (20, 9);
        assert!(RouteGrid::new(&floor, []).path_to(start, goal).is_none());
        assert!(direct_clear(&floor, start, goal, |_| true));
        assert!(!direct_clear(&floor, (2, 1), goal, |_| true));
        assert!(direct_step(&floor, center((2, 1)), goal, 0.288, |_| true).is_none());
        let from = center(start);
        let (position, budget) = direct_step(&floor, from, goal, 0.288, |_| true).unwrap();
        let dx = position.0 - from.0;
        let dy = position.1 - from.1;
        assert!((dx.hypot(dy) - budget).abs() < 0.0001);
        assert!((dy / dx - 9.0 / 20.0).abs() < 0.0001);
        assert!(direct_step(&floor, from, goal, 0.288, |tile| tile != (4, 2)).is_none());
    }

    #[test]
    fn stock_redistribution_fallback_samples_signed_slopes_from_tile_centers() {
        assert!(direct_ray((10, 10), (10, 10)).next().is_none());
        assert_eq!(
            direct_ray((10, 10), (14, 8)).collect::<Vec<_>>(),
            [(11, 10), (12, 9), (13, 9), (14, 8)],
        );
        assert_eq!(
            direct_ray((10, 10), (8, 14)).collect::<Vec<_>>(),
            [(10, 11), (9, 12), (9, 13), (8, 14)],
        );
        assert_eq!(
            direct_ray((10, 10), (6, 12)).collect::<Vec<_>>(),
            [(9, 11), (8, 11), (7, 12), (6, 12)],
        );
        let mut floor: HashMap<_, _> = (10..=14)
            .flat_map(|x| (8..=10).map(move |y| ((x, y), 0)))
            .collect();
        floor.insert((10, 9), SOUTH);
        assert!(direct_clear(&floor, (10, 10), (14, 8), |_| true));
        floor.insert((11, 9), SOUTH);
        assert!(!direct_clear(&floor, (10, 10), (14, 8), |_| true));
    }

    #[test]
    fn stock_redistribution_replans_after_a_door_closes_on_its_route() {
        use crate::game::topology::{Form, Object};

        let media = nec_game::find_media_dir().unwrap();
        let data = nec_game::GameData::load(&media, "Muldraugh, KY").unwrap();
        let mut game = Game::new(data.inventory(Box::new(nec_persist::MemoryStore::new()), 31));
        game.set_world(data.world.clone());
        let start = (10631, 10286);
        let step = (10631, 10287);
        let goal = (10631, 10288);
        let chunk = square_chunk(start);
        game.loaded_server_cells.insert((
            chunk.0.div_euclid(SERVER_CELL_SIDE) + 1,
            chunk.1.div_euclid(SERVER_CELL_SIDE),
        ));
        let (x, y) = center(start);
        let mut lead = ZombiePacket::new(1, x, y);
        lead.health = 825;
        let mut follower = ZombiePacket::new(2, x, y);
        follower.health = 713;
        game.commit_population_batch(vec![lead, follower], Vec::new())
            .unwrap();
        let lead_id = game.zombies.ordinary_identity(1).unwrap();
        let follower_id = game.zombies.ordinary_identity(2).unwrap();
        assert_eq!(
            game.path_from_current_tile(start, goal),
            Some(vec![goal, step])
        );
        game.population_history.redistribution_routes.insert(
            lead_id,
            StockRoute {
                goal,
                remaining: vec![goal, step],
                followers: vec![follower_id],
                segment_start: None,
                direct: false,
                direct_only: false,
                pose: None,
                planned_from: Some((start, game.population_history.redistribution_geometry)),
            },
        );
        game.commit_topology(
            (step.0, step.1, 0),
            vec![Object {
                id: 1,
                name: "Door".to_owned(),
                sprite: data.world.tiles().sprite_id("fixtures_doors_01_1").unwrap(),
                health: 100,
                max_health: 100,
                form: Form::Thumpable {
                    materials: Default::default(),
                    north: true,
                    frame: false,
                    door: true,
                    open: false,
                    open_sprite: None,
                    lock_key: -1,
                    lock_code: 0,
                    padlocked: false, entity_build: None, finish: None,
                    container: false,
                },
            }],
            &[],
            Vec::new(),
        )
        .unwrap();

        game.advance_redistribution_routes(0.288);
        let route = &game.population_history.redistribution_routes[&lead_id];
        assert_eq!(route.goal, goal);
        assert_eq!(route.followers, [follower_id]);
        assert!(!route.direct);
        assert_eq!(
            route.remaining,
            [goal, step, (10630, 10287), (10630, 10286)]
        );
        for id in [lead_id, follower_id] {
            let online = game.zombies.ordinary_online_id(id).unwrap();
            let packet = game.zombies.packet(online).unwrap();
            assert_eq!((packet.x, packet.y), (x - 0.288, y));
        }
        game.advance_redistribution_routes(0.288);
        game.advance_redistribution_routes(0.288);
        // Stock turns south on entering the west tile, then takes a new
        // diagonal on entering the south tile instead of following the
        // older route's cardinal step through (10631, 10287).
        for expected in [
            (10630.811_523_f32, 10286.765_625_f32),
            (10630.699_219, 10287.030_273),
            (10630.836_914, 10287.283_203),
            (10630.974_609, 10287.536_133),
            (10631.112_305, 10287.789_063),
            (10631.25, 10288.041_992),
        ] {
            for id in [lead_id, follower_id] {
                let online = game.zombies.ordinary_online_id(id).unwrap();
                let packet = game.zombies.packet(online).unwrap();
                assert!(
                    (packet.x - expected.0).abs() < 0.001,
                    "{} != {}",
                    packet.x,
                    expected.0
                );
                assert!(
                    (packet.y - expected.1).abs() < 0.001,
                    "{} != {}",
                    packet.y,
                    expected.1
                );
            }
            game.advance_redistribution_routes(0.288);
        }
        assert!(
            !game
                .population_history
                .redistribution_routes
                .contains_key(&lead_id)
        );
        assert!(
            game.population_history
                .redistribution_grids
                .borrow()
                .is_empty()
        );
    }

    #[test]
    fn stock_redistribution_routes_resume_and_keep_the_stock_location_goal() {
        let media = nec_game::find_media_dir().unwrap();
        let data = nec_game::GameData::load(&media, "Muldraugh, KY").unwrap();
        let mut game = Game::new(data.inventory(Box::new(nec_persist::MemoryStore::new()), 31));
        game.set_world(data.world.clone());
        let chunks = [(1327, 1289), (1327, 1290)];
        let floor = game.redistribution_walkable(chunks);
        let (start, step, goal) = floor
            .keys()
            .copied()
            .find_map(|start| {
                walking_neighbors(&floor, start)
                    .filter(|&step| !server_cell_edge(step))
                    .find_map(|step| {
                        let goal = (2 * step.0 - start.0, 2 * step.1 - start.1);
                        walking_neighbors(&floor, step)
                            .find(|&at| at == goal && square_chunk(at) == square_chunk(start))
                            .map(|goal| (start, step, goal))
                    })
            })
            .expect("connected loaded map route");
        let (x, y) = center(start);
        let mut packet = ZombiePacket::new(1, x, y);
        packet.health = 825;
        let mut follower = ZombiePacket::new(2, x, y);
        follower.health = 713;
        game.commit_population_batch(vec![packet, follower], Vec::new())
            .unwrap();
        let identity = game.zombies.ordinary_identity(1).unwrap();
        let follower = game.zombies.ordinary_identity(2).unwrap();
        let route = StockRoute {
            goal,
            remaining: vec![goal, step],
            followers: vec![follower],
            segment_start: None,
            direct: false,
            direct_only: false,
            pose: None,
            planned_from: None,
        };
        game.inventory
            .store_mut()
            .commit(&[route.write(identity)])
            .unwrap();

        let mut reopened = Game::new(game.inventory);
        reopened.set_world(data.world.clone());
        reopened.load_ordinary_zombies().unwrap();
        reopened.load_population_history().unwrap();
        let online = reopened.zombies.ordinary_online_id(identity).unwrap();
        let follower_online = reopened.zombies.ordinary_online_id(follower).unwrap();
        let (cx, cy) = square_chunk(start);
        let server_cell = (cx.div_euclid(SERVER_CELL_SIDE), cy.div_euclid(SERVER_CELL_SIDE));
        reopened.loaded_server_cells.insert((server_cell.0 + 1, server_cell.1));
        let (gx, gy) = center(goal);
        assert_eq!(
            reopened
                .zombies
                .packet(online)
                .unwrap()
                .pfb
                .unwrap()
                .position,
            Some([gx, gy, 0.0])
        );
        reopened.tick_redistribution_groups(0);
        let full_key = Key::Meta(format!("zombie:ordinary:{identity}"));
        let original = reopened.inventory.store().get(&full_key).unwrap();
        reopened.tick_redistribution_groups(99);
        assert_eq!(
            (
                reopened.zombies.packet(online).unwrap().x,
                reopened.zombies.packet(online).unwrap().y
            ),
            center(start)
        );
        reopened.tick_redistribution_groups(2_503);
        let moving = reopened.zombies.packet(online).unwrap();
        let (x, y) = center(start);
        assert!(((moving.x - x).hypot(moving.y - y) - 0.288).abs() < 0.002);
        let last_position = (moving.x, moving.y);
        reopened.tick_redistribution_groups(2_599);
        let moving = reopened.zombies.packet(online).unwrap();
        assert_eq!((moving.x, moving.y), last_position);
        reopened.tick_redistribution_groups(2_600);
        assert_eq!(tile(reopened.zombies.packet(online).unwrap()), step);
        assert_eq!(
            tile(reopened.zombies.packet(follower_online).unwrap()),
            step
        );
        assert_eq!(reopened.zombies.health(online), Some(0.825));
        assert_eq!(reopened.zombies.health(follower_online), Some(0.713));
        let pose = |game: &Game, id| {
            let p = game.zombies.packet(id).unwrap();
            (p.x, p.y, p.dir_angle_rads)
        };
        let position = pose(&reopened, online);
        assert_eq!(pose(&reopened, follower_online), position);
        assert_eq!(reopened.inventory.store().get(&full_key).unwrap(), original);
        let mut resumed = Game::new(reopened.inventory);
        resumed.set_world(data.world.clone());
        resumed.load_ordinary_zombies().unwrap();
        resumed.load_population_history().unwrap();
        assert_eq!(pose(&resumed, online), position);
        assert_eq!(pose(&resumed, follower_online), position);
        assert_ne!(resumed.inventory.store().get(&full_key).unwrap(), original);
        resumed.loaded_server_cells = reopened.loaded_server_cells;
        let mut reopened = resumed;
        assert_eq!(
            reopened.population_history.redistribution_routes[&identity].segment_start,
            Some(start)
        );
        reopened.advance_redistribution_routes(0.43);
        reopened.loaded_server_cells.insert(server_cell);
        reopened.tick_redistribution_groups(10);
        let member = reopened.zombies.packet(follower_online).unwrap();
        assert!(local_reachable(&floor, step).contains(&tile(member)));
        assert_eq!(member.pfb.unwrap().position, Some([gx, gy, 0.0]));
        assert!(reopened.population_history.redistribution_routes.is_empty());
        assert!(
            local_reachable(&floor, step).contains(&tile(reopened.zombies.packet(online).unwrap()))
        );
        let completion = StockRoute {
            goal,
            remaining: vec![goal],
            followers: Vec::new(),
            segment_start: None,
            direct: false,
            direct_only: false,
            pose: None,
            planned_from: None,
        };
        reopened
            .population_history
            .redistribution_routes
            .insert(identity, completion);
        let packet = reopened.zombies.packet(online).unwrap().clone();
        reopened
            .zombies
            .relocate_unowned(route_packet(packet, center(step), true));
        reopened.loaded_server_cells.remove(&server_cell);
        for _ in 0..3 {
            reopened.advance_redistribution_routes(0.288);
        }
        let landed = reopened.zombies.packet(online).unwrap();
        assert_eq!(tile(landed), goal);
        assert_ne!((landed.x, landed.y), center(goal));
        assert!(landed.pfb.is_none());
        assert!(
            reopened
                .inventory
                .store()
                .get(&route_key(identity))
                .is_none()
        );

        reopened
            .inventory
            .store_mut()
            .commit(&[route.write(identity)])
            .unwrap();
        // Simulate an owner having persisted a newer position before route cleanup.
        let mut moved = reopened.zombies.packet(online).unwrap().clone();
        moved.x += 8.0;
        let write = reopened.ordinary_record_write(&moved).unwrap();
        reopened.inventory.store_mut().commit(&[write]).unwrap();
        let mut restarted = Game::new(reopened.inventory);
        restarted.load_ordinary_zombies().unwrap();
        restarted.load_population_history().unwrap();
        assert!(
            restarted
                .population_history
                .redistribution_routes
                .is_empty()
        );
        assert!(
            restarted
                .inventory
                .store()
                .get(&route_key(identity))
                .is_none()
        );
        // A direct route has no pending waypoints to validate after a restart.
        let fallback = StockRoute {
            goal,
            remaining: Vec::new(),
            followers: Vec::new(),
            segment_start: None,
            direct: true,
            direct_only: false,
            pose: None,
            planned_from: None,
        };
        restarted
            .inventory
            .store_mut()
            .commit(&[fallback.write(identity)])
            .unwrap();
        restarted.load_redistribution_routes().unwrap();
        assert!(restarted.population_history.redistribution_routes[&identity].direct);
        assert_eq!(
            restarted
                .zombies
                .packet(online)
                .unwrap()
                .pfb
                .unwrap()
                .position,
            Some([gx, gy, 0.0]),
        );
    }
}
