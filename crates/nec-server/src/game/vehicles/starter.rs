use super::{
    installed_item, vehicle, Game, ENGINE_NO_POWER, ENGINE_RETRY, ENGINE_STARTING,
    ENGINE_STARTING_SUCCESS, STARTER_FAILURE_MS,
};
use nec_game::loot::Rng;

#[derive(Clone, Copy, Debug)]
pub(super) struct Pending {
    pub(super) state: u8,
    pub(super) until: i64,
}

impl Pending {
    pub(super) fn begin(now: i64) -> Self {
        // Resolve on a later vehicle update, keeping Starting observable.
        Self {
            state: ENGINE_STARTING,
            until: now + 100,
        }
    }
}

// VehicleEngine.updateStarting. The battery debit belongs to tryStartEngine
// and is not repeated by automatic retries.
fn attempt(
    quality: u8,
    easy: bool,
    temp: f32,
    powered: bool,
    fuel: bool,
    rng: &mut Rng,
) -> Result<u8, u8> {
    if !powered {
        return Err(ENGINE_NO_POWER);
    }
    if !fuel || quality == 0 {
        return Err(1);
    }
    if !easy && quality < 100 {
        let cold = if quality < 65 && temp <= 2. {
            ((2. - temp) * 2.).min(30.) as u32
        } else {
            0
        };
        if rng.below(u32::from(quality) + 50 - cold) <= 30 {
            return Err(2);
        }
    }
    Ok(if rng.below(u32::from(quality)) == 0 {
        ENGINE_RETRY
    } else {
        ENGINE_STARTING_SUCCESS
    })
}

impl Game {
    pub(super) fn advance_starters(&mut self, now: i64) {
        let due: Vec<_> = self
            .vehicles
            .live
            .iter()
            .filter_map(|(&id, car)| car.starter.filter(|s| now > s.until).map(|s| (id, s.state)))
            .collect();
        if due.is_empty() {
            return;
        }
        let mut rng = Rng::new(now as u64 ^ self.zombie_seed);
        let temp = self.air_temperature();
        for (id, state) in due {
            let car = self.vehicles.live.get_mut(&id).unwrap();
            let mut mask = vehicle::ENGINE;
            let working = car
                .saved
                .parts
                .get("Engine")
                .is_some_and(|p| p.condition > 0)
                && car.saved.parts.get("GasTank").is_some_and(|p| {
                    p.condition > 0 && p.item.is_some() && p.fuel.is_some_and(|v| v > 0.)
                });
            match state {
                ENGINE_RETRY => car.starter = Some(Pending::begin(now)),
                ENGINE_STARTING_SUCCESS if working => {
                    car.engine = true;
                    car.starter = None;
                    if car.driver().is_some() && !car.driver_control {
                        car.driver_control = true;
                        car.lease = None;
                        mask |= vehicle::AUTHORIZATION;
                    }
                }
                _ => {
                    let powered = car
                        .saved
                        .parts
                        .get("Battery")
                        .and_then(installed_item)
                        .is_some_and(|item| {
                            let delta = self
                                .inventory
                                .catalog()
                                .info(item.registry_id())
                                .and_then(|i| i.script.use_delta)
                                .unwrap_or(0.00001);
                            item.base_fields()
                                .is_some_and(|b| b.uses.unwrap_or(1) as f32 * delta >= 0.1)
                        });
                    match attempt(
                        car.saved.engine_quality,
                        self.vehicles.rules.easy,
                        temp,
                        powered,
                        working,
                        &mut rng,
                    ) {
                        Ok(state) => {
                            car.starter = Some(Pending {
                                state,
                                until: now + if state == ENGINE_RETRY { 2000 } else { 1500 },
                            })
                        }
                        Err(reason) => {
                            car.starter = None;
                            car.failure_reason = reason;
                            car.starter_failure_until = Some(now + STARTER_FAILURE_MS);
                        }
                    }
                }
            }
            self.broadcast_vehicle_delta(id, mask, now, None);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn starter_failure_reasons_and_quality_draws() {
        let mut rng = Rng::new(33);
        assert_eq!(attempt(100, true, 20., false, true, &mut rng), Err(3));
        assert_eq!(attempt(100, true, 20., true, false, &mut rng), Err(1));
        assert_eq!(
            attempt(1, true, 20., true, true, &mut rng),
            Ok(ENGINE_RETRY)
        );
        for (temp, expected) in [(12., 3100), (-18., 4429)] {
            let fail = (0..10000)
                .filter(|_| attempt(50, false, temp, true, true, &mut rng) == Err(2))
                .count();
            assert!(fail.abs_diff(expected) < 200);
        }
    }
}
