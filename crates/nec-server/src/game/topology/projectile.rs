//! Collision adapter for thrown objects against loaded world topology.
use super::{At, Form, Game};
use nec_game::thrown::{Collision, CollisionWorld};
use nec_world::ObjectClass;

#[derive(Default)]
struct Square {
    floor: bool,
    north: bool,
    west: bool,
    block_all: bool,
}

pub(in crate::game) struct ProjectileWorld<'a>(pub &'a Game);

impl ProjectileWorld<'_> {
    fn square(&self, at: At) -> Option<Square> {
        let game = self.0;
        let tiles = game.map.as_ref()?.tiles();
        let site = game.site(at)?;
        let mut result = Square::default();
        for (index, sprite) in site.sprites.into_iter().enumerate() {
            result.floor |= tiles.is_floor(sprite);
            match tiles.class_of(sprite) {
                Some(ObjectClass::Door(door)) => {
                    let (open, _, _, _) = game.door_state(at, index as i16, door);
                    // Stock IsoDoor.TestCollide clears open leaves, including
                    // relocated double-door panels. Their open sprites carry
                    // no north or west grid collision in the installed assets.
                    if !open {
                        if door.north {
                            result.north = true;
                        } else {
                            result.west = true;
                        }
                    }
                }
                Some(ObjectClass::Window(window)) => {
                    // IsoWindow.TestCollide blocks its edge even when open.
                    if window.north {
                        result.north = true;
                    } else {
                        result.west = true;
                    }
                }
                _ => {
                    let flags = tiles.vision(sprite);
                    result.north |= flags.collide[0];
                    result.west |= flags.collide[1];
                }
            }
        }
        for object in game.topology.squares.get(&at).into_iter().flatten() {
            let sprite = object.visible_sprite();
            result.floor |= tiles.is_floor(sprite);
            match object.form {
                // Our container encoding sets IsoThumpable.blockAllTheSquare.
                // Stock TestCollide blocks entry from any adjacent square.
                Form::Thumpable { container: true, open: false, .. } => {
                    result.block_all = true;
                }
                Form::Thumpable { open: true, .. } => continue,
                Form::Thumpable {
                    north,
                    frame: false,
                    door: _,
                    open,
                    container: false,
                    ..
                } => {
                    if open {
                        continue;
                    }
                    if north {
                        result.north = true;
                    } else {
                        result.west = true;
                    }
                }
                Form::Thumpable { frame: true, .. } => {}
                _ => {
                    let flags = tiles.vision(sprite);
                    result.north |= flags.collide[0];
                    result.west |= flags.collide[1];
                }
            }
        }
        Some(result)
    }
}

impl CollisionWorld for ProjectileWorld<'_> {
    fn collision(&self, from: [f32; 3], to: [f32; 3]) -> Option<Collision> {
        let a = (
            from[0].floor() as i32,
            from[1].floor() as i32,
            from[2].floor() as i32,
        );
        let b = (
            to[0].floor() as i32,
            to[1].floor() as i32,
            to[2].floor() as i32,
        );
        let old = self.square(a);
        let new = self.square(b);
        if old.is_none() && new.is_none() {
            return None;
        }
        let old = old.unwrap_or_default();
        let new = new.unwrap_or_default();
        if b.2 < a.2 && (old.floor || new.floor) {
            return Some(Collision::Ground);
        }
        if new.block_all && (a.0 != b.0 || a.1 != b.1) {
            return Some(if a.0 != b.0 { Collision::WallX } else { Collision::WallY });
        }
        if b.0 < a.0 && old.west || b.0 > a.0 && new.west {
            return Some(Collision::WallX);
        }
        if b.1 < a.1 && old.north || b.1 > a.1 && new.north {
            return Some(Collision::WallY);
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn projectiles_cross_an_open_double_door_and_its_relocated_leaf() {
        let assets = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
        let data = nec_game::GameData::load(&assets, "Muldraugh, KY").unwrap();
        let mut game = Game::new(data.inventory(Box::new(nec_persist::MemoryStore::new()), 19));
        game.set_world(data.world.clone());
        let doorway = ([10780.5, 9514.5, 0.5], [10780.5, 9515.5, 0.5]);
        let moved_edge = ([10778.5, 9516.5, 0.5], [10779.5, 9516.5, 0.5]);
        let closed = ProjectileWorld(&game);
        assert_eq!(closed.collision(doorway.0, doorway.1), Some(Collision::WallY));
        let before = closed.collision(moved_edge.0, moved_edge.1);
        for x in 10779..=10782 {
            nec_game::object_state::set_door(
                game.inventory.store_mut(), (x, 9515, 0), 1, true, false,
            ).unwrap();
        }
        let open = ProjectileWorld(&game);
        assert_eq!(open.collision(doorway.0, doorway.1), None);
        assert_eq!(open.collision(moved_edge.0, moved_edge.1), before);
    }

    #[test]
    fn built_block_all_container_blocks_entry_from_every_side() {
        let media = nec_game::find_media_dir().unwrap();
        let data = nec_game::GameData::load(&media, "Muldraugh, KY").unwrap();
        let mut game = Game::new(data.inventory(Box::new(nec_persist::MemoryStore::new()), 29));
        game.set_world(data.world.clone());
        let at = (10750, 9410, 0);
        assert!(!ProjectileWorld(&game).square(at).unwrap().block_all);
        game.topology.squares.entry(at).or_default().push(super::super::Object {
            id: 992, name: "test crate".into(), sprite: -1, health: 100, max_health: 100,
            form: Form::Thumpable { materials: Default::default(), north: false, frame: false, door: false, open: false,
                open_sprite: None, lock_key: -1, lock_code: 0, padlocked: false, entity_build: None, finish: None, container: true },
        });
        let world = ProjectileWorld(&game);
        for (dx, dy, expected) in [(-1.0, 0.0, Collision::WallX), (1.0, 0.0, Collision::WallX),
            (0.0, -1.0, Collision::WallY), (0.0, 1.0, Collision::WallY)] {
            let center = [at.0 as f32 + 0.5, at.1 as f32 + 0.5, 0.5];
            assert_eq!(world.collision([center[0] + dx, center[1] + dy, 0.5], center), Some(expected));
        }
        assert_eq!(world.collision([10750.2, 9410.2, 0.5], [10750.8, 9410.8, 0.5]), None);
        let Form::Thumpable { open, .. } = &mut game.topology.squares.get_mut(&at).unwrap()[0].form else { unreachable!() };
        *open = true;
        assert!(!ProjectileWorld(&game).square(at).unwrap().block_all);
    }

    #[test]
    fn built_door_stops_colliding_when_opened() {
        let media =
            nec_game::find_media_dir().expect("projectile fixture requires installed assets");
        let data = nec_game::GameData::load(&media, "Muldraugh, KY").unwrap();
        let mut game = Game::new(data.inventory(Box::new(nec_persist::MemoryStore::new()), 29));
        game.set_world(data.world.clone());
        let at = (10750, 9410, 0);
        let baseline = ProjectileWorld(&game).square(at).unwrap();
        let north = !baseline.north;
        assert!(north || !baseline.west, "fixture needs a clear edge");
        game.topology
            .squares
            .entry(at)
            .or_default()
            .push(super::super::Object {
                id: 991,
                name: "test door".into(),
                sprite: -1,
                health: 100,
                max_health: 100,
                form: Form::Thumpable {
                    materials: Default::default(),
                    north,
                    frame: false,
                    door: true,
                    open: false,
                    open_sprite: None,
                    lock_key: -1,
                    lock_code: 0,
                    padlocked: false, entity_build: None, finish: None,
                    container: false,
                },
            });
        let closed = ProjectileWorld(&game).square(at).unwrap();
        assert!(if north { closed.north } else { closed.west });
        let Form::Thumpable { open, .. } = &mut game.topology.squares.get_mut(&at).unwrap()[0].form
        else {
            unreachable!()
        };
        *open = true;
        let opened = ProjectileWorld(&game).square(at).unwrap();
        assert!(!if north { opened.north } else { opened.west });
    }

    #[test]
    fn installed_map_floors_doors_and_windows_collide() {
        let media =
            nec_game::find_media_dir().expect("projectile fixture requires installed assets");
        let data = nec_game::GameData::load(&media, "Muldraugh, KY").unwrap();
        let mut game = Game::new(data.inventory(Box::new(nec_persist::MemoryStore::new()), 29));
        game.set_world(data.world.clone());
        let mut door_checked = false;
        let mut window_checked = false;
        let mut floor_checked = false;
        for y in 9404..9420 {
            for x in 10741..10774 {
                let at = (x, y, 0);
                let Some(site) = game.site(at) else {
                    continue;
                };
                if !floor_checked
                    && site
                        .sprites
                        .iter()
                        .any(|sprite| data.world.tiles().is_floor(*sprite))
                {
                    let world = ProjectileWorld(&game);
                    assert_eq!(
                        world.collision(
                            [x as f32 + 0.5, y as f32 + 0.5, 1.01],
                            [x as f32 + 0.5, y as f32 + 0.5, 0.99]
                        ),
                        Some(Collision::Ground)
                    );
                    floor_checked = true;
                }
                for (index, sprite) in site.sprites.into_iter().enumerate() {
                    let (north, is_door) = match data.world.tiles().class_of(sprite) {
                        Some(ObjectClass::Door(door)) if !door_checked => (door.north, true),
                        Some(ObjectClass::Window(window)) if !window_checked => {
                            (window.north, false)
                        }
                        _ => continue,
                    };
                    let neighbor = (x - i32::from(!north), y - i32::from(north), 0);
                    if game.site(neighbor).is_none() {
                        continue;
                    }
                    if is_door {
                        nec_game::object_state::set_door(
                            game.inventory.store_mut(),
                            at,
                            index as i16,
                            false,
                            false,
                        )
                        .unwrap();
                    }
                    let world = ProjectileWorld(&game);
                    let from = [neighbor.0 as f32 + 0.5, neighbor.1 as f32 + 0.5, 0.5];
                    let to = [x as f32 + 0.5, y as f32 + 0.5, 0.5];
                    assert_eq!(
                        world.collision(from, to),
                        Some(if north {
                            Collision::WallY
                        } else {
                            Collision::WallX
                        })
                    );
                    if is_door {
                        nec_game::object_state::set_door(
                            game.inventory.store_mut(),
                            at,
                            index as i16,
                            true,
                            false,
                        )
                        .unwrap();
                        if ProjectileWorld(&game).collision(from, to).is_none() {
                            door_checked = true;
                        }
                    } else {
                        window_checked = true;
                    }
                }
                if door_checked && window_checked && floor_checked {
                    return;
                }
            }
        }
        panic!("installed map must supply a floor, door and window");
    }
}
