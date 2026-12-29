//! Dedicated movement validation against current world objects and map sprites.
use super::{At, Form, Game};
use crate::game::ActiveClimbKind;
use nec_proto::timed_action::ObjectRef;
use nec_world::ObjectClass;

#[derive(Default, Clone, Copy)]
struct Edge {
    wall: bool,
    hoppable: bool,
    aperture: bool,
    usable: Option<bool>,
}

#[derive(Default, Clone, Copy)]
struct Square {
    floor: bool,
    stairs: bool,
    rope: bool,
    burnt: bool,
    solid: bool,
    obstacle: bool,
    edges: [Edge; 2],
}

impl Square {
    fn sprite(&mut self, tiles: &nec_world::tiles::TileTable, sprite: i32) {
        self.floor |= tiles.supports_standing(&[sprite]);
        self.stairs |= tiles.is_stair(sprite);
        self.solid |= tiles.blocks_foot_traffic(sprite) && !tiles.is_solid_trans(sprite);
        self.obstacle |= tiles.is_solid_trans(sprite) && !tiles.is_water_tile(sprite);
        let flags = tiles.population_edges(sprite);
        for (i, edge) in self.edges.iter_mut().enumerate() {
            edge.wall |= flags.collide[i];
            edge.hoppable |= flags.hoppable[i];
            edge.aperture |= flags.aperture[i];
        }
    }
}

// Both the north and west boundary belong to the higher coordinate.
fn boundary(a: At, b: At, source: Square, target: Square) -> (Square, Edge) {
    let north = a.1 != b.1;
    let owner = if b.1 < a.1 || b.0 < a.0 {
        source
    } else {
        target
    };
    (owner, owner.edges[usize::from(!north)])
}

fn path(a: At, b: At, source: Square, target: Square) -> bool {
    if a.2 != b.2 {
        return source.stairs || target.stairs;
    }
    let (_, edge) = boundary(a, b, source, target);
    !(source.solid && target.solid) && (!edge.wall || edge.hoppable || edge.aperture)
}

impl Game {
    fn passage_square(&mut self, actor: i16, at: At) -> Option<Square> {
        let site = self.site(at)?;
        let map = self.map.as_ref()?.clone();
        let tiles = map.tiles();
        let mut sq = Square::default();
        for (i, sprite) in site.sprites.into_iter().enumerate() {
            sq.sprite(tiles, sprite);
            sq.burnt |= self.fires.burnt_sprite(at, i).is_some();
            let index = i as i16;
            let (north, usable) = match tiles.class_of(sprite) {
                Some(ObjectClass::Door(d)) => {
                    let (open, locked, by_key, key) = self.door_state(at, index, d);
                    let object = ObjectRef {
                        x: at.0,
                        y: at.1,
                        z: at.2 as i8,
                        index,
                    };
                    (
                        d.north,
                        open || (!(locked || by_key)
                            || self.can_open_authored_lock(actor, object, d, key)),
                    )
                }
                Some(ObjectClass::Window(w)) => {
                    let state = self.authored_window_state(at, index, w.perma_locked);
                    (
                        w.north,
                        (state.open || state.destroyed || state.health <= 0)
                            && !self.authored_window_invincible(at, index, w.north),
                    )
                }
                Some(ObjectClass::WindowFrame { north }) => (*north, true),
                _ => continue,
            };
            let edge = &mut sq.edges[usize::from(!north)];
            edge.aperture = true;
            edge.usable = Some(usable && !self.aperture_is_barricaded(at, north));
        }
        for row in self.objects_on_site(at) {
            sq.sprite(tiles, row.visible_sprite());
            sq.rope |= row.is_window_rope();
            sq.burnt |= row.name == "BurntRubble";
            if let Form::Thumpable {
                north,
                frame,
                door,
                open,
                container,
                lock_key,
                lock_code,
                padlocked,
                ..
            } = row.form
            {
                // A corner post and stair segments have no wall edge of their own.
                if row.name == "WoodenPole" || tiles.is_stair(row.visible_sprite()) {
                    continue;
                }
                if container {
                    sq.solid |= !open;
                    continue;
                }
                let edge = &mut sq.edges[usize::from(!north)];
                if frame || door {
                    edge.aperture = true;
                    let usable = frame
                        || open
                        || (!padlocked && lock_code == 0)
                        || self.inventory.has_building_key(actor, lock_key);
                    edge.usable = Some(usable && !self.aperture_is_barricaded(at, north));
                } else {
                    edge.wall = true;
                }
            }
        }
        Some(sq)
    }

    fn diagonal_route(
        &mut self,
        actor: i16,
        a: At,
        b: At,
        mid: At,
        start: Square,
        end: Square,
    ) -> bool {
        self.passage_square(actor, mid)
            .is_some_and(|via| path(a, mid, start, via) && path(mid, b, via, end))
    }

    pub(in crate::game) fn blocked_passage(
        &mut self,
        actor: i16,
        a: At,
        b: At,
    ) -> Option<&'static str> {
        if a == b
            || self
                .active_climbs
                .get(&actor)
                .is_some_and(|c| matches!(c.kind, ActiveClimbKind::Window))
        {
            return None;
        }
        let start = self.passage_square(actor, a)?;
        let end = self.passage_square(actor, b)?;
        let horizontal = ((a.0 - b.0) as f32).hypot((a.1 - b.1) as f32);
        if horizontal > 2.5 && a.0 > 100 && a.1 > 100 {
            return Some("Long");
        }
        if horizontal > 1.0 && horizontal < 2.0 {
            return (!self.diagonal_route(actor, a, b, (a.0, b.1, b.2), start, end)
                && !self.diagonal_route(actor, a, b, (b.0, a.1, b.2), start, end))
            .then_some("Diagonal");
        }
        if a.2 < 0 && b.2 == 0 && !start.stairs && horizontal.hypot((a.2 - b.2) as f32) > 1.0 {
            let below = (b.0, b.1, a.2);
            if let Some(bottom) = self.passage_square(actor, below).filter(|s| !s.floor) {
                return (!path(a, below, start, bottom)).then_some("Basement");
            }
        }
        if b.2 < a.2 {
            return None;
        }
        let (owner, edge) = boundary(a, b, start, end);
        if path(a, b, start, end) {
            return (edge.usable == Some(false)).then_some("Reachable");
        }
        if start.stairs
            || end.stairs
            || start.rope
            || end.rope
            || start.burnt
            || end.burnt
            || edge.hoppable
            || edge.usable == Some(true)
            || (owner.floor && owner.obstacle && !owner.solid)
        {
            return None;
        }
        if let Some(climb) = self.active_climbs.get(&actor) {
            if let ActiveClimbKind::Edge { edge, .. } | ActiveClimbKind::RopeEdge(edge) = climb.kind
            {
                if edge.start == [a.0, a.1] && edge.end == [b.0, b.1] {
                    return None;
                }
            }
        }
        Some("Unreachable")
    }
}

#[cfg(test)]
mod tests {
    use super::super::Object;
    use super::*;

    #[test]
    fn noclip_policy_tracks_basement_perimeter_stairs_and_vertical_changes() {
        let media = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
        let data = nec_game::GameData::load(&media, "Muldraugh, KY").unwrap();
        let mut game = Game::new(data.inventory(Box::new(nec_persist::MemoryStore::new()), 19));
        game.set_world(data.world.clone());
        game.prepare_character(1, "visitor", 0, &[], &[], &[])
            .unwrap();

        // Authored west-facing basement flight and its landing.
        let route = [
            (7256, 8171, -1),
            (7255, 8171, -1),
            (7254, 8171, -1),
            (7253, 8171, -1),
            (7252, 8171, 0),
        ];
        for &at in &route[1..4] {
            assert!(game.passage_square(1, at).unwrap().stairs);
        }
        // The flight above has stair sprites but no separate floor tile.
        let upper_stair = (7254, 8171, 0);
        let sprites = game.site(upper_stair).unwrap().sprites;
        assert!(!sprites
            .iter()
            .any(|&sprite| data.world.tiles().is_floor(sprite)));
        let step = game.passage_square(1, upper_stair).unwrap();
        assert!(step.stairs && step.floor);
        for pair in route.windows(2) {
            assert_eq!(game.blocked_passage(1, pair[0], pair[1]), None, "{pair:?}");
            assert_eq!(game.blocked_passage(1, pair[1], pair[0]), None, "{pair:?}");
        }
        let base = (7252, 8173, -1);
        let upper = (7252, 8173, 0);
        let square = game.passage_square(1, base).unwrap();
        assert!(square.floor && !square.stairs);
        assert_eq!(game.blocked_passage(1, upper, base), None);
        assert_eq!(game.blocked_passage(1, base, upper), Some("Unreachable"));

        // The tile beneath the attempted exit has only the perimeter wall.
        let inner = (7262, 8173, -1);
        let edge = (7263, 8173, -1);
        let outside = (7263, 8173, 0);
        let wall = game.passage_square(1, edge).unwrap();
        assert!(!wall.floor && wall.edges[1].wall);
        assert_eq!(game.blocked_passage(1, inner, outside), Some("Basement"));
        assert_eq!(game.blocked_passage(1, outside, inner), None);
    }

    #[test]
    fn noclip_policy_tracks_door_barricades_and_both_diagonal_routes() {
        let media = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
        let data = nec_game::GameData::load(&media, "Muldraugh, KY").unwrap();
        let mut game = Game::new(data.inventory(Box::new(nec_persist::MemoryStore::new()), 19));
        game.set_world(data.world.clone());
        game.prepare_character(1, "visitor", 0, &[], &[], &[])
            .unwrap();
        let at = (10637, 10264, 0);
        let (index, north) = game
            .site(at)
            .unwrap()
            .sprites
            .iter()
            .enumerate()
            .find_map(|(i, &sprite)| match data.world.tiles().class_of(sprite) {
                Some(ObjectClass::Door(d)) => Some((i as i16, d.north)),
                _ => None,
            })
            .unwrap();
        let other = (at.0 - i32::from(!north), at.1 - i32::from(north), 0);
        game.positions
            .insert(1, (other.0 as f32 + 0.5, other.1 as f32 + 0.5, 0.0));
        nec_game::object_state::set_door(game.inventory.store_mut(), at, index, false, false)
            .unwrap();
        assert_eq!(game.blocked_passage(1, other, at), None);
        let object = |form| Object {
            id: 1,
            name: String::new(),
            sprite: -1,
            health: 100,
            max_health: 100,
            form,
        };
        game.topology.squares.insert(
            other,
            vec![object(Form::Barricade {
                direction: if north { 4 } else { 2 },
                planks: [100, 0, 0, 0],
                metal_health: 0,
                metal_bar_health: 0,
            })],
        );
        assert!(game.blocked_passage(1, other, at).is_some());
        game.topology.squares.remove(&other);
        nec_game::object_state::set_door(game.inventory.store_mut(), at, index, true, false)
            .unwrap();
        assert_eq!(game.blocked_passage(1, at, other), None);

        let a = (10640, 9463, 0);
        let b = (10641, 9464, 0);
        let wall = |north| {
            object(Form::Thumpable {
                materials: Default::default(),
                north,
                frame: false,
                door: false,
                open: false,
                open_sprite: None,
                lock_key: -1,
                lock_code: 0,
                padlocked: false, entity_build: None, finish: None,
                container: false,
            })
        };
        assert_eq!(game.blocked_passage(1, a, b), None);
        game.topology.squares.insert(b, vec![wall(true)]);
        assert_eq!(game.blocked_passage(1, a, b), None);
        assert!(game.blocked_passage(1, (10641, 9463, 0), b).is_some());
        game.topology
            .squares
            .insert(b, vec![wall(true), wall(false)]);
        assert_eq!(game.blocked_passage(1, a, b), Some("Diagonal"));
        assert_eq!(game.blocked_passage(1, b, a), Some("Diagonal"));
    }
}
