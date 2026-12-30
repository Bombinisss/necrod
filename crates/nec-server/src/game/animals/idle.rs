//! Transient BaseAnimalBehavior timers, in world hours. A new observation
//! starts a fresh idle cycle. Off-screen growth has no active animation.
use super::{needs::Speed, Game, Place, Record, Rng, Species};

#[derive(Default, Clone, Copy)]
pub(super) struct Idle {
    sit: Option<(f64, f64)>,
    pub(super) sitting: bool,
    wander_at: Option<f64>,
    pub(super) destination: Option<(i32, i32)>,
    pub(super) moved: bool,
    pub(super) eating_at: Option<super::At>,
    pub(super) grazing: Option<super::At>,
}

impl Idle {
    fn force_sit(&mut self, now: f64, hunger: f32, exposed_rain: f32, attached: bool) {
        if hunger > 0.2 || attached || exposed_rain > 0.05 {
            self.sit = None;
            self.sitting = false;
        } else if exposed_rain == 0.0 {
            self.sitting = !self.sitting;
            let start = now - 10.0 / 3600.0;
            self.sit = self.sitting.then_some((start, start + 10.0));
            if self.sitting {
                self.destination = None;
                self.moved = false;
            }
        }
    }

    pub(super) fn ready_to_wander(now: f64) -> Self {
        Self { wander_at: Some(now), ..Self::default() }
    }

    fn check_sit(&mut self, now: f64, hunger: f32, exposed_rain: f32, rng: &mut Rng) {
        if hunger > 0.2 || exposed_rain > 0.05 {
            self.sit = None;
            self.sitting = false;
            return;
        }
        if exposed_rain > 0.0 {
            return;
        }
        let (start, end) = *self.sit.get_or_insert_with(|| {
            let start = now + f64::from(10800 + rng.below(14400)) / 3600.0;
            (start, start + f64::from(3600 + rng.below(3600)) / 3600.0)
        });
        self.sitting = now > start && now <= end;
        if now > end {
            self.sit = None;
        }
    }

    fn destination(x: i32, y: i32, rng: &mut Rng) -> (i32, i32) {
        (x + rng.below(16) as i32 - 8, y + rng.below(16) as i32 - 8)
    }

    fn interval(base: f32, speed: Speed, rain: bool, fidget: bool, rng: &mut Rng) -> f64 {
        let factor = 1.0 + 4.0 * f64::from(rng.below(1 << 24)) / f64::from(1 << 24);
        let mut interval = f64::from(base) * factor * speed.wander_interval() as f64;
        if fidget {
            interval /= 10.0;
        }
        if rain {
            interval *= 3.0;
        }
        interval
    }
}

impl Game {
    // These are runtime behavior commands, not changes to IsoAnimal.save.
    // Share one selected animation with every recipient of the animal.
    pub(super) fn edit_animal_idle(&mut self, id: i16, command: &str) {
        let animal = &self.animals.records[&id];
        let species = &self.animals.species[&animal.kind];
        match command {
            "forceWander" => {
                // Expire the idle wait. Ordinary route selection can still fail.
                self.animals.idle.entry(id).or_default().wander_at = Some(self.world_age);
            }
            "forceSit" => {
                let (x, y, z) = animal.at();
                let mut rain = self.precipitation();
                if rain > 0.0 && self.thermal_enclosure([x, y, z]).roof {
                    rain = 0.0;
                }
                self.animals.idle.entry(id).or_default().force_sit(
                    self.world_age, animal.hunger, rain, self.animals.leads.contains_key(&id),
                );
                self.publish_animal(id, true);
            }
            "randomIdle" | "happy" => {
                let (prefix, count) = if command == "happy" {
                    ("happy", species.happy_animations)
                } else {
                    if species.sitting_animations > 0 && self.animals.idle.get(&id).is_some_and(|s| s.sitting) {
                        // Stock sets sittingAnim here. AnimalPacket only carries idleAction.
                        return;
                    }
                    ("idle", species.idle_animations)
                };
                if count == 0 {
                    return;
                }
                let action = format!("{prefix}{}", 1 + self.craft_wear_rng.below(u32::from(count)));
                for actor in self.known_animal_recipients(id) {
                    self.animal_update_with_idle(actor, &[], &[id], true, Some((id, &action)));
                }
            }
            _ => {}
        }
    }

    pub(super) fn idle_cycle(
        &self,
        id: i16,
        record: &Record,
        species: &Species,
        speed: Speed,
        observed: bool,
        hash: u64,
    ) -> Idle {
        if !observed
            || !matches!(record.place, Place::Ground)
            || self.animals.leads.contains_key(&id)
            || (record.tied.is_some() && !self.animals.idle.get(&id).is_some_and(|s| s.sitting))
            || self.timed.iter().any(|action| {
                matches!(&action.effect, crate::game::Effect::Animal(job)
                    if job.id == id && matches!(job.operation, super::Operation::Shear(..) | super::Operation::Milk(..)))
            })
        {
            return Idle::default();
        }
        let mut idle = self.animals.idle.get(&id).copied().unwrap_or_default();
        let now = self.world_age;
        let mut rng = Rng::new(hash);
        let rain = self.precipitation();
        if species.sit_randomly || idle.sitting {
            let (x, y, z) = record.at();
            let sheltered = rain > 0.0 && self.thermal_enclosure([x, y, z]).roof;
            idle.check_sit(
                now,
                record.hunger,
                if sheltered { 0.0 } else { rain },
                &mut rng,
            );
        } else {
            idle.sitting = false;
            idle.sit = None;
        }
        idle.moved = false;
        if idle.sitting {
            idle.destination = None;
        }
        if !idle.sitting
            && idle.destination.is_none()
            && idle.wander_at.is_none_or(|due| now >= due)
        {
            let fidget = self
                .animals
                .needs
                .get(&record.id)
                .is_some_and(|genes| genes.fidget);
            let delay = if record.hunger > 0.3 {
                200.0
            } else {
                Idle::interval(species.wander_mul, speed, rain > 0.0, fidget, &mut rng)
            };
            // IsoGameCharacter decrements by getMultiplier()/1.6. At stock
            // reference speed this is 30 units/s; both clocks accelerate together.
            let units_per_hour = 30.0 * self.sandbox.minutes_per_day() * 60.0 / 24.0;
            if idle.wander_at.is_some() {
                let (x, y, z) = record.at();
                let (tx, ty) = Idle::destination(x, y, &mut rng);
                if (tx, ty) != (x, y)
                    && tx.abs_diff(record.origin.0) <= record.wander as u32
                    && ty.abs_diff(record.origin.1) <= record.wander as u32
                    && self.animal_topology_allows_standing((tx, ty, z))
                    && !self.water_tile((tx, ty, z))
                {
                    idle.destination = Some((tx, ty));
                }
            }
            idle.wander_at = Some(now + delay / units_per_hour);
        }
        idle
    }
}

#[cfg(test)]
mod tests {
    use super::super::tests::with_hen;
    use super::*;

    #[test]
    fn forced_sit_toggles_and_obeys_stock_cancellations() {
        let mut idle = Idle { destination: Some((3, 5)), moved: true, ..Idle::default() };
        idle.force_sit(50., 0.2, 0., false);
        assert!(idle.sitting && idle.destination.is_none() && !idle.moved);
        let (start, end) = idle.sit.unwrap();
        assert!(((50. - start) * 3600. - 10.).abs() < 1e-8);
        assert_eq!(end - start, 10.);
        idle.force_sit(51., 0., 0., false);
        assert!(!idle.sitting && idle.sit.is_none());
        for (hunger, rain, attached) in [(0.21, 0., false), (0., 0.051, false), (0., 0., true)] {
            idle.force_sit(51., 0., 0., false);
            assert!(idle.sitting);
            idle.force_sit(52., hunger, rain, attached);
            assert!(!idle.sitting && idle.sit.is_none());
        }
    }

    #[test]
    fn forced_wander_expires_the_wait_without_overwriting_an_active_route() {
        let mut game = with_hen();
        let mut idle = Idle::ready_to_wander(game.world_age + 4.);
        idle.destination = Some((1, 2));
        game.animals.idle.insert(1, idle);
        game.edit_animal_idle(1, "forceWander");
        let result = game.animals.idle[&1];
        assert_eq!(result.wander_at, Some(game.world_age));
        assert_eq!(result.destination, idle.destination);
    }

    #[test]
    fn immediate_story_wander_skips_only_the_first_wait() {
        let mut game = with_hen();
        let record = game.animals.records[&1].clone();
        let species = game.animals.species["hen"].clone();
        let cycle = |game: &Game, seed| {
            game.idle_cycle(1, &record, &species, Speed(1.0), true, seed)
        };
        assert!(cycle(&game, 4).destination.is_none());
        game.animals.idle.insert(1, Idle::ready_to_wander(game.world_age));
        let mut started = (1..128)
            .map(|seed| cycle(&game, seed))
            .find(|idle| idle.destination.is_some())
            .expect("ready animals can pick a destination immediately");
        assert!(started.wander_at.unwrap() > game.world_age);
        started.destination = None;
        game.animals.idle.insert(1, started);
        assert!(cycle(&game, 4).destination.is_none());
    }

    #[test]
    fn stock_wander_chooses_both_axes_across_all_sixteen_offsets() {
        let mut xs = std::collections::BTreeSet::new();
        let mut ys = xs.clone();
        for n in 0..1024 {
            let time = 2.0 + n as f64 * 0.025;
            let (x, y) = Idle::destination(
                0,
                0,
                &mut Rng::new((0x9e37_79b1 ^ time.to_bits()).rotate_left(11)),
            );
            xs.insert(x);
            ys.insert(y);
        }
        assert_eq!(xs, (-8..8).collect());
        assert_eq!(ys, xs);
    }

    #[test]
    fn stock_wander_samples_scale_in_order() {
        for seed in 0..100 {
            let draw = |speed, rain, fidget| {
                Idle::interval(500.0, Speed(speed), rain, fidget, &mut Rng::new(seed))
            };
            let base = draw(60.0, false, false);
            assert!((500.0..2500.0).contains(&base));
            assert_eq!(draw(576.0, false, false), base * 10.0);
            assert_eq!(draw(576.0, true, true), base * 3.0);
        }
    }

    #[test]
    fn sit_timer_halves_one_hour_of_needs_and_resets_on_hunger_or_rain() {
        let game = with_hen();
        let species = &game.animals.species["hen"];
        let mut hen = game.animals.records[&1].clone();
        let mut idle = Idle::default();
        let mut rng = Rng::new(1);
        idle.check_sit(2.0, 0.0, 0.0, &mut rng);
        let (start, end) = idle.sit.unwrap();
        assert!((5.0..9.0).contains(&start));
        assert!((1.0..2.0).contains(&(end - start)));
        idle.check_sit(start, 0.1, 0.0, &mut rng);
        assert!(!idle.sitting);
        idle.check_sit(start + 0.1, 0.1, 0.0, &mut rng);
        assert!(idle.sitting);
        hen.updated = 2.0;
        hen.hunger = 0.0;
        hen.thirst = 0.0;
        game.hourly_needs(&mut hen, species, true, Speed(1.0), 3.0, idle.sitting);
        assert_eq!((hen.hunger, hen.thirst), (0.00025, 0.0005));
        for (hunger, rain) in [(0.21, 0.0), (0.1, 0.06)] {
            let mut reset = idle;
            reset.check_sit(start + 0.2, hunger, rain, &mut rng);
            assert!(!reset.sitting && reset.sit.is_none());
        }
        idle.check_sit(end + 0.01, 0.1, 0.0, &mut rng);
        assert!(!idle.sitting && idle.sit.is_none());
    }
}
