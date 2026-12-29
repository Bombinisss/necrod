use super::{At, Form, Game};
use nec_world::ObjectClass;

impl Game {
    /// Stock loot exposes the current square and reachable neighbors on the same floor.
    pub(in crate::game) fn can_reach_ignition_tile(&self, actor: i16, target: At) -> bool {
        let Some(&(x, y, z)) = self.positions.get(&actor) else {
            return false;
        };
        let from = (x.floor() as i32, y.floor() as i32, z.floor() as i32);
        if from.2 != target.2 || from.0.abs_diff(target.0) > 1 || from.1.abs_diff(target.1) > 1 {
            return false;
        }
        if from == target {
            return true;
        }
        let Some(world) = &self.map else {
            return false;
        };
        let tiles = world.tiles();
        if self
            .site(from)
            .into_iter()
            .flat_map(|square| square.sprites)
            .chain(
                self.object_rows(from)
                    .iter()
                    .map(|row| row.visible_sprite()),
            )
            .any(|sprite| {
                (from.0 > target.0 && tiles.is_top_stair(sprite, false))
                    || (from.1 > target.1 && tiles.is_top_stair(sprite, true))
            })
        {
            return false;
        }

        if from.0 == target.0 || from.1 == target.1 {
            return self.ignition_edge_open(from, target);
        }
        let across_x = (target.0, from.1, from.2);
        let across_y = (from.0, target.1, from.2);
        self.ignition_edge_open(from, across_x)
            && self.ignition_edge_open(from, across_y)
            && self.ignition_edge_open(across_x, target)
            && self.ignition_edge_open(across_y, target)
    }

    fn ignition_edge_open(&self, from: At, to: At) -> bool {
        self.reach_edge_open(from, to, true)
    }

    // Eating actors cannot climb through a window to reach a body.
    pub(in crate::game) fn eating_edge_open(&self, from: At, to: At) -> bool {
        self.reach_edge_open(from, to, false)
    }

    fn reach_edge_open(&self, from: At, to: At, allow_window: bool) -> bool {
        let north = from.0 == to.0;
        let side = usize::from(!north);
        let boundary = from.max(to);
        let Some(world) = &self.map else {
            return false;
        };
        if self.aperture_is_barricaded(boundary, north) {
            return false;
        }
        let tiles = world.tiles();
        let mut wall = false;
        let mut aperture = false;
        for (index, sprite) in self
            .site(boundary)
            .into_iter()
            .flat_map(|square| square.sprites)
            .enumerate()
        {
            match tiles.class_of(sprite) {
                Some(ObjectClass::Door(door)) if door.north == north => {
                    if !self.door_state(boundary, index as i16, door).0 {
                        return false;
                    }
                    aperture = true;
                }
                Some(ObjectClass::Window(window)) if window.north == north => {
                    let state =
                        self.authored_window_state(boundary, index as i16, window.perma_locked);
                    if !allow_window || (!state.open && !state.destroyed) {
                        return false;
                    }
                    aperture = true;
                }
                Some(ObjectClass::WindowFrame { north: facing }) if *facing == north && !allow_window => return false,
                Some(ObjectClass::Door(_) | ObjectClass::Window(_)) => {}
                _ => wall |= tiles.population_edges(sprite).collide[side],
            }
        }
        if wall && !aperture {
            return false;
        }
        !self.object_rows(boundary).iter().any(|row| match row.form {
            Form::Thumpable {
                north: facing,
                door: true,
                open,
                ..
            } => facing == north && !open,
            Form::Thumpable { frame: true, .. } => false,
            _ => tiles.population_edges(row.visible_sprite()).collide[side],
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::game::topology::Object;
    use nec_game::object_state::{set_door, set_window_sync};

    #[test]
    fn ignition_reach_respects_built_walls_and_barricades() {
        let media = nec_game::find_media_dir().unwrap();
        let data = nec_game::GameData::load(&media, "Muldraugh, KY").unwrap();
        let mut game = Game::new(data.inventory(Box::new(nec_persist::MemoryStore::new()), 29));
        game.set_world(data.world.clone());
        let tiles = data.world.tiles();
        let east = (10761, 9423, 0);
        let west = (10760, 9423, 0);
        game.positions.insert(1, (10760.5, 9423.5, 0.0));
        game.positions.insert(2, (10761.5, 9423.5, 0.0));
        assert!(game.can_reach_ignition_tile(1, east));
        assert!(game.can_reach_ignition_tile(2, west));

        let wall = Object {
            id: 1,
            name: "WoodenWallLvl3".into(),
            sprite: tiles.sprite_id("walls_exterior_wooden_01_24").unwrap(),
            health: 100,
            max_health: 100,
            form: Form::Thumpable {
                materials: Default::default(),
                north: false,
                frame: false,
                door: false,
                open: false,
                open_sprite: None,
                lock_key: -1,
                lock_code: 0,
                padlocked: false, entity_build: None, finish: None,
                container: false,
            },
        };
        game.commit_topology(east, vec![wall.clone()], &[], vec![]).unwrap();
        assert!(!crate::game::stashes::encounters::eating_site(&game, &data.world, east, west));
        assert!(!crate::game::stashes::encounters::eating_site(&game, &data.world, west, east));
        assert!(!game.can_reach_ignition_tile(1, east));
        assert!(!game.can_reach_ignition_tile(2, west));

        let stair = (0..128)
            .filter_map(|i| tiles.sprite_id(&format!("fixtures_stairs_01_{i}")))
            .find(|&s| tiles.is_stair(s) && !tiles.blocks_foot_traffic(s))
            .unwrap();
        let stairs = Object { sprite: stair, ..wall.clone() };
        game.commit_topology(east, vec![stairs], &[], vec![]).unwrap();
        assert!(!crate::game::stashes::encounters::eating_site(&game, &data.world, east, east));

        let open_door = Object {
            id: 2,
            name: "WoodenDoorLvl1".into(),
            sprite: tiles.sprite_id("carpentry_01_48").unwrap(),
            form: Form::Thumpable {
                materials: Default::default(),
                north: false,
                frame: false,
                door: true,
                open: true,
                open_sprite: Some(tiles.sprite_id("carpentry_01_50").unwrap()),
                lock_key: -1,
                lock_code: 0,
                padlocked: false, entity_build: None, finish: None,
                container: false,
            },
            ..wall
        };
        game.commit_topology(east, vec![open_door.clone()], &[], vec![]).unwrap();
        assert!(crate::game::stashes::encounters::eating_site(&game, &data.world, east, west));
        assert!(crate::game::stashes::encounters::eating_site(&game, &data.world, west, east));
        assert!(game.can_reach_ignition_tile(1, east));
        assert!(game.can_reach_ignition_tile(2, west));

        let barricade = Object {
            id: 3,
            name: "Barricade".into(),
            sprite: tiles.sprite_id("carpentry_01_48").unwrap(),
            form: Form::Barricade {
                direction: 6,
                planks: [100, 0, 0, 0],
                metal_health: 0,
                metal_bar_health: 0,
            },
            ..open_door.clone()
        };
        game.commit_topology(east, vec![open_door, barricade], &[], vec![]).unwrap();
        assert!(!crate::game::stashes::encounters::eating_site(&game, &data.world, east, west));
        assert!(!crate::game::stashes::encounters::eating_site(&game, &data.world, west, east));
        assert!(!game.can_reach_ignition_tile(1, east));
        assert!(!game.can_reach_ignition_tile(2, west));
    }

    #[test]
    fn ignition_reach_allows_diagonal_edges_without_authored_upper_floor_squares() {
        let media = nec_game::find_media_dir().unwrap();
        let data = nec_game::GameData::load(&media, "Muldraugh, KY").unwrap();
        let mut game = Game::new(data.inventory(Box::new(nec_persist::MemoryStore::new()), 29));
        game.set_world(data.world.clone());
        let from = (10749, 9407, 1);
        let target = (10750, 9408, 1);
        assert!(game.site(from).is_none());
        assert!(game.site(target).is_some());
        assert!(game.site((10749, 9408, 1)).is_none());
        game.positions.insert(1, (10749.5, 9407.5, 1.0));
        assert!(game.can_reach_ignition_tile(1, target));
        assert!(!game.can_reach_ignition_tile(1, (10750, 9408, 0)));
    }

    #[test]
    fn ignition_reach_follows_closed_and_open_stock_apertures() {
        let media = nec_game::find_media_dir().unwrap();
        let data = nec_game::GameData::load(&media, "Muldraugh, KY").unwrap();
        let world = data.world.clone();
        let mut game = Game::new(data.inventory(Box::new(nec_persist::MemoryStore::new()), 29));
        game.set_world(world.clone());
        let mut door_seen = false;
        let mut window_seen = false;
        for y in 9404..9420 {
            for x in 10741..10774 {
                let at = (x, y, 0);
                let Some(site) = game.site(at) else { continue };
                for (index, sprite) in site.sprites.into_iter().enumerate() {
                    let Some(class) = world.tiles().class_of(sprite) else {
                        continue;
                    };
                    let north = match class {
                        ObjectClass::Door(door) if !door_seen => door.north,
                        ObjectClass::Window(window) if !window_seen => window.north,
                        _ => continue,
                    };
                    let index = index as i16;
                    let from = (x - i32::from(!north), y - i32::from(north), 0);
                    if game.site(from).is_none() {
                        continue;
                    }
                    game.positions
                        .insert(1, (from.0 as f32 + 0.5, from.1 as f32 + 0.5, 0.0));
                    assert!(!game.can_reach_ignition_tile(1, at));
                    match class {
                        ObjectClass::Door(_) => {
                            set_door(game.inventory.store_mut(), at, index, true, false).unwrap();
                            door_seen = true;
                        }
                        ObjectClass::Window(window) => {
                            let mut state =
                                game.authored_window_state(at, index, window.perma_locked);
                            state.open = true;
                            set_window_sync(game.inventory.store_mut(), at, index, &state).unwrap();
                            window_seen = true;
                        }
                        _ => unreachable!(),
                    }
                    assert!(game.can_reach_ignition_tile(1, at));
                    assert_eq!(game.eating_edge_open(from, at), matches!(class, ObjectClass::Door(_)));
                    assert!(!game.can_reach_ignition_tile(1, (x, y, 1)));
                }
            }
        }
        assert!(door_seen && window_seen);
    }
}
