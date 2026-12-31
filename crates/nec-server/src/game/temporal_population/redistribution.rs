use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};

use nec_game::population::ZombiePopulation;
use nec_game::zombie_owner::Connection;
use nec_proto::zombie::ZombiePacket;
use nec_world::{ObjectClass, tiles::TileTable};

use super::{Coord, Game, cell_of, chunk_at};
use crate::game::topology::Form;

mod stock;

pub(super) use stock::walking_neighbors;
pub(super) use stock::{RouteGrid, StockRoute};

const STEPS: [Coord; 4] = [(-1, 0), (0, -1), (0, 1), (1, 0)];
const NORTH: u8 = 1;
const EAST: u8 = 2;
const SOUTH: u8 = 4;
const WEST: u8 = 8;

fn door_edge(north: bool) -> u8 {
    if north { NORTH } else { WEST }
}

fn solid_for_redistribution(tiles: &TileTable, sprite: i32) -> bool {
    tiles.is_stair(sprite) || tiles.blocks_foot_traffic(sprite)
}

fn neighbors((x, y): Coord) -> impl Iterator<Item = Coord> {
    STEPS.into_iter().map(move |(dx, dy)| (x + dx, y + dy))
}

fn stock_tile_flags(floor: &HashMap<Coord, u8>, (x, y): Coord) -> u8 {
    let Some(&edges) = floor.get(&(x, y)) else { return 1 };
    let north = edges & NORTH != 0 || floor.get(&(x, y - 1)).is_some_and(|e| e & SOUTH != 0);
    let west = edges & WEST != 0 || floor.get(&(x - 1, y)).is_some_and(|e| e & EAST != 0);
    (u8::from(north) << 1) | (u8::from(west) << 2)
}

fn square_chunk((x, y): Coord) -> Coord {
    (x.div_euclid(8), y.div_euclid(8))
}

fn outside_relevance(connections: &[Connection], x: f32, y: f32) -> bool {
    !connections
        .iter()
        .any(|connection| connection.in_range_of(x, y))
}

impl Game {
    pub(super) fn redistribute_zombie_population(&mut self, population: &nec_game::population::Population) {
        let stock = matches!(self.population_config().zombies, ZombiePopulation::Stock { .. });
        let hours = self.population_config().population_timing.redistribute_hours;
        if hours == 0.0 || self.population_config().zombies.multiplier() == 0.0 || self.map.is_none() {
            return;
        }
        let history = &self.population_history;
        let age = self.world_age;
        let loaded = stock.then(|| self.loaded_population_chunks());
        let loaded_cells = loaded
            .as_ref()
            .map(|chunks| chunks.iter().copied().map(cell_of).collect::<HashSet<_>>());
        let mut due = Vec::new();
        let mut updated = BTreeMap::new();
        for (&cell, row) in &history.cells {
            if loaded_cells
                .as_ref()
                .is_some_and(|cells| !cells.contains(&cell))
            {
                continue;
            }
            let last = row.last_redistribution.unwrap_or(age);
            if age > last + hours {
                due.push(cell);
            } else if last > age {
                // Stock clamps a future cell clock after an in-game time change.
                let mut row = row.clone();
                row.last_redistribution = Some(age);
                updated.insert(cell, row);
            }
        }
        if due.is_empty() && updated.is_empty() {
            return;
        }
        if let Some(loaded) = &loaded {
            let mut budget = super::OFFSCREEN_CHUNKS_PER_TICK;
            due.retain(|&cell| self.prepare_virtual_donors(population, cell, loaded, &mut budget));
            if due.is_empty() && updated.is_empty() {
                return;
            }
        }
        let history = &self.population_history;
        let connections = self.zombie_connections();
        let ordinary = self.zombies.ordinary_ids();
        let mut counts = loaded.as_ref().map_or_else(
            || self.zombies.population_by_chunk(),
            |chunks| self.stock_redistribution_occupancy(chunks, &ordinary),
        );
        let mut sources: BTreeMap<Coord, Vec<&ZombiePacket>> = BTreeMap::new();
        for id in ordinary {
            let Some(state) = self.zombies.zombie(id) else {
                continue;
            };
            let Some(packet) = self.zombies.packet(id) else {
                continue;
            };
            if state.owner.is_some()
                || state.on_ground
                || state.grappled_by.is_some()
                || state.target.is_some()
                || packet
                    .target
                    .as_ref()
                    .is_some_and(|target| target.target >= 0)
                || self.zombie_death_pending(id)
                || packet.z.unwrap_or(0) != 0
                || !outside_relevance(&connections, state.x, state.y)
            {
                continue;
            }
            let source = square_chunk((state.x.floor() as i32, state.y.floor() as i32));
            if !history.visible.contains(&source) && counts.get(&source).copied().unwrap_or(0) > 1 {
                sources.entry(source).or_default().push(packet);
            }
        }

        let mut staged = Vec::new();
        let mut routes = BTreeMap::new();
        let mut moved = HashSet::new();
        for cell in due {
            let mut row = history.cells[&cell].clone();
            row.last_redistribution = Some(self.world_age);
            if stock {
                for (identity, route, packets) in
                    self.plan_stock_routes(cell, &sources, &counts)
                {
                    routes.insert(identity, route);
                    staged.extend(packets);
                }
                updated.insert(cell, row);
                continue;
            }
            let Some(weights) = self
                .map
                .as_ref()
                .and_then(|map| map.population_cell(cell.0, cell.1))
            else {
                continue;
            };
            for (&index, &last_seen) in &row.last_seen {
                let destination = chunk_at(cell, index);
                if last_seen.is_none()
                    || history.visible.contains(&destination)
                    || weights.get(usize::from(index)).copied().unwrap_or(0) == 0
                    || counts.get(&destination).copied().unwrap_or(0) != 0
                {
                    continue;
                }
                let mut candidates: Vec<_> = neighbors(destination)
                    .filter(|source| {
                        cell_of(*source) == cell
                            && sources.contains_key(source)
                            && counts.get(source).copied().unwrap_or(0) > 1
                    })
                    .collect();
                candidates.sort_by_key(|source| std::cmp::Reverse(counts[source]));
                'source: for source in candidates {
                    let walkable = self.redistribution_floor(source, destination);
                    for &packet in &sources[&source] {
                        if moved.contains(&packet.id) {
                            continue;
                        }
                        let start = (packet.x.floor() as i32, packet.y.floor() as i32);
                        let Some((x, y)) =
                            route_to_chunk(&walkable, start, destination, |(x, y)| {
                                !self.spawn_refused(x, y, 0)
                                    && outside_relevance(
                                        &connections,
                                        x as f32 + 0.5,
                                        y as f32 + 0.5,
                                    )
                            })
                        else {
                            continue;
                        };
                        let mut packet = packet.clone();
                        packet.x = x as f32 + 0.5;
                        packet.y = y as f32 + 0.5;
                        packet.moving = None;
                        packet.target = None;
                        packet.real_state = None;
                        packet.pfb = None;
                        moved.insert(packet.id);
                        staged.push(packet);
                        *counts.get_mut(&source).expect("known donor population") -= 1;
                        counts.insert(destination, 1);
                        break 'source;
                    }
                }
            }
            updated.insert(cell, row);
        }
        if updated.is_empty() {
            return;
        }
        let mut writes: Vec<_> = updated.iter().map(|(&cell, row)| row.write(cell)).collect();
        for packet in &staged {
            match self.ordinary_record_write(packet) {
                Ok(write) => writes.push(write),
                Err(error) => {
                    eprintln!("zombie redistribution pending: {error}");
                    return;
                }
            }
        }
        writes.extend(routes.iter().map(|(&id, route)| route.write(id)));
        writes.push(self.world_age_write());
        if let Err(error) = self.inventory.store_mut().commit(&writes) {
            eprintln!("zombie redistribution pending: {error}");
            return;
        }
        self.population_history.cells.extend(updated);
        self.population_history.redistribution_routes.extend(routes);
        for packet in staged {
            self.zombies.relocate_unowned(packet);
        }
    }

    fn redistribution_floor(&self, source: Coord, destination: Coord) -> HashMap<Coord, u8> {
        self.redistribution_walkable([source, destination])
    }

    pub(super) fn redistribution_walkable(
        &self,
        chunks: impl IntoIterator<Item = Coord>,
    ) -> HashMap<Coord, u8> {
        self.redistribution_collision(chunks, None)
    }

    pub(super) fn respawn_collision_chunk(&self, (wx, wy): Coord) -> [u8; 64] {
        let floor = self.redistribution_walkable([(wx, wy), (wx - 1, wy), (wx, wy - 1)]);
        std::array::from_fn(|i| {
            let x = wx * 8 + (i % 8) as i32;
            let y = wy * 8 + (i / 8) as i32;
            stock_tile_flags(&floor, (x, y))
        })
    }

    pub(super) fn initial_spawn_masks_from_terrain(&self, chunks: &[Coord]) -> Vec<(u64, u64)> {
        let neighbors: HashSet<_> = chunks
            .iter()
            .flat_map(|&(x, y)| {
                (x - 1..=x + 1).flat_map(move |x| (y - 1..=y + 1).map(move |y| (x, y)))
            })
            .collect();
        let mut blocked = HashMap::new();
        let floor = self.redistribution_collision(neighbors, Some(&mut blocked));
        chunks
            .iter()
            .map(|&chunk| {
                nec_world::population_spawn_masks(chunk, |at| {
                    if let Some(&edges) = blocked.get(&at) {
                        return 1 | (u8::from(edges & NORTH != 0) << 1)
                            | (u8::from(edges & WEST != 0) << 2);
                    }
                    stock_tile_flags(&floor, at)
                })
            })
            .collect()
    }

    fn redistribution_collision(
        &self,
        chunks: impl IntoIterator<Item = Coord>,
        mut blocked_edges: Option<&mut HashMap<Coord, u8>>,
    ) -> HashMap<Coord, u8> {
        let Some(map) = self.map.as_ref() else {
            return HashMap::new();
        };
        let tiles = map.tiles();
        let mut floor = HashMap::new();
        let mut moves_by_source = HashMap::new();
        let door_hash = nec_proto::inventory::java_string_hash(nec_game::object_state::DOOR);
        let saved_door_chunks = self.inventory.store().ground_object_state_chunks(door_hash)
            .ok().map(|chunks| chunks.into_iter().collect::<HashSet<_>>());
        for (wx, wy) in chunks {
            let Some(chunk) = map.chunk(wx, wy) else {
                continue;
            };
            let mut relocated = HashMap::<_, Vec<_>>::new();
            for sy in wy - 1..=wy + 1 {
                for sx in wx - 1..=wx + 1 {
                    if saved_door_chunks.as_ref().is_some_and(|chunks| !chunks.contains(&(sx, sy))) {
                        continue;
                    }
                    for movement in moves_by_source.entry((sx, sy))
                        .or_insert_with(|| self.double_door_moves_from(sx, sy))
                        .iter()
                    {
                        let at = movement.to;
                        if at.2 == 0 && (at.0.div_euclid(8), at.1.div_euclid(8)) == (wx, wy) {
                            relocated.entry(at).or_default().push(movement.active_sprite);
                        }
                    }
                }
            }
            for mut square in chunk.squares {
                if square.z != 0 || (square.room.is_some() && blocked_edges.is_none()) {
                    continue;
                }
                let x = wx * 8 + i32::from(square.x);
                let y = wy * 8 + i32::from(square.y);
                let at = (x, y, 0);
                for (index, sprite) in square.sprites.iter_mut().enumerate() {
                    *sprite = self.fires.burnt_sprite(at, index).unwrap_or(*sprite);
                }
                let rows = self.object_rows(at);
                let mut sprites = square
                    .sprites
                    .iter()
                    .copied()
                    .chain(rows.iter().map(|row| row.sprite));
                let excluded = square.room.is_some()
                    || !sprites.clone().any(|sprite| tiles.is_floor(sprite))
                    || sprites.clone().any(|sprite| tiles.is_water_tile(sprite));
                let solid = || {
                    square.sprites.iter().any(|&sprite| {
                        solid_for_redistribution(tiles, sprite)
                            && !matches!(
                                tiles.class_of(sprite),
                                Some(ObjectClass::Door(_) | ObjectClass::Window(_))
                            )
                    }) || rows.iter().any(|obj| {
                        solid_for_redistribution(tiles, obj.sprite)
                            && !matches!(
                                obj.form,
                                Form::Thumpable { door: true, .. }
                                    | Form::Thumpable { frame: true, .. }
                                    | Form::Barricade { .. }
                            )
                    })
                };
                // MapCollisionData clears the whole square's solid bit when
                // a tree is present. Water and edge flags are independent.
                let blocked = excluded
                    || (solid()
                        && !sprites.any(|sprite| matches!(tiles.class_of(sprite), Some(ObjectClass::Tree(_)))));
                if blocked && blocked_edges.is_none() {
                    continue;
                }
                let mut edges = 0;
                let mut hoppable = 0;
                let mut non_hoppable_collision = 0;
                let mut record_edge_properties = |sprite| {
                    let properties = tiles.population_edges(sprite);
                    let mut edges = 0;
                    for (axis, edge) in [NORTH, WEST].into_iter().enumerate() {
                        if properties.hoppable[axis] {
                            hoppable |= edge;
                        } else if properties.collide[axis] {
                            non_hoppable_collision |= edge;
                        }
                        if properties.collide[axis] || properties.aperture[axis] {
                            edges |= edge;
                        }
                    }
                    edges
                };
                for (index, &sprite) in square.sprites.iter().enumerate() {
                    edges |= match tiles.class_of(sprite) {
                        Some(ObjectClass::Door(door)) => {
                            let (open, ..) = self.door_state(at, index as i16, door);
                            if !open && door.open && tiles.authored_gate_part(sprite)
                                .is_some_and(|p| p.offset(false) != p.offset(true)) {
                                continue;
                            }
                            let active_sprite = if open {
                                if let Some(part) = tiles.double_door_part(sprite) {
                                    if part.offset(false) != part.offset(true) {
                                        continue;
                                    }
                                    part.open_sprite
                                } else {
                                    door.open_sprite
                                }
                            } else {
                                door.closed_sprite
                            };
                            record_edge_properties(active_sprite)
                        }
                        Some(ObjectClass::Window(window)) => {
                            record_edge_properties(sprite) | door_edge(window.north)
                        }
                        _ => record_edge_properties(sprite),
                    };
                }
                for &sprite in relocated.get(&at).into_iter().flatten() {
                    edges |= record_edge_properties(sprite);
                }
                for row in rows {
                    edges |= match row.form {
                        Form::Thumpable {
                            door: true,
                            open: true,
                            open_sprite,
                            ..
                        } => open_sprite.map_or(0, &mut record_edge_properties),
                        Form::Thumpable { frame: true, .. } => {
                            record_edge_properties(row.sprite)
                        }
                        Form::Thumpable {
                            north,
                            container: false,
                            ..
                        } => record_edge_properties(row.sprite) | door_edge(north),
                        Form::Barricade { direction, planks, metal_health, metal_bar_health }
                            if metal_health > 0 || metal_bar_health > 0 || planks.into_iter().any(|hp| hp > 0) =>
                        {
                            match direction {
                                0 => NORTH,
                                2 => EAST,
                                4 => SOUTH,
                                6 => WEST,
                                _ => 0,
                            }
                        }
                        _ => record_edge_properties(row.sprite),
                    };
                }
                // RecalcProperties clears HoppableN/W when another sprite has
                // a non-hoppable collision on that edge. MapCollisionData
                // only gives the remaining hoppable flags precedence.
                edges &= !(hoppable & !non_hoppable_collision);
                if !blocked {
                    floor.insert((x, y), edges);
                } else if let Some(blocked_edges) = blocked_edges.as_deref_mut().filter(|_| edges != 0) {
                    // The native wall follower also reads north/west edge
                    // flags on solid, water and room tiles it cannot enter.
                    blocked_edges.insert((x, y), edges);
                }
            }
        }
        floor
    }
}

fn route_to_chunk(
    walkable: &HashMap<Coord, u8>,
    start: Coord,
    destination: Coord,
    allows_arrival: impl Fn(Coord) -> bool,
) -> Option<Coord> {
    if !walkable.contains_key(&start) {
        return None;
    }
    let mut visited = HashSet::from([start]);
    let mut queue = VecDeque::from([start]);
    while let Some(tile) = queue.pop_front() {
        if square_chunk(tile) == destination && allows_arrival(tile) {
            return Some(tile);
        }
        for next in stock::walking_neighbors(walkable, tile) {
            if visited.insert(next) {
                queue.push_back(next);
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::game::topology::Object;

    #[test]
    fn open_double_door_projection_uses_stock_fence_positions_and_edge_flags() {
        let assets = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
        let data = nec_game::GameData::load(&assets, "Muldraugh, KY").unwrap();
        let mut game = Game::new(data.inventory(Box::new(nec_persist::MemoryStore::new()), 19));
        game.set_world(data.world.clone());
        let chunk = (1347, 1189);
        let closed = game.redistribution_walkable([chunk]);
        for x in 10779..=10782 {
            nec_game::object_state::set_door(
                game.inventory.store_mut(), (x, 9515, 0), 1, true, false,
            ).unwrap();
        }
        let tiles = data.world.tiles();
        let sprite = |index| tiles.sprite_id(&format!("fixtures_doors_fences_01_{index}")).unwrap();
        let moves: Vec<_> = game.double_door_moves_from(chunk.0, chunk.1)
            .into_iter().map(|movement| (movement.to, movement.active_sprite)).collect();
        assert_eq!(moves, [
            ((10779, 9516, 0), sprite(118)),
            ((10782, 9516, 0), sprite(126)),
        ]);
        let open = game.redistribution_walkable([chunk]);
        assert_eq!(open[&(10780, 9515)] & NORTH, 0);
        assert_eq!(open[&(10781, 9515)] & NORTH, 0);
        for (at, index) in [((10779, 9516), 118), ((10782, 9516), 126)] {
            let properties = tiles.population_edges(sprite(index));
            let added = [NORTH, WEST].into_iter().enumerate().fold(0, |edges, (axis, edge)| {
                if (properties.collide[axis] || properties.aperture[axis]) && !properties.hoppable[axis] {
                    edges | edge
                } else {
                    edges
                }
            });
            assert_eq!(open[&at], closed[&at] | added);
        }
    }

    #[test]
    fn a_route_requires_walkable_contact_across_the_chunk_boundary() {
        let mut floor = HashMap::from([((6, 0), 0), ((6, 1), 0), ((7, 1), 0), ((8, 1), 0)]);
        assert_eq!(
            route_to_chunk(&floor, (6, 0), (1, 0), |_| true),
            Some((8, 1))
        );
        floor.insert((8, 1), WEST);
        assert_eq!(route_to_chunk(&floor, (6, 0), (1, 0), |_| true), None);
        assert_eq!(route_to_chunk(&floor, (8, 1), (0, 0), |_| true), None);
        floor.insert((8, 2), WEST);
        assert_eq!(
            route_to_chunk(&floor, (8, 1), (1, 0), |tile| tile == (8, 2)),
            Some((8, 2))
        );
        floor.insert((8, 1), 0);
        floor.remove(&(7, 1));
        assert_eq!(route_to_chunk(&floor, (6, 0), (1, 0), |_| true), None);
    }

    #[test]
    fn redistribution_keeps_identity_and_waits_until_the_route_is_unobserved() {
        let assets = nec_game::find_media_dir().unwrap();
        let data = nec_game::GameData::load(&assets, "Muldraugh, KY").unwrap();
        let (store, fail) = nec_game::fixtures::store_with_failure_injection(Box::new(
            nec_persist::MemoryStore::new(),
        ));
        let mut game = Game::new(data.inventory(store, 29));
        game.set_world(data.world.clone());
        game.set_sandbox(data.population.sandbox.clone());
        game.sandbox.zombies = ZombiePopulation::Legacy(1);
        game.sandbox.population_timing.redistribute_hours = 1.0;
        game.world_age = 2.0;
        let (destination, (source, start, end)) = (1316..1328)
            .flat_map(|x| (1280..1291).map(move |y| (x, y)))
            .filter(|&(x,y)| data.world.chunk(x,y).is_some_and(|chunk| chunk.intensity > 0))
            .find_map(|destination| neighbors(destination)
            .filter(|&source| cell_of(source) == cell_of(destination))
            .find_map(|source| {
                let floor = game.redistribution_floor(source, destination);
                let mut candidates: Vec<_> = floor
                    .keys()
                    .copied()
                    .filter(|&tile| square_chunk(tile) == source)
                    .collect();
                candidates.sort_unstable();
                candidates.into_iter().find_map(|start| {
                    route_to_chunk(&floor, start, destination, |_| true)
                        .map(|end| (source, start, end))
                })
            }).map(|route| (destination,route)))
            .expect("connected exterior near the Muldraugh test spawn");
        eprintln!("redistribution fixture {source:?} {start:?} -> {destination:?} {end:?}");
        let at = (end.0, end.1, 0);
        let exterior_edges = game.redistribution_floor(source, destination)[&end];
        let mut door = Object {
            id: 1,
            name: "Door".to_owned(),
            sprite: data.world.tiles().sprite_id("fixtures_doors_01_0").unwrap(),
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
        };
        assert_eq!(exterior_edges & NORTH, 0);
        game.commit_topology(at, vec![door.clone()], &[], Vec::new())
            .unwrap();
        assert_eq!(
            game.redistribution_floor(source, destination)[&end],
            exterior_edges | NORTH
        );
        let tiles = data.world.tiles();
        let fence = ["fixtures_fencing_01", "fixtures_railings_01"]
            .into_iter()
            .flat_map(|sheet| (0..128).filter_map(move |index| tiles.sprite_id(&format!("{sheet}_{index}"))))
            .find(|&sprite| tiles.is_hoppable(sprite, true)
                && !tiles.is_hoppable(sprite, false)
                && !tiles.blocks_foot_traffic(sprite))
            .expect("installed north-hoppable fence");
        let fence = Object {
            id: 2,
            name: "Fence".to_owned(),
            sprite: fence,
            health: 100,
            max_health: 100,
            form: Form::Fixture { class: 0, special: false, header: 0, body: vec![] },
        };
        game.commit_topology(at, vec![fence.clone()], &[], Vec::new())
            .unwrap();
        assert_eq!(
            game.redistribution_floor(source, destination)[&end] & NORTH,
            0
        );
        let wall = (1320..1340)
            .flat_map(|wx| (1270..1300).map(move |wy| (wx, wy)))
            .filter_map(|(wx, wy)| data.world.chunk(wx, wy))
            .flat_map(|chunk| chunk.squares)
            .flat_map(|square| square.sprites)
            .find(|&sprite| {
                tiles.vision(sprite).collide[0]
                    && !tiles.is_hoppable(sprite, true)
                    && !tiles.blocks_foot_traffic(sprite)
                    && tiles.class_of(sprite).is_none()
            })
            .expect("installed north-collision wall");
        let wall = Object {
            id: 3,
            name: "Wall".to_owned(),
            sprite: wall,
            health: 100,
            max_health: 100,
            form: Form::Fixture { class: 0, special: false, header: 0, body: vec![] },
        };
        game.commit_topology(at, vec![fence, wall.clone()], &[], Vec::new())
            .unwrap();
        assert_eq!(
            game.redistribution_floor(source, destination)[&end] & NORTH,
            NORTH
        );
        if let Form::Thumpable { open, .. } = &mut door.form {
            *open = true;
        }
        game.commit_topology(at, vec![door], &[], Vec::new())
            .unwrap();
        assert_eq!(
            game.redistribution_floor(source, destination)[&end],
            exterior_edges
        );
        let tree = (1320..1340)
            .flat_map(|wx| (1270..1300).map(move |wy| (wx, wy)))
            .filter_map(|(wx, wy)| data.world.chunk(wx, wy))
            .flat_map(|chunk| chunk.squares)
            .flat_map(|square| square.sprites)
            .find(|&sprite| matches!(tiles.class_of(sprite), Some(ObjectClass::Tree(_))))
            .expect("installed tree near the redistribution fixture");
        assert!(tiles.blocks_foot_traffic(tree));
        let tree = Object {
            id: 2,
            name: "Tree".to_owned(),
            sprite: tree,
            health: 100,
            max_health: 100,
            form: Form::Fixture { class: 0, special: false, header: 0, body: vec![] },
        };
        game.commit_topology(at, vec![tree.clone()], &[], Vec::new())
            .unwrap();
        assert!(game.redistribution_floor(source, destination).contains_key(&end));
        let stair = (0..128)
            .filter_map(|index| tiles.sprite_id(&format!("fixtures_stairs_01_{index}")))
            .find(|&sprite| tiles.is_stair(sprite) && !tiles.blocks_foot_traffic(sprite))
            .expect("installed stair without a generic solid flag");
        let stair = Object {
            id: 4,
            name: "Stairs".to_owned(),
            sprite: stair,
            health: 100,
            max_health: 100,
            form: Form::Fixture { class: 0, special: false, header: 0, body: vec![] },
        };
        game.commit_topology(at, vec![stair.clone(), wall.clone()], &[], Vec::new())
            .unwrap();
        let mut blocked_edges = HashMap::new();
        let floor = game.redistribution_collision([source, destination], Some(&mut blocked_edges));
        assert!(!floor.contains_key(&end));
        assert_eq!(blocked_edges[&end] & NORTH, NORTH);
        game.commit_topology(at, vec![stair, tree, wall], &[], Vec::new())
            .unwrap();
        assert_eq!(
            game.redistribution_floor(source, destination)[&end] & NORTH,
            NORTH
        );
        let square = data.world.square(at.0, at.1, at.2).unwrap();
        let (index, &floor_sprite) = square.sprites.iter().enumerate()
            .find(|&(_, &sprite)| data.world.tiles().is_floor(sprite)).unwrap();
        data.world.record_removed_object(nec_world::RemovedMapObject {
            square: at,
            authored_index: square.legacy_object_index(index),
            sprite: floor_sprite,
        });
        game.commit_topology(at, vec![], &[], Vec::new()).unwrap();
        assert!(!game.redistribution_floor(source, destination).contains_key(&end));
        game.commit_topology(at, vec![Object {
            id: 2,
            name: "Wooden Floor".to_owned(),
            sprite: floor_sprite,
            health: 100,
            max_health: 100,
            form: Form::Fixture { class: 0, special: false, header: 0, body: vec![] },
        }], &[], Vec::new()).unwrap();
        assert!(game.redistribution_floor(source, destination).contains_key(&end));
        game.commit_ordinary_spawn_batch(Vec::new(), destination, None)
            .unwrap();
        game.spawned_chunks.insert(destination);
        let mut donor = Vec::new();
        for id in [20, 21] {
            let mut packet = ZombiePacket::new(id, start.0 as f32 + 0.5, start.1 as f32 + 0.5);
            packet.health = 825;
            donor.push(packet);
        }
        game.commit_ordinary_spawn_batch(donor, source, None).unwrap();
        game.spawned_chunks.insert(source);
        game.note_population_chunk(destination.0, destination.1);
        game.observe_population_chunks().unwrap();
        let identity = game.zombies.ordinary_identity(20).unwrap();

        game.world_age = 2.99;
        game.observe_population_chunks().unwrap();
        game.redistribute_zombie_population(&data.population);
        assert_eq!(game.zombies.population_by_chunk().get(&source), Some(&2));

        game.positions
            .insert(7, (start.0 as f32, start.1 as f32, 0.0));
        game.world_age = 3.0;
        game.redistribute_zombie_population(&data.population);
        assert_eq!(
            game.population_history.cells[&cell_of(destination)].last_redistribution,
            Some(2.0)
        );
        game.world_age = 3.01;
        game.redistribute_zombie_population(&data.population);
        assert_eq!(game.zombies.population_by_chunk().get(&source), Some(&2));
        game.positions.clear();
        game.world_age = 4.02;
        fail();
        game.redistribute_zombie_population(&data.population);
        assert_eq!(game.zombies.population_by_chunk().get(&source), Some(&2));

        game.redistribute_zombie_population(&data.population);
        assert_eq!(game.zombies.population_by_chunk().get(&source), Some(&1));
        assert_eq!(
            game.zombies.population_by_chunk().get(&destination),
            Some(&1)
        );
        assert_eq!(game.zombies.ordinary_online_id(identity), Some(20));
        assert_eq!(game.zombies.health(20), Some(0.825));

        let mut restarted = Game::new(game.inventory);
        assert_eq!(restarted.load_ordinary_zombies().unwrap(), 2);
        restarted.load_population_history().unwrap();
        let online = restarted.zombies.ordinary_online_id(identity).unwrap();
        assert_eq!(
            restarted.zombies.packet(online).map(|p| (p.x, p.y)),
            Some((end.0 as f32 + 0.5, end.1 as f32 + 0.5))
        );
        assert_eq!(
            restarted.population_history.cells[&cell_of(destination)].last_redistribution,
            Some(4.02)
        );

        restarted.set_world(data.world.clone());
        restarted.set_sandbox(data.population.sandbox.clone());
        restarted.sandbox.zombies = ZombiePopulation::Legacy(1);
        restarted.sandbox.population_timing.redistribute_hours = 1.0;
        restarted.world_age = 3.75;
        restarted.redistribute_zombie_population(&data.population);
        assert_eq!(
            restarted.population_history.cells[&cell_of(destination)].last_redistribution,
            Some(3.75)
        );
        let mut reopened = Game::new(restarted.inventory);
        reopened.load_population_history().unwrap();
        assert_eq!(
            reopened.population_history.cells[&cell_of(destination)].last_redistribution,
            Some(3.75)
        );
    }
}
