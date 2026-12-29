use super::*;

// A batch spans all elapsed hours. Stock makes one decision after applying
// wear, including when the last hour exhausted the generator.
pub(super) fn roll(condition: u8, mut below: impl FnMut(u32) -> u32) -> (bool, Option<bool>) {
    let odds = match condition {
        0..=20 => 5,
        21..=30 => 10,
        31..=40 => 15,
        _ => return (false, None),
    };
    let backfire = below(odds) == 0;
    let critical = if condition > 20 {
        None
    } else if below(10) == 0 {
        Some(false)
    } else if below(20) == 0 {
        Some(true)
    } else {
        None
    };
    (backfire, critical)
}

#[derive(Default)]
pub(super) struct Hazards {
    sounds: Vec<(At, i32)>,
    fires: std::collections::BTreeMap<At, (bool, i32)>,
}

impl Hazards {
    pub(super) fn apply(
        &mut self,
        seed: u64,
        at: At,
        sprite: i32,
        id: i32,
        generator: &mut Placed,
    ) {
        let mut rng = Rng::new(
            seed ^ 0x68617a6172647331
                ^ (id as u64).rotate_left(32)
                ^ (generator.last_hour as u64).wrapping_mul(0x9e37_79b9_7f4a_7c15),
        );
        let (backfire, critical) = roll(generator.condition, |n| rng.below(n));
        if backfire {
            self.sounds.push((at, sprite));
        }
        let Some(explosion) = critical else { return };
        generator.condition = 0;
        generator.activated = false;
        if explosion {
            for dx in -2..=2 {
                for dy in -2..=2 {
                    for dz in 0..=1 {
                        let square = (at.0 + dx, at.1 + dy, at.2 + dz);
                        self.fires
                            .entry(square)
                            .or_insert((true, 100 + rng.below(100150) as i32))
                            .0 = true;
                    }
                }
            }
        } else {
            self.fires.entry(at).or_insert((false, 1000));
        }
    }

    pub(super) fn commit(
        self,
        game: &mut Game,
        squares: Vec<(At, Vec<Object>)>,
    ) -> Result<(), &'static str> {
        let writes = vec![game.world_age_write()];
        if self.fires.is_empty() {
            game.commit_topologies(squares, &[], writes)?;
        } else {
            game.commit_generator_fires(squares, writes, self.fires)?;
        }
        for (at, sprite) in self.sounds {
            let prefix = game
                .map
                .as_ref()
                .map_or("Generator", |map| map.tiles().generator_sound(sprite));
            game.emit_square_audio(at, &format!("{prefix}Backfire"), 40.0);
            game.inject_world_noise(at, 40, 60, -1, 0, false, false);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn generator_hazard_thresholds_and_short_circuit_order() {
        for (condition, expected) in [
            (0, 5),
            (20, 5),
            (21, 10),
            (30, 10),
            (31, 15),
            (40, 15),
            (41, 0),
            (100, 0),
        ] {
            let mut calls = Vec::new();
            let result = roll(condition, |n| {
                calls.push(n);
                n - 1
            });
            assert_eq!(result, (false, None));
            let bounds = match expected {
                0 => vec![],
                5 => vec![5, 10, 20],
                n => vec![n],
            };
            assert_eq!(calls, bounds);
        }
        let mut calls = Vec::new();
        assert_eq!(
            roll(20, |n| {
                calls.push(n);
                0
            }),
            (true, Some(false))
        );
        assert_eq!(calls, [5, 10]);
        assert_eq!(roll(20, |n| u32::from(n == 10)), (true, Some(true)));
        assert_eq!(roll(21, |_| 0), (true, None));
    }
}
