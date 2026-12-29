//! Persistent counterpart of the client's immediate BloodSplatter effect.
use super::{topology::projectile::ProjectileWorld, Game};
use nec_game::{loot::Rng, thrown::CollisionWorld};
use nec_persist::{Key, StoreWrite};
use nec_proto::chunk::WallMarks;
use std::collections::BTreeMap;

type At = (i32, i32, i32);
#[derive(Clone, Copy)]
struct Face {
    at: At,
    index: usize,
    sprite: i32,
    fence: bool,
}

fn key(wx: i32, wy: i32) -> Key {
    Key::Meta(format!("m8:wall-blood:{wx},{wy}"))
}

fn encode(marks: &WallMarks) -> Vec<u8> {
    let mut out = Vec::new();
    for (&(x, y, z, slot, base), values) in marks {
        for &(age, sprite) in &values[values.len().saturating_sub(32)..] {
            out.extend([x, y]);
            out.extend(z.to_be_bytes());
            out.extend((slot as u32).to_be_bytes());
            out.extend(base.to_be_bytes());
            out.extend(age.to_be_bytes());
            out.extend(sprite.to_be_bytes());
        }
    }
    out
}

impl Game {
    pub(super) fn remove_wall_blood_write(&self, (x, y, z): At) -> Option<StoreWrite> {
        let (wx, wy) = (x.div_euclid(8), y.div_euclid(8));
        let mut marks = self.wall_marks(wx, wy);
        let before = marks.len();
        let tile = (x.rem_euclid(8) as u8, y.rem_euclid(8) as u8, z);
        marks.retain(|&(mx, my, mz, _, _), _| (mx, my, mz) != tile);
        (marks.len() != before).then(|| StoreWrite::put(key(wx, wy), encode(&marks)))
    }

    pub(crate) fn wall_marks(&self, wx: i32, wy: i32) -> WallMarks {
        let mut marks = WallMarks::new();
        let Some(data) = self.inventory.store().get(&key(wx, wy)) else {
            return marks;
        };
        let expiry = f32::from(self.sandbox.blood_splat_lifespan_days) * 24.0;
        let now = self.world_age as f32;
        for row in data.chunks_exact(22) {
            let int = |i: usize| i32::from_be_bytes(row[i..i + 4].try_into().unwrap());
            let age = f32::from_bits(int(14) as u32);
            if !age.is_finite() || (expiry > 0.0 && now - age >= expiry) {
                continue;
            }
            marks
                .entry((row[0], row[1], int(2), int(6) as usize, int(10)))
                .or_default()
                .push((age.min(now), int(18)));
        }
        marks
    }

    fn wall_face(&self, at: At, north: bool) -> Option<Face> {
        let tiles = self.map.as_ref()?.tiles();
        let square = self.site(at)?;
        let fence = square.sprites.iter().any(|&s| tiles.is_hoppable(s, north));
        let axis = usize::from(!north);
        for (slot, &sprite) in square.sprites.iter().enumerate() {
            if !(if fence {
                tiles.is_hoppable(sprite, north)
            } else {
                tiles.vision(sprite).cuts[axis]
            }) {
                continue;
            }
            let index = square.legacy_object_index(slot);
            if let Some(nec_world::ObjectClass::Window(w)) = tiles.class_of(sprite) {
                if self
                    .authored_window_state(at, index as i16, w.perma_locked)
                    .destroyed
                {
                    continue;
                }
            }
            return Some(Face {
                at,
                index,
                sprite,
                fence,
            });
        }
        None
    }

    // IsoGridSquare.splatBlood searches west and north independently. Stop at
    // the first blocking edge even if it has no eligible decoration surface.
    fn faces(
        &self,
        (x, y, z): At,
        north: bool,
        distance: i32,
    ) -> Option<(Face, Option<Face>, Option<Face>)> {
        let world = ProjectileWorld(self);
        let blocked = |(x, y, z): At| {
            let a = [x as f32 + 0.5, y as f32 + 0.5, z as f32];
            let mut b = a;
            b[usize::from(north)] -= 1.0;
            world.collision(a, b).is_some()
        };
        for d in 0..distance {
            let at = if north { (x, y - d, z) } else { (x - d, y, z) };
            if !blocked(at) {
                continue;
            }
            let face = self.wall_face(at, north)?;
            let side = |n| {
                let p = if north {
                    (at.0 + n, at.1, z)
                } else {
                    (at.0, at.1 + n, z)
                };
                if face.fence || !blocked(p) {
                    return None;
                }
                self.wall_face(p, north).filter(|f| !f.fence)
            };
            return Some((face, side(-1), side(1)));
        }
        None
    }

    pub(super) fn save_vehicle_wall_marks(&mut self, pos: [f32; 3], now: u64) {
        let [x, y, _] = pos.map(|v| v.floor() as i32);
        let mut rng = Rng::new(now ^ (x as u64).rotate_left(32) ^ y as u64);
        self.save_wall_splats(pos, 3, 1, &mut rng);
    }

    // IsoPlayer.applyDamageFromVehicleHit also calls addBloodFromVehicleImpact
    // for survivors. This roll is independent of the later death effect.
    pub(super) fn save_impact_wall_marks(&mut self, pos: [f32; 3], rng: &mut Rng) {
        let count = 4 + rng.below(6);
        self.save_wall_splats(pos, 2, count, rng);
    }

    fn save_wall_splats(&mut self, pos: [f32; 3], distance: i32, base: u32, rng: &mut Rng) {
        let count = match self.sandbox.blood_level {
            2 => base / 2,
            3 => base,
            4 => base * 2,
            5 => base * 5,
            _ => return,
        };
        if count == 0 {
            return;
        }
        let Some(map) = &self.map else { return };
        let [x, y, z] = pos.map(|v| v.floor() as i32);
        let mut changes = BTreeMap::new();
        let mut mark = |face: Face, id: u32| {
            let sheet = if face.fence { "fence" } else { "wall" };
            let Some(sprite) = map
                .tiles()
                .sprite_id(&format!("overlay_blood_{sheet}_01_{id}"))
            else {
                return;
            };
            let (x, y, z) = face.at;
            let chunk = (x.div_euclid(8), y.div_euclid(8));
            let marks = changes
                .entry(chunk)
                .or_insert_with(|| self.wall_marks(chunk.0, chunk.1));
            marks
                .entry((
                    x.rem_euclid(8) as u8,
                    y.rem_euclid(8) as u8,
                    z,
                    face.index,
                    face.sprite,
                ))
                .or_default()
                .push((self.world_age as f32, sprite));
        };
        for north in [false, true] {
            let Some((face, left, right)) = self.faces((x, y, z), north, distance) else {
                continue;
            };
            let offset = 4 * u32::from(north);
            for _ in 0..count {
                if (left.is_some() || right.is_some()) && rng.below(2) == 0 {
                    let (a, b) = match (left, right) {
                        (Some(l), Some(_)) if rng.below(2) == 0 => (l, face),
                        (_, Some(r)) => (face, r),
                        (Some(l), None) => (l, face),
                        _ => unreachable!(),
                    };
                    let id = 24 + offset + 2 * rng.below(2) + 8 * rng.below(2);
                    mark(a, id + u32::from(!north));
                    mark(b, id + u32::from(north));
                } else {
                    mark(face, offset + 8 * rng.below(3) + rng.below(4));
                }
            }
        }
        if changes.is_empty() {
            return;
        }
        let mut writes: Vec<_> = changes
            .into_iter()
            .map(|((wx, wy), m)| StoreWrite::put(key(wx, wy), encode(&m)))
            .collect();
        writes.push(self.world_age_write());
        if let Err(e) = self.inventory.store_mut().commit(&writes) {
            eprintln!("could not save wall marks: {e}")
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use nec_proto::chunk::map_object_classes;
    #[test]
    fn impact_marks_have_a_shorter_reach_than_death_marks() {
        let media = nec_game::find_media_dir().unwrap();
        let data = nec_game::GameData::load(&media, "Muldraugh, KY").unwrap();
        let mut game = Game::new(data.inventory(Box::new(nec_persist::MemoryStore::new()), 19));
        game.set_world(data.world.clone());
        let mut rng = Rng::new(72);
        let count = |game: &Game| {
            game.wall_marks(1328, 1284)
                .into_iter()
                .filter(|((x, y, _, _, _), _)| *x == 5 && *y == 5)
                .map(|(_, m)| m.len())
                .sum::<usize>()
        };
        game.sandbox.blood_level = 3;
        let far = [10631.9375, 10277.089, 0.0];
        game.save_impact_wall_marks(far, &mut rng);
        assert_eq!(count(&game), 0);
        game.save_vehicle_wall_marks(far, 77);
        assert_eq!(count(&game), 1);
        let near = [10630.5, 10277.089, 0.0];
        game.sandbox.blood_level = 1;
        game.save_impact_wall_marks(near, &mut rng);
        assert_eq!(count(&game), 1);
        game.sandbox.blood_level = 2;
        game.save_impact_wall_marks(near, &mut rng);
        assert!((3..=5).contains(&count(&game)));
    }

    #[test]
    fn wall_marks_survive_chunk_reload_and_expire() {
        let media = nec_game::find_media_dir().unwrap();
        let data = nec_game::GameData::load(&media, "Muldraugh, KY").unwrap();
        let mut game = Game::new(data.inventory(Box::new(nec_persist::MemoryStore::new()), 19));
        game.set_world(data.world.clone());
        game.world_age = 123.0;
        game.sandbox.blood_splat_lifespan_days = 1;
        for (north, x, y) in [(true, 10741, 9405), (false, 10750, 9407)] {
            let face = game.wall_face((x, y, 0), north).unwrap();
            let chunk = (x / 8, y / 8);
            let raw = nec_game::read_chunk_terrain(&data.world, chunk.0, chunk.1);
            let build = |marks: &WallMarks| {
                data.chunk_blob_with_marks(chunk, &raw, &[], &[], &[], &[], &[], &[], marks, &Default::default())
                    .0
            };
            let plain = build(&WallMarks::new());
            let classes = map_object_classes(&plain).unwrap();
            let key = ((x % 8) as u8, (y % 8) as u8, 0, face.index, face.sprite);
            let pos = [x as f32 + 0.5, y as f32 + 0.5, 0.0];
            game.sandbox.blood_level = 2;
            let read = |g: &Game| g.wall_marks(chunk.0, chunk.1);
            let before = read(&game);
            game.save_vehicle_wall_marks(pos, 123);
            assert_eq!(read(&game), before);
            game.sandbox.blood_level = 5;
            game.save_vehicle_wall_marks(pos, 149);
            let faces = [true, false]
                .into_iter()
                .filter(|&axis| {
                    game.faces((x, y, 0), axis, 3)
                        .is_some_and(|(f, _, _)| f.at == face.at && f.index == face.index)
                })
                .count();
            assert!(faces > 0);
            assert_eq!(read(&game)[&key].len(), 5 * faces);
            for i in 0..7 {
                game.save_vehicle_wall_marks(pos, i)
            }
            let marks = read(&game);
            let list = &marks[&key];
            assert_eq!(list.len(), 32);
            let blob = build(&marks);
            assert_eq!(map_object_classes(&blob).unwrap(), classes);
            for &(age, id) in list {
                let (sheet, _) = data.world.tiles().name_of(id).unwrap();
                assert!(sheet.starts_with("overlay_blood_wall_01"));
                let record = [age.to_be_bytes(), id.to_be_bytes()].concat();
                assert!(blob.windows(8).any(|s| s == record));
            }
            game.world_age += 24.0;
            assert!(read(&game).is_empty());
            assert_eq!(build(&read(&game)), plain);
        }
    }
}
