//! Dedicated helicopter event. The clients own the looping audio, while the
//! server moves one shared source and produces intermittent world sounds.
use super::{Game, PacketType, Target};
use nec_game::loot::Rng;

pub(super) struct Helicopter {
    rng: Rng,
    flight: Option<Flight>,
}

impl Helicopter {
    pub(super) fn new(seed: u64) -> Self {
        Self {
            rng: Rng::new(seed ^ 0x7d1e_43de_165e_6301),
            flight: None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Phase {
    Arriving,
    Hovering,
    Searching,
    Leaving,
}

type Point = (f32, f32);
fn distance(a: Point, b: Point) -> f32 {
    (a.0 - b.0).hypot(a.1 - b.1)
}

struct Flight {
    target: i16,
    pos: Point,
    goal: Point,
    velocity: Point,
    phase: Phase,
    last_ms: u64,
    over_ms: u64,
    unseen_ms: u64,
}

impl Flight {
    fn new(target: i16, (x, y): Point, now: u64) -> Self {
        Self {
            target,
            pos: (x + 1000., y + 1000.),
            goal: (x, y),
            velocity: (0., 0.),
            phase: Phase::Arriving,
            last_ms: now,
            over_ms: 0,
            unseen_ms: 0,
        }
    }

    fn steer(&mut self, goal: Point, speed: f32) {
        self.goal = goal;
        let d = distance(goal, self.pos);
        if d > 0. {
            self.velocity = (
                (goal.0 - self.pos.0) * speed / d,
                (goal.1 - self.pos.1) * speed / d,
            );
        }
    }

    fn advance(&mut self, dt: u64, target: Option<Point>, visible: bool, rng: &mut Rng) {
        if let Some(at) = target {
            match self.phase {
                Phase::Arriving if distance(self.pos, self.goal) < 2. => {
                    self.phase = Phase::Hovering
                }
                Phase::Arriving => self.steer(at, 22.5),
                Phase::Hovering | Phase::Searching => {
                    self.over_ms += dt;
                    if self.over_ms > 60000 {
                        self.phase = Phase::Leaving;
                    } else if self.phase == Phase::Searching && visible {
                        self.unseen_ms = 0;
                        self.phase = Phase::Hovering;
                    } else {
                        if !visible {
                            self.unseen_ms += dt;
                        }
                        if self.phase == Phase::Hovering && self.unseen_ms > 15000 {
                            self.phase = Phase::Searching;
                        } else if distance(self.pos, self.goal) < 1. {
                            let width = if self.phase == Phase::Searching {
                                200
                            } else {
                                100
                            };
                            let mut offset = || rng.below(width) as f32 - width as f32 / 2.;
                            self.steer((at.0 + offset(), at.1 + offset()), 15.);
                        }
                    }
                }
                Phase::Leaving => {}
            }
        } else {
            self.phase = Phase::Leaving;
        }
        let seconds = dt as f32 / 1000.;
        let next = (
            self.pos.0 + self.velocity.0 * seconds,
            self.pos.1 + self.velocity.1 * seconds,
        );
        self.pos = if self.phase != Phase::Leaving
            && distance(next, self.goal) > distance(self.pos, self.goal)
        {
            self.goal
        } else {
            next
        };
    }
}

impl Game {
    pub(super) fn command_chopper(&mut self, action: Option<&str>) -> &'static str {
        match action {
            Some("stop") => {
                if let Some(f) = self.helicopter.flight.take() {
                    self.send_helicopter(f.pos, false);
                }
                "Chopper deactivated"
            }
            None | Some("start") => {
                let now = self.now_ms();
                let index = self.helicopter.rng.below(self.positions.len() as u32);
                self.helicopter.flight = self
                    .positions
                    .iter()
                    .nth(index as usize)
                    .map(|(&id, &(x, y, _))| Flight::new(id, (x, y), now));
                if action.is_none() {
                    "Chopper launched"
                } else {
                    "Chopper activated"
                }
            }
            _ => "Place a helicopter event on a random player",
        }
    }

    fn send_helicopter(&mut self, (x, y): Point, active: bool) {
        let mut bytes = Vec::with_capacity(9);
        bytes.extend(x.to_be_bytes());
        bytes.extend(y.to_be_bytes());
        bytes.push(active.into());
        self.push(Target::Near, PacketType::Helicopter, bytes);
    }

    fn helicopter_visible(&mut self, (x, y, z): (f32, f32, f32)) -> bool {
        let (x, y, z) = (x.floor() as i32, y.floor() as i32, z.floor() as i32);
        if self
            .map
            .as_ref()
            .is_some_and(|map| map.room_id_at(x, y, z).is_some())
        {
            return false;
        }
        z != 0
            || !self
                .foraging
                .as_mut()
                .and_then(|zones| zones.ground_zone(x, y).ok().flatten())
                .is_some_and(|zone| matches!(zone.name.as_ref(), "Forest" | "DeepForest"))
    }

    pub(super) fn tick_helicopter(&mut self, now: u64) {
        // Stock dedicated updates at 10 Hz, independent of the world clock.
        let Some(f) = self.helicopter.flight.as_ref() else {
            return;
        };
        let dt = now.saturating_sub(f.last_ms);
        if dt < 100 {
            return;
        }
        let mut f = self.helicopter.flight.take().unwrap();
        f.last_ms = now;
        if f.phase == Phase::Leaving
            && !self
                .positions
                .values()
                .any(|&(x, y, _)| distance(f.pos, (x, y)) < 1000.)
        {
            self.send_helicopter(f.pos, false);
            return;
        }
        let target = self
            .positions
            .get(&f.target)
            .copied()
            .filter(|_| !self.dead.contains(&f.target));
        let visible = matches!(f.phase, Phase::Hovering | Phase::Searching)
            && target.is_some_and(|at| self.helicopter_visible(at));
        if self.helicopter.rng.below(100) == 0 {
            self.event_noise((f.pos.0.floor() as i32, f.pos.1.floor() as i32, 0), 500);
        }
        f.advance(
            dt,
            target.map(|(x, y, _)| (x, y)),
            visible,
            &mut self.helicopter.rng,
        );
        self.send_helicopter(f.pos, true);
        self.helicopter.flight = Some(f);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::game::tests::game;

    #[test]
    fn chopper_controls_replicate_one_flight_and_stop_once() {
        let mut g = game();
        g.positions.clear();
        assert_eq!(g.console_command("chopper start"), "Chopper activated");
        assert!(g.helicopter.flight.is_none());
        g.positions.insert(1, (10., 20., 0.));
        assert_eq!(g.console_command("chopper"), "Chopper launched");
        let now = g.helicopter.flight.as_ref().unwrap().last_ms;
        g.outbox.clear();
        g.tick_helicopter(now + 99);
        assert!(g.outbox.is_empty());
        g.tick_helicopter(now + 100);
        let p = &g.outbox[0];
        assert!(matches!(p.target, Target::Near));
        assert_eq!(p.kind, PacketType::Helicopter);
        let x = f32::from_be_bytes(p.payload[..4].try_into().unwrap());
        let y = f32::from_be_bytes(p.payload[4..8].try_into().unwrap());
        assert!((distance((x, y), (1010., 1020.)) - 2.25).abs() < 0.001);
        assert_eq!(p.payload[8], 1);
        let mut off = p.payload.clone();
        off[8] = 0;
        g.console_command("chopper wrong");
        assert_eq!(g.console_command("chopper stop"), "Chopper deactivated");
        g.console_command("chopper stop");
        g.tick_helicopter(now + 500);
        assert_eq!(g.outbox.len(), 2);
        assert_eq!(g.outbox[1].payload, off);
    }

    #[test]
    fn helicopter_follows_then_searches_and_leaves_after_combined_minute() {
        let mut f = Flight::new(1, (0., 0.), 0);
        let mut rng = Rng::new(42);
        let target = Some((20., 5.));
        for _ in 0..660 {
            f.advance(100, target, false, &mut rng);
            if f.phase == Phase::Hovering {
                break;
            }
        }
        assert_eq!(f.phase, Phase::Hovering);
        assert!(distance(f.pos, target.unwrap()) < 2.);
        for _ in 0..150 {
            f.advance(100, target, false, &mut rng);
        }
        assert_eq!(f.phase, Phase::Hovering);
        f.advance(100, target, false, &mut rng);
        assert_eq!(f.phase, Phase::Searching);
        f.advance(100, target, true, &mut rng);
        assert_eq!(f.phase, Phase::Hovering);
        assert_eq!(f.unseen_ms, 0);
        for _ in 0..448 {
            f.advance(100, target, true, &mut rng);
        }
        assert_eq!(f.phase, Phase::Hovering);
        f.advance(100, target, true, &mut rng);
        assert_eq!(f.phase, Phase::Leaving);
    }

    #[test]
    fn helicopter_departure_and_sound_have_distinct_listener_ranges() {
        let mut g = game();
        g.positions.insert(1, (480., 480., 1.));
        g.positions.insert(2, (501., 0., 0.));
        g.outbox.clear();
        g.event_noise((0, 0, 0), 500);
        assert_eq!(g.outbox.len(), 1);
        assert!(matches!(g.outbox[0].target, Target::Player(1)));
        assert_eq!(&g.outbox[0].payload[29..], &[0, 0, 0, 1, 255, 255, 0]);
        let mut flight = Flight::new(3, (-1000., -1000.), 0);
        flight.velocity = (15., 0.);
        g.helicopter.flight = Some(flight);
        g.tick_helicopter(100);
        assert_eq!(g.helicopter.flight.as_ref().unwrap().phase, Phase::Leaving);
        g.tick_helicopter(200);
        assert!(g.helicopter.flight.is_some());
        g.positions.clear();
        g.tick_helicopter(300);
        assert!(g.helicopter.flight.is_none());
        assert_eq!(g.outbox.last().unwrap().payload[8], 0);
    }
}
