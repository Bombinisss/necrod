mod debug;

use super::{At, Form, Game};
use nec_world::{tiles::TileVision, ObjectClass};
use std::collections::HashMap;

const NORTH: usize = 0;
const WEST: usize = 1;
const SOUTH: usize = 2;
const EAST: usize = 3;

#[derive(Default, Clone, Copy)]
struct Square {
    blocked_floor: bool,
    properties: TileVision,
    opaque_cut: [bool; 2],
    closed: [bool; 4],
    sight_closed: [bool; 4],
    window: [bool; 2],
    open_door: [bool; 2],
    outdoors: bool,
}

impl Square {
    fn add(&mut self, flags: TileVision) {
        for edge in [NORTH, WEST] {
            self.properties.collide[edge] |= flags.collide[edge];
            self.properties.transparent[edge] |= flags.transparent[edge];
            self.properties.door[edge] |= flags.door[edge];
            self.opaque_cut[edge] |= flags.cuts[edge] && !flags.transparent[edge];
        }
        self.properties.trans |= flags.trans;
        self.properties.blocks_sight |= flags.blocks_sight;
        self.properties.floor |= flags.floor;
        self.properties.transparent_floor |= flags.transparent_floor;
        self.properties.no_start |= flags.no_start;
        self.properties.elevated_floor |= flags.elevated_floor;
    }

    fn blocks_edge(self, edge: usize) -> bool {
        let flags = self.properties;
        flags.collide[edge]
            && (!flags.transparent[edge] || self.opaque_cut[edge])
            && !flags.door[edge]
    }
}

fn northwest(north: bool) -> usize {
    if north {
        NORTH
    } else {
        WEST
    }
}

/// Geometry for one read-only view of the world. Players can share square
/// lookups within a body update, but visibility depends on the viewer.
#[derive(Default)]
pub(in crate::game) struct VisionSquares {
    chunks: HashMap<(i32, i32), Option<nec_world::Chunk>>,
    squares: HashMap<At, Option<Square>>,
    moves_by_source: HashMap<(i32, i32), Vec<crate::game::building_keys::DoubleDoorMove>>,
    moved_by_chunk: HashMap<(i32, i32), HashMap<At, Vec<(i32, bool, bool)>>>,
}

impl VisionSquares {
    /// Keep a widely scattered group from retaining the entire explored
    /// area. Only evict between viewers, never halfway through a scan.
    pub(in crate::game) fn begin_viewer(&mut self, max_chunks: usize) {
        if self.chunks.len() >= max_chunks {
            *self = Self::default();
        }
    }

    pub(in crate::game) fn sight(&mut self, game: &Game, source: At, target: At) -> bool {
        self.read(game, target).is_some()
            && sight_line_is_clear(source, target, &mut |point| self.read(game, point))
    }

    fn read(&mut self, game: &Game, point: At) -> Option<Square> {
        let Self { chunks, squares, moves_by_source, moved_by_chunk } = self;
        *squares.entry(point).or_insert_with(|| {
            let (wx, wy) = (point.0.div_euclid(8), point.1.div_euclid(8));
            let chunk = chunks
                .entry((wx, wy))
                .or_insert_with(|| game.map.as_ref()?.chunk(wx, wy))
                .as_ref()?;
            let moved = moved_by_chunk.entry((wx, wy)).or_insert_with(|| {
                let mut moved = HashMap::<_, Vec<_>>::new();
                for sy in wy - 1..=wy + 1 {
                    for sx in wx - 1..=wx + 1 {
                        let panels = moves_by_source.entry((sx, sy))
                            .or_insert_with(|| game.double_door_moves_from(sx, sy));
                        for panel in panels.iter().filter(|panel| {
                            (panel.to.0.div_euclid(8), panel.to.1.div_euclid(8)) == (wx, wy)
                        }) {
                            moved.entry(panel.to).or_default().push((panel.active_sprite, panel.north, panel.open));
                        }
                    }
                }
                moved
            });
            game.heat_vision_square(
                point,
                game.site_in_chunk(chunk, point)?,
                moved.get(&point).map_or(&[], Vec::as_slice),
            )
        })
    }
}

impl Game {
    /// Rats cannot pass a window or fence just because they can see through
    /// it. Each cardinal step checks the square owning the north/west edge.
    pub(in crate::game) fn animal_step_checker(&self) -> impl FnMut(At, At) -> bool + '_ {
        let mut square = self.vision_square_cache();
        move |from, to| {
            if from.2 != to.2 || from.0.abs_diff(to.0) + from.1.abs_diff(to.1) != 1 {
                return false;
            }
            let (Some(a), Some(b)) = (square(from), square(to)) else { return false };
            let north = from.1 != to.1;
            let edge = northwest(north);
            let (owner, other) = if from.0 > to.0 || from.1 > to.1 { (a,b) } else { (b,a) };
            b.properties.floor && !b.blocked_floor
                && !owner.closed[edge] && !other.closed[edge + 2]
                && !owner.window[edge]
                && (!owner.properties.collide[edge] || owner.properties.door[edge])
                && self.animal_topology_allows_standing(to)
                && self.animal_topology_obstacle(from, to).is_none()
                && !self.vehicle_intersects_square(to)
        }
    }

    pub(in crate::game) fn heat_line_clear(&self, source: At, at: At) -> bool {
        line_is_clear(source, at, &mut self.vision_square_cache())
    }

    /// Check blast sightlines against live topology while reusing decoded chunks
    /// and vision squares for the lifetime of one blast plan.
    pub(in crate::game) fn blast_line_checker(&self, source: At) -> impl FnMut(At) -> bool + '_ {
        let mut square = self.vision_square_cache();
        move |target| square(target).is_some() && line_is_clear(source, target, &mut square)
    }

    pub(in crate::game) fn zombie_sight_checker(&self, source: At) -> impl FnMut(At) -> bool + '_ {
        let mut cache = VisionSquares::default();
        move |target| cache.sight(self, source, target)
    }

    fn vision_square_cache(&self) -> impl FnMut(At) -> Option<Square> + '_ {
        let mut cache = VisionSquares::default();
        move |point| cache.read(self, point)
    }

    fn heat_vision_square(
        &self,
        at: At,
        site: nec_world::ChunkSquare,
        moved: &[(i32, bool, bool)],
    ) -> Option<Square> {
        let tiles = self.map.as_ref()?.tiles();
        let mut square = Square {
            outdoors: site.room.is_none(),
            ..Square::default()
        };
        for (index, sprite) in site.sprites.into_iter().enumerate() {
            square.blocked_floor |= tiles.blocks_foot_traffic(sprite) || tiles.is_water_tile(sprite);
            let mut flags = tiles.vision(sprite);
            match tiles.class_of(sprite) {
                Some(ObjectClass::Door(door)) => {
                    let (open, _, _, _) = self.door_state(at, index as i16, door);
                    if !open && door.open && tiles.authored_gate_part(sprite)
                        .is_some_and(|p| p.offset(false) != p.offset(true)) {
                        continue;
                    }
                    flags = if open {
                        if let Some(part) = tiles.double_door_part(sprite) {
                            if part.offset(false) != part.offset(true) {
                                continue;
                            }
                            let mut flags = tiles.vision(part.open_sprite);
                            flags.door[northwest(!door.north)] = true;
                            square.open_door[northwest(!door.north)] = true;
                            square.add(flags);
                            continue;
                        }
                        tiles.vision(door.open_sprite)
                    } else {
                        tiles.vision(door.closed_sprite)
                    };
                    flags.door[northwest(door.north)] = true; // property merge skips the door leaf
                    if open {
                        square.open_door[northwest(!door.north)] = true;
                    } else {
                        // Closed transparent doors still return ClearThroughClosedDoor.
                        square.closed[northwest(door.north)] = true;
                        square.sight_closed[northwest(door.north)] = !flags.door_transparent
                            || nec_game::object_state::door_sheet(self.inventory.store(), at, index as i16) & 3 == 1;
                    }
                }
                Some(ObjectClass::Window(window)) => {
                    // Stock testVision names this edge a window even when open or smashed.
                    square.window[northwest(window.north)] = true;
                }
                _ => {}
            }
            square.add(flags);
        }
        for &(sprite, north, open) in moved {
            let mut flags = tiles.vision(sprite);
            let edge = northwest(north != open);
            flags.door[edge] = true;
            if open {
                square.open_door[edge] = true;
            } else {
                square.closed[edge] = true;
                square.sight_closed[edge] |= !flags.door_transparent;
            }
            square.add(flags);
        }
        for row in self.topology.squares.get(&at).into_iter().flatten() {
            let flags = tiles.vision(row.visible_sprite());
            match row.form {
                Form::Thumpable {
                    north,
                    frame: false,
                    door: true,
                    open,
                    ..
                } => {
                    // An open thumpable rotates the leaf onto the perpendicular side.
                    if !flags.door_transparent {
                        square.closed[northwest(north ^ open)] = true;
                        square.sight_closed[northwest(north ^ open)] = true;
                    }
                }
                Form::Thumpable {
                    north,
                    frame: false,
                    door: false,
                    container: false,
                    ..
                } => {
                    square.closed[northwest(north)] = true;
                    square.sight_closed[northwest(north)] = true;
                }
                Form::Barricade {
                    direction,
                    planks,
                    metal_health,
                    ..
                } if metal_health > 0 || planks.iter().filter(|&&hp| hp > 0).count() > 2 => {
                    let edge = match direction {
                        0 => NORTH,
                        2 => EAST,
                        4 => SOUTH,
                        6 => WEST,
                        _ => continue,
                    };
                    square.closed[edge] = true;
                    square.sight_closed[edge] = true;
                }
                Form::Thumpable { frame: true, .. } => {}
                _ => square.add(flags),
            }
        }
        Some(square)
    }
}

fn line_is_clear(source: At, at: At, square: &mut impl FnMut(At) -> Option<Square>) -> bool {
    if source.2 != at.2 {
        return false;
    }
    let mut previous = source;
    let delta = [at.0 - source.0, at.1 - source.1];
    let main = usize::from(delta[1].abs() >= delta[0].abs());
    let cross = 1 - main;
    let distance = delta[main].abs();
    if distance == 0 {
        return true;
    }
    let mut point = [source.0, source.1];
    let mut fraction = point[cross] as f32 + 0.5;
    let increment = delta[cross] as f32 / distance as f32;
    for _ in 0..distance {
        point[main] += delta[main].signum();
        fraction += increment;
        point[cross] = fraction.floor() as i32;
        let next = (point[0], point[1], at.2);
        // LosUtil advances from heat source to observer, testing each square
        // against the preceding one.
        if !step_allows_vision(next, previous, square, special_clear) {
            return false;
        }
        previous = next;
    }
    true
}

fn step_allows_vision(
    from: At,
    to: At,
    square: &mut impl FnMut(At) -> Option<Square>,
    special_clear: fn(Square, Square, i32, i32) -> bool,
) -> bool {
    let (Some(a), Some(b)) = (square(from), square(to)) else {
        return true; // stock skips an adjacency if either square is absent
    };
    let dx = to.0 - from.0;
    let dy = to.1 - from.1;
    if !special_clear(a, b, dx, dy) || matrix_blocks(a, b, dx, dy) {
        return false;
    }
    if dx != 0 && dy != 0 {
        let horizontal = square((to.0, from.1, from.2));
        let vertical = square((from.0, to.1, from.2));
        if horizontal.is_some_and(|side| {
            !special_clear(a, side, dx, 0)
                || matrix_blocks(a, side, dx, 0)
                || matrix_blocks(b, side, 0, -dy)
        }) || vertical.is_some_and(|side| {
            !special_clear(a, side, 0, dy)
                || matrix_blocks(a, side, 0, dy)
                || matrix_blocks(b, side, -dx, 0)
        }) {
            return false;
        }
    }
    true
}

fn sight_line_is_clear(
    source: At,
    target: At,
    square: &mut impl FnMut(At) -> Option<Square>,
) -> bool {
    trace_sight(source, target, square, |_, _, _, _| {})
}

fn trace_sight<F: FnMut(At) -> Option<Square>>(
    source: At,
    mut target: At,
    square: &mut F,
    mut visit: impl FnMut(At, At, i32, &mut F),
) -> bool {
    if target.2 == source.2 - 1 && square(target).is_some_and(|tile| tile.properties.elevated_floor)
    {
        target.2 = source.2;
    }
    let start = [source.0, source.1, source.2];
    let delta = [
        target.0 - source.0,
        target.1 - source.1,
        target.2 - source.2,
    ];
    let [x, y, z] = delta.map(i32::abs);
    if z >= 8 {
        return false;
    }
    let main = if x > y && x > z {
        0
    } else if y > z {
        1
    } else {
        2
    };
    let distance = delta[main].abs();
    if distance == 0 {
        return true;
    }
    let increment = delta.map(|d| d as f32 / distance as f32);
    let mut point = start.map(|value| value as f32 + 0.5);
    let mut previous = source;
    for step in 0..distance {
        for axis in 0..3 {
            point[axis] += increment[axis];
        }
        let [x, y, z] = point.map(|value| value.floor() as i32);
        let next = (x, y, z);
        let clear = if next.2 == previous.2 {
            sight_step(next, previous, square)
        } else {
            sight_between_levels(next, previous, square)
        };
        if !clear {
            return false;
        }
        visit(next, previous, step, square);
        previous = next;
    }
    true
}

// On dedicated servers DoDiagnalCheck tests the two cardinal edges from
// the advancing square only. A clear window skips the diagonal matrix test.
fn sight_step(from: At, to: At, square: &mut impl FnMut(At) -> Option<Square>) -> bool {
    let (dx, dy) = (to.0 - from.0, to.1 - from.1);
    if dx != 0 && dy != 0 {
        if let Some(a) = square(from) {
            let mut window = false;
            for (x, y, edge) in [(dx, 0, WEST), (0, dy, NORTH)] {
                if let Some(side) = square((from.0 + x, from.1 + y, from.2)) {
                    if !sight_edge_clear(a, side, x, y) || matrix_blocks(a, side, x, y) {
                        return false;
                    }
                    window |= if x + y < 0 { a } else { side }.window[edge];
                }
            }
            if window {
                return true;
            }
        }
    }
    step_allows_vision(from, to, square, sight_edge_clear)
}

fn sight_between_levels(from: At, to: At, square: &mut impl FnMut(At) -> Option<Square>) -> bool {
    let (Some(a), Some(b)) = (square(from), square(to)) else {
        return true;
    };
    let upward = from.2 < to.2;
    let (upper, lower, upper_z) = if upward {
        (b, from, to.2)
    } else {
        (a, to, from.2)
    };
    let projected_at = (lower.0, lower.1, upper_z);
    let projected = square(projected_at);
    let lower_tile = if upward { a } else { b };
    if (from.0 != to.0 || from.1 != to.1) && lower_tile.properties.elevated_floor {
        if upward && projected.is_some() {
            return step_allows_vision(projected_at, to, square, sight_edge_clear);
        }
        if !upward {
            return step_allows_vision(from, projected_at, square, sight_edge_clear);
        }
    }
    if upward && !a.outdoors && b.outdoors && (from.2, to.2) != (-1, 0) {
        return false;
    }
    if a.properties.trans || b.properties.trans {
        return true;
    }
    let blocks_floor = |tile: Square| tile.properties.floor && !tile.properties.transparent_floor;
    if a.properties.no_start || blocks_floor(upper) {
        return false;
    }
    let Some(projected) = projected else {
        return true;
    };
    !blocks_floor(projected) && !matrix_blocks(a, b, to.0 - from.0, to.1 - from.1)
}

fn sight_edge_clear(a: Square, b: Square, dx: i32, dy: i32) -> bool {
    !(dx < 0 && (a.sight_closed[WEST] || b.sight_closed[EAST])
        || dx > 0 && (b.sight_closed[WEST] || a.sight_closed[EAST])
        || dy < 0 && (a.sight_closed[NORTH] || b.sight_closed[SOUTH])
        || dy > 0 && (b.sight_closed[NORTH] || a.sight_closed[SOUTH]))
}

fn matrix_blocks(a: Square, b: Square, dx: i32, dy: i32) -> bool {
    if a.properties.trans || b.properties.trans {
        return false;
    }
    b.properties.blocks_sight
        || (dx < 0 && a.blocks_edge(WEST))
        || (dx > 0 && b.blocks_edge(WEST))
        || (dy < 0 && a.blocks_edge(NORTH))
        || (dy > 0 && b.blocks_edge(NORTH))
}

fn special_clear(a: Square, b: Square, dx: i32, dy: i32) -> bool {
    !(dx < 0 && (a.closed[WEST] || a.window[WEST] || b.closed[EAST])
        || dx > 0 && (b.closed[WEST] || b.window[WEST] || a.closed[EAST])
        || dy < 0 && (a.closed[NORTH] || a.window[NORTH] || b.closed[SOUTH])
        || dy > 0 && (b.closed[NORTH] || b.window[NORTH] || a.closed[SOUTH]))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn authored_interior_wall_hides_the_zombie_until_the_player_crosses_it() {
        let media = nec_game::find_media_dir().unwrap();
        let data = nec_game::GameData::load(&media, "Muldraugh, KY").unwrap();
        let mut game = Game::new(data.inventory(Box::new(nec_persist::MemoryStore::new()), 29));
        game.set_world(data.world.clone());
        let zombie = (10699, 9381, 0);
        let mut cache = VisionSquares::default();
        assert!(!cache.sight(&game, (10696, 9381, 0), zombie));
        assert!(cache.sight(&game, (10698, 9381, 0), zombie));
        let reads = (cache.chunks.len(), cache.squares.len(), cache.moves_by_source.len());
        assert!(!cache.sight(&game, (10696, 9381, 0), zombie));
        assert_eq!(reads, (cache.chunks.len(), cache.squares.len(), cache.moves_by_source.len()));
        cache.begin_viewer(1);
        assert!(cache.chunks.is_empty() && cache.squares.is_empty());
        assert!(cache.sight(&game, (10698, 9381, 0), zombie));
    }

    #[test]
    fn nearby_viewers_reuse_geometry_but_keep_their_own_sightlines() {
        let media = nec_game::find_media_dir().unwrap();
        let data = nec_game::GameData::load(&media, "Muldraugh, KY").unwrap();
        let store = nec_persist::SqliteStore::open_in_memory().unwrap();
        let mut game = Game::new(data.inventory(Box::new(store), 29));
        game.set_world(data.world.clone());

        let scan = |cache: &mut VisionSquares, source| {
            let mut seen = Vec::new();
            for y in (9395..=9427).step_by(8) {
                for x in (10732..=10764).step_by(8) {
                    seen.push(cache.sight(&game, source, (x, y, 0)));
                }
            }
            seen
        };
        let mut shared = VisionSquares::default();
        let mut separate = 0;
        for player in [(10748, 9411, 0), (10747, 9411, 0)] {
            let mut one = VisionSquares::default();
            assert_eq!(scan(&mut one, player), scan(&mut shared, player));
            separate += one.chunks.len();
        }
        assert!(shared.chunks.len() < separate);
        eprintln!("Sight geometry for two players: {} shared vs {separate} individual chunk lookups", shared.chunks.len());
    }

    #[test]
    fn zombie_sight_crosses_a_floor_opening_but_stops_at_solid_floor() {
        let lower = (0, 0, 0);
        let upper = (0, 0, 1);
        for (floor, transparent_floor, expected) in [
            (false, false, true),
            (true, false, false),
            (true, true, true),
        ] {
            let mut square = |at| {
                Some(Square {
                    outdoors: true,
                    properties: TileVision {
                        floor: at == upper && floor,
                        transparent_floor: at == upper && transparent_floor,
                        ..TileVision::default()
                    },
                    ..Square::default()
                })
            };
            assert_eq!(sight_line_is_clear(lower, upper, &mut square), expected);
            assert_eq!(sight_line_is_clear(upper, lower, &mut square), expected);
        }
    }

    #[test]
    fn thermal_line_of_sight_reads_live_static_door_and_window_edges() {
        let media = nec_game::find_media_dir().expect("thermal fixture requires installed assets");
        let data = nec_game::GameData::load(&media, "Muldraugh, KY").unwrap();
        let mut game = Game::new(data.inventory(Box::new(nec_persist::MemoryStore::new()), 29));
        game.set_world(data.world.clone());
        let mut door_checked = false;
        let mut window_checked = false;
        for y in 9404..9420 {
            for x in 10741..10774 {
                let at = (x, y, 0);
                let Some(site) = game.site(at) else { continue };
                for (index, sprite) in site.sprites.into_iter().enumerate() {
                    match data.world.tiles().class_of(sprite) {
                        Some(ObjectClass::Door(door)) if !door_checked => {
                            let neighbor =
                                (x - i32::from(!door.north), y - i32::from(door.north), 0);
                            if game.site(neighbor).is_none() {
                                continue;
                            }
                            let store = game.inventory.store_mut();
                            nec_game::object_state::set_door(store, at, index as i16, true, false)
                                .unwrap();
                            if game.heat_line_clear(neighbor, at) {
                                assert!(game.blast_line_checker(neighbor)(at));
                                assert!(game.zombie_sight_checker(neighbor)(at));
                                nec_game::object_state::set_door(
                                    game.inventory.store_mut(),
                                    at,
                                    index as i16,
                                    false,
                                    false,
                                )
                                .unwrap();
                                assert!(!game.heat_line_clear(neighbor, at));
                                assert!(!game.blast_line_checker(neighbor)(at));
                                assert_eq!(
                                    game.zombie_sight_checker(neighbor)(at),
                                    data.world
                                        .tiles()
                                        .vision(door.closed_sprite)
                                        .door_transparent
                                );
                                door_checked = true;
                            }
                        }
                        Some(ObjectClass::Window(window)) if !window_checked => {
                            let neighbor =
                                (x - i32::from(!window.north), y - i32::from(window.north), 0);
                            if game.site(neighbor).is_some() {
                                assert!(!game.heat_line_clear(neighbor, at));
                                assert!(game.zombie_sight_checker(neighbor)(at));
                                window_checked = true;
                            }
                        }
                        _ => {}
                    }
                }
                if door_checked && window_checked {
                    return;
                }
            }
        }
        panic!("installed map must supply a testable door and window");
    }

    #[test]
    fn closing_an_authored_open_leaf_moves_the_closed_edge_to_its_destination() {
        let media = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
        let data = nec_game::GameData::load(&media, "Muldraugh, KY").unwrap();
        let mut game = Game::new(data.inventory(Box::new(nec_persist::MemoryStore::new()), 19));
        game.set_world(data.world.clone());
        let source = (6251, 5326, 0);
        let dest = (6252, 5325, 0);
        assert!(!game.vision_square_cache()(dest).unwrap().closed[NORTH]);
        nec_game::object_state::set_door(
            game.inventory.store_mut(), source, 1, false, false,
        ).unwrap();
        let mut vision = game.vision_square_cache();
        assert!(!vision(source).unwrap().closed[NORTH]);
        assert!(vision(dest).unwrap().closed[NORTH]);
    }

    #[test]
    fn sight_projection_uses_open_double_door_sprites_only_at_live_squares() {
        let media = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
        let data = nec_game::GameData::load(&media, "Muldraugh, KY").unwrap();
        let mut game = Game::new(data.inventory(Box::new(nec_persist::MemoryStore::new()), 19));
        game.set_world(data.world.clone());
        let source = (10780, 9515, 0);
        let dest = (10779, 9516, 0);
        assert!(game.vision_square_cache()(source).unwrap().closed[NORTH]);
        for x in 10779..=10782 {
            nec_game::object_state::set_door(
                game.inventory.store_mut(), (x, 9515, 0), 1, true, false,
            ).unwrap();
        }
        let mut vision = game.vision_square_cache();
        let source = vision(source).unwrap();
        assert!(!source.closed[NORTH]);
        assert!(!source.properties.door[WEST]);
        let dest = vision(dest).unwrap();
        assert!(dest.properties.door[WEST]);
        assert!(!dest.sight_closed[WEST]);
    }
}
