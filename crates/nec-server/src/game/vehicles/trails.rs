//! Stock player death sends a local visual effect and independently simulates
//! short-lived particles on the server for persistent floor marks.
use super::{vehicle, Game, PacketType, Target};
use crate::game::topology::projectile::ProjectileWorld;
use nec_game::loot::Rng;
use nec_game::thrown::{Collision, CollisionWorld};
use std::collections::HashMap;

type Tile = (i32, i32, i32);

fn tile([x, y, z]: [f32; 3]) -> Tile {
    (x.floor() as i32, y.floor() as i32, z.floor() as i32)
}

fn wall_check(game: &Game) -> impl FnMut([f32; 3], [f32; 3]) -> bool + '_ {
    let mut edges = HashMap::new();
    let world = ProjectileWorld(game);
    move |from, to| {
        let key = (tile(from), tile(to));
        game.map.is_some()
            && key.0 != key.1
            && *edges.entry(key).or_insert_with(|| {
                matches!(
                    world.collision(from, to),
                    Some(Collision::WallX | Collision::WallY)
                )
            })
    }
}

pub(super) struct Trail {
    victim: i16,
    next: u64,
    rng: Rng,
    particles: Vec<Particle>,
}

struct Particle {
    at: [f32; 3],
    velocity: [f32; 3],
    alternate: bool,
}

impl Particle {
    // IsoPhysicsObject at the dedicated server's 10 Hz. Stop after the last
    // bounce that can lift the particle back off the floor.
    fn advance(&mut self, blocked: &mut impl FnMut([f32; 3], [f32; 3]) -> bool) -> bool {
        let mut target = self.at;
        let decay = 0.9_f32.powi(3);
        for axis in 0..2 {
            let old = self.velocity[axis];
            self.velocity[axis] *= decay;
            target[axis] += (old - self.velocity[axis]) * 2.7;
        }
        // IsoPhysicsObject.postupdate stops on the first colliding substep.
        // Apply the next tick's reflection before its decay, leaving the
        // tangential component intact. IsoMovingObject caps each step at 1.
        let distance = (target[0] - self.at[0]).hypot(target[1] - self.at[1]);
        let steps = (distance.ceil() as usize).clamp(1, 8);
        for remaining in (1..=steps).rev() {
            let dx = target[0] - self.at[0];
            let dy = target[1] - self.at[1];
            let divisor = (remaining as f32).max(dx.hypot(dy));
            let [x, y, z] = self.at;
            let next = [x + dx / divisor, y + dy / divisor, z];
            let via_x = [next[0], y, z];
            let via_y = [x, next[1], z];
            let mut stop_x = blocked(self.at, via_x);
            let mut stop_y = blocked(self.at, via_y);
            // IsoGridSquare.CalculateCollide checks both routes around a corner.
            // IsoMovingObject tries both slides and keeps the longer one. Equal
            // lengths favor the second attempt, alternating on each substep.
            if !stop_x
                && !stop_y
                && x.floor() != next[0].floor()
                && y.floor() != next[1].floor()
                && (blocked(next, via_x) || blocked(next, via_y))
            {
                let ax = (next[0] - x).abs();
                let ay = (next[1] - y).abs();
                stop_x = ax < ay || (ax == ay && !self.alternate);
                stop_y = !stop_x;
            }
            self.alternate = !self.alternate;
            for (axis, stop) in [stop_x, stop_y].into_iter().enumerate() {
                if stop {
                    self.velocity[axis] *= -0.5;
                } else {
                    self.at[axis] = next[axis];
                }
            }
            if stop_x || stop_y {
                break;
            }
        }
        let floor = self.at[2].floor();
        let vz = &mut self.velocity[2];
        *vz = (*vz - 0.015).max(-0.05);
        self.at[2] += *vz * 1.2;
        if self.at[2] <= floor {
            self.at[2] = floor;
            *vz *= -0.5;
            return *vz > 0.015;
        }
        true
    }
}

impl Trail {
    fn new(
        victim: i16,
        mut at: [f32; 3],
        dir: (f32, f32),
        radial: bool,
        level: u8,
        now: u64,
    ) -> Self {
        at[2] += 0.5;
        let mut rng = Rng::new(now ^ u64::from(at[0].to_bits()) << 32 ^ u64::from(at[1].to_bits()));
        let mut particles = Vec::new();
        let mut add = |x: f32, y: f32, rng: &mut Rng| {
            let mut jitter = || rng.below(4000) as f32 / 10000.0 - 0.2;
            particles.push(Particle {
                alternate: false,
                at,
                velocity: [x + jitter(), y + jitter(), 0.0],
            });
        };
        if radial {
            for x in -1..=1 {
                for y in -1..=1 {
                    if (x, y) != (0, 0) {
                        let mut speed = || 0.25 + 0.25 * nec_game::condition::random_unit(&mut rng);
                        add(x as f32 * speed(), y as f32 * speed(), &mut rng);
                    }
                }
            }
            add(dir.0 * 0.8, dir.1 * 0.8, &mut rng);
        } else {
            // IsoGameCharacter.doDeathSplatterAndSounds, ordinary vehicle kill.
            let (repeats, first, second) = match level {
                2 => (1, 5, 2),
                4 => (3, 2, 0),
                5 => (10, 0, 0),
                _ => (1, 3, 0),
            };
            add(dir.0 * 1.5, dir.1 * 1.5, &mut rng);
            for _ in 0..repeats {
                for (chance, speeds) in [
                    (first, &[1.5, 1.5, 1.8, 1.9][..]),
                    (second, &[3.5, 3.8, 3.9, 1.5, 3.8, 3.9][..]),
                    (6, &[0.8][..]),
                ] {
                    for &speed in speeds {
                        if rng.below(chance) == 0 {
                            add(dir.0 * speed, dir.1 * speed, &mut rng);
                        }
                    }
                }
            }
        }
        Self {
            victim,
            next: now + 100,
            rng,
            particles,
        }
    }
}

// IsoGameCharacter.applyDeltas and AnimationPlayer.DoAngles at normal walk.
// Turning can stop partway through a short movement while the player idles.
const WALK_TURN: f32 = 0.15 * 0.8 * 60.0 * 0.5;

fn rotate_towards(angle: f32, facing: f32, limit: f32) -> f32 {
    let (sin, cos) = (facing - angle).sin_cos();
    angle + sin.atan2(cos).clamp(-limit, limit)
}

pub(super) struct BodyTurn {
    pub(super) angle: f32,
    position: [f32; 2],
    moving: bool,
}

impl BodyTurn {
    fn update(&mut self, position: [f32; 2], facing: f32, flags: i16, speed: f32) {
        use nec_proto::zombie::PlayerPosition;
        let moving = flags & PlayerPosition::DEFERRED_MOVEMENT != 0;
        let [x, y] = self.position;
        let distance = (position[0] - x).hypot(position[1] - y);
        // Prediction.speed is in tiles/s. Estimate moving time from travel
        // rather than counting updates (which vary with Movement Pacing).
        if (moving || self.moving) && distance > 0.0 {
            // Short steps can consist entirely of stationary predictions
            // with hasDeferredMovement set. Use the measured ordinary walk
            // speed in that case (turn-step frame 3373).
            let speed = if speed > 0.0 { speed } else { 1.91 };
            let rate = if flags & PlayerPosition::SPRINTING != 0 {
                0.75
            } else if flags & PlayerPosition::RUNNING != 0 {
                0.8
            } else {
                1.0
            };
            self.angle = rotate_towards(self.angle, facing, WALK_TURN * rate * (distance / speed));
        }
        self.moving = moving;
        self.position = position;
    }
}

impl Game {
    pub(in crate::game) fn clear_body_turn(&mut self, player: i16) {
        self.vehicles.body_turns.remove(&player);
    }

    pub(in crate::game) fn note_body_turn(
        &mut self,
        player: i16,
        position: nec_proto::zombie::PlayerPosition,
        flags: i16,
        facing: f32,
        speed: f32,
    ) {
        let xy = [position.x, position.y];
        let turn = self.vehicles.body_turns.entry(player).or_insert(BodyTurn {
            angle: facing,
            position: xy,
            moving: false,
        });
        if !self.latest_player_motion.contains_key(&player) {
            // A teleport changes the reference position without walking.
            turn.position = xy;
            turn.moving = false;
        }
        turn.update(xy, facing, flags, speed);
    }

    pub(super) fn vehicle_fall_position(
        &self,
        mut at: [f32; 3],
        mut body: f32,
        facing: f32,
    ) -> [f32; 3] {
        // Zombie_Death Bip01 X/Y sampled at 100 ms server intervals,
        // playback 1.52, clamped at the final moving key (3200/4800 s).
        const ROOT: [[f32; 2]; 6] = [
            [0.0, 0.042143],
            [0.0006686, 0.0151985],
            [0.0129158, -0.0582592],
            [0.000265, -0.1340978],
            [-0.0044989, -0.1515902],
            [-0.005633, -0.152345],
        ];
        let mut delta = [0.0; 2];
        for (i, pair) in ROOT.windows(2).enumerate() {
            // A settled idle pose blends over 0.20 s. With a residual turn
            // the first full root interval follows the turn transition.
            let weight = if i == 0 && (body - facing).cos() > 0.999999 {
                0.5
            } else {
                1.0
            };
            let forward = 1.6 * weight * (pair[1][1] - pair[0][1]);
            let side = -1.6 * weight * (pair[1][0] - pair[0][0]);
            let (sin, cos) = body.sin_cos();
            delta[0] += forward * cos - side * sin;
            delta[1] += forward * sin + side * cos;
            body = rotate_towards(body, facing, WALK_TURN * 0.1);
        }
        let mut blocked = wall_check(self);
        for axis in 0..2 {
            let mut next = at;
            next[axis] += delta[axis];
            if let Some(map) = self.map.as_ref().filter(|_| tile(at) != tile(next)) {
                if blocked(at, next) || !self.site(tile(next)).is_some_and(|sq| {
                    sq.sprites.iter().any(|&id| map.tiles().is_floor(id))
                }) {
                    continue;
                }
            }
            at = next;
        }
        at
    }

    pub(super) fn vehicle_death_effects(
        &mut self,
        victim: i16,
        at: [f32; 3],
        dir: (f32, f32),
        radial: bool,
        now: u64,
    ) {
        self.push(
            Target::Near,
            PacketType::BloodSplatter,
            vehicle::player_death_splatter(at, dir, radial),
        );
        if self.sandbox.blood_level > 1 {
            self.save_vehicle_wall_marks(at, now);
            self.save_impact_floor_blood(&[at]);
            self.vehicles.trails.push(Trail::new(
                victim,
                at,
                dir,
                radial,
                self.sandbox.blood_level,
                now,
            ));
        }
    }

    pub(super) fn tick_vehicle_trails(&mut self, now: u64) {
        let mut trails = std::mem::take(&mut self.vehicles.trails);
        let mut marks = Vec::new();
        let mut blocked = wall_check(self);
        trails.retain_mut(|trail| {
            while trail.next <= now && !trail.particles.is_empty() {
                trail.next += 100;
                trail.particles.retain_mut(|p| {
                    let [x, y, z] = p.at;
                    if z.fract() != 0.0 && trail.rng.below(4) == 0 {
                        marks.push((
                            [x, y, z.floor()],
                            trail.rng.below(8) as u8,
                            Some(trail.victim),
                        ));
                    }
                    p.advance(&mut blocked)
                });
            }
            !trail.particles.is_empty()
        });
        drop(blocked);
        self.vehicles.trails = trails;
        self.add_typed_floor_blood(marks.into_iter());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn diagonal_trail_checks_both_routes_and_slides_along_the_longer_open_axis() {
        // Four edges: origin to X, origin to Y, destination to X and destination to Y.
        for sx in [-1, 1] {
            for sy in [-1, 1] {
                for mask in 0..16 {
                    let start = [0.75 * sx as f32, 0.75 * sy as f32, 0.5];
                    let mut p = Particle {
                        alternate: false,
                        at: start,
                        velocity: [0.8 * sx as f32, 0.6 * sy as f32, 0.0],
                    };
                    let origin = tile(start);
                    let dest = (origin.0 + sx, origin.1 + sy, 0);
                    let mut edge = |from, to| {
                        let (a, b) = (tile(from), tile(to));
                        if a == b {
                            return false;
                        }
                        let x_axis = a.0 != b.0;
                        let far = a == dest || b == dest;
                        mask & match (far, x_axis) {
                            (false, true) => 1,
                            (false, false) => 2,
                            (true, false) => 4,
                            (true, true) => 8,
                        } != 0
                    };
                    assert!(p.advance(&mut edge));
                    let travel_x = mask & 1 == 0;
                    let travel_y = mask == 0 || (!travel_x && mask & 2 == 0);
                    assert_eq!(p.at[0] != start[0], travel_x, "mask {mask}");
                    assert_eq!(p.at[1] != start[1], travel_y, "mask {mask}");
                }
            }
        }
    }

    #[test]
    fn corner_slide_alternates_only_when_the_two_distances_match() {
        for alternate in [false, true] {
            for (vx, vy, keep_x) in [(0.8, 0.6, true), (0.6, 0.8, false), (0.7, 0.7, alternate)] {
                let mut p = Particle {
                    alternate,
                    at: [0.75, 0.75, 0.5],
                    velocity: [vx, vy, 0.0],
                };
                let mut far_edge = |from, to| tile(from) == (1, 1, 0) && tile(to) == (1, 0, 0);
                assert!(p.advance(&mut far_edge));
                assert_eq!(p.at[0] > 1.0, keep_x);
                assert_eq!(p.at[1] > 1.0, !keep_x);
                assert_eq!(p.alternate, !alternate);
                assert_eq!(p.velocity[0] > 0.0, keep_x);
                assert_eq!(p.velocity[1] > 0.0, !keep_x);
            }
        }
    }

    #[test]
    fn fast_trail_rebounds_at_first_wall_and_retains_tangential_motion() {
        for sign in [-1.0, 1.0] {
            let mut p = Particle {
                alternate: false,
                at: [0.5, 0.5, 0.5],
                velocity: [sign * 10.0, 0.2, 0.0],
            };
            let mut wall = |_: [f32; 3], to: [f32; 3]| (to[0] - 0.5).abs() >= 2.5;
            assert!(p.advance(&mut wall));
            assert!((p.at[0] - 0.5).abs() < 2.5);
            assert!((p.velocity[0] + sign * 3.645).abs() < 0.0001);
            assert!((p.velocity[1] - 0.1458).abs() < 0.0001);
            let before = p.at;
            assert!(p.advance(&mut wall));
            assert!(sign * (p.at[0] - before[0]) < 0.0);
            assert!(p.at[1] > before[1]);
        }
    }

    #[test]
    fn short_step_without_prediction_speed_still_turns_the_body() {
        // turn-west, turn2 frames 547, 568 and 572. All three speeds were zero.
        let mut turn = BodyTurn {
            position: [10641.970, 9510.002],
            moving: false,
            angle: std::f32::consts::FRAC_PI_4,
        };
        let ne = -turn.angle;
        turn.update([10641.990, 9509.996], ne, 0x4100, 0.0);
        turn.update([10642.200, 9509.817], ne, 0x4100, 0.0);
        turn.update([10642.229, 9509.788], ne, 0x4000, 0.0);
        assert!((turn.angle - 0.15).abs() < 0.02);
        let mut wrap = rotate_towards(3.1, -3.1, 0.05);
        assert!(wrap > 3.1);
        wrap = rotate_towards(wrap, -3.1, 0.05);
        assert!((wrap.sin() - (-3.1_f32).sin()).abs() < 0.001);
    }

    #[test]
    fn standing_falls_follow_stock_facing_on_the_highway_and_beside_a_fence() {
        let media = nec_game::find_media_dir().unwrap();
        let data = nec_game::GameData::load(&media, "Muldraugh, KY").unwrap();
        let mut game = Game::new(data.inventory(Box::new(nec_persist::MemoryStore::new()), 19));
        game.set_world(data.world.clone());
        let ne = -std::f32::consts::FRAC_PI_4;
        let sw = std::f32::consts::PI + ne;
        // A short northeast step from southeast leaves part of the
        // turn for the fall. Repeated idle packets must not finish it.
        let mut turn = BodyTurn {
            position: [10641.988, 9509.989],
            moving: false,
            angle: -ne,
        };
        let speed = 1.909;
        turn.update([10642.121, 9509.901], ne, 0x100, speed);
        turn.update([10642.254, 9509.766], ne, 0, speed);
        let body = turn.angle;
        turn.update(turn.position, ne, 0, speed);
        assert_eq!(turn.angle, body);
        assert!(body > 0.0 && body < 0.2);
        // Stock fall-twist starts with a measured -31.69 degree target
        // twist. This longer step stayed east of the same tile edge.
        for (start, initial, angle, end) in [
            ([10642.247, 9509.773, 0.0], body, ne, [10641.975, 9509.900]),
            ([10642.253, 9509.766, 0.0], body, ne, [10641.995, 9509.914]),
            ([10642.254, 9509.766, 0.0], body, ne, [10641.981, 9509.892]),
            ([10642.299, 9509.720, 0.0], ne + 31.69_f32.to_radians(), ne, [10642.059, 9509.896]),
            ([10641.570, 9510.094, 0.0], sw, sw, [10641.756, 9509.835]),
            ([10631.938, 10277.089, 0.0], ne, ne, [10631.739, 10277.300]),
        ] {
            let [x, y, z] = game.vehicle_fall_position(start, initial, angle);
            assert!((x - end[0]).hypot(y - end[1]) < 0.06, "{start:?} -> {x},{y}");
            assert_eq!(x.floor(), end[0].floor());
            assert_eq!(z, start[2]);
            assert_eq!(y.floor(), end[1].floor());
        }
    }

    #[test]
    fn trail_bounces_at_closed_map_door_and_passes_after_opening() {
        let media = nec_game::find_media_dir().unwrap();
        let data = nec_game::GameData::load(&media, "Muldraugh, KY").unwrap();
        let mut game = Game::new(data.inventory(Box::new(nec_persist::MemoryStore::new()), 19));
        game.set_world(data.world.clone());
        let particle = || Particle {
            alternate: false,
            at: [10780.5, 9514.5, 0.5],
            velocity: [0.0, 1.0, 0.0],
        };
        let fall = |g: &Game| g.vehicle_fall_position(
            [10780.5, 9514.9, 0.0], -std::f32::consts::FRAC_PI_2, -std::f32::consts::FRAC_PI_2,
        );
        assert_eq!(fall(&game)[1], 9514.9);
        let mut closed = particle();
        assert!(closed.advance(&mut wall_check(&game)));
        assert_eq!(closed.at[1], 9514.5);
        assert!(closed.velocity[1] < 0.0);
        assert!(closed.advance(&mut wall_check(&game)));
        assert!(closed.at[1] < 9514.5);
        for x in 10779..=10782 {
            nec_game::object_state::set_door(
                game.inventory.store_mut(),
                (x, 9515, 0),
                1,
                true,
                false,
            )
            .unwrap();
        }
        assert!(fall(&game)[1] > 9515.0);
        let mut open = particle();
        assert!(open.advance(&mut wall_check(&game)));
        assert!(open.at[1] > 9515.0);
        assert!(open.velocity[1] > 0.0);
    }
}
