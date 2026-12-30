use super::*;

// Keep pressure on the installed item. Part mod data is derived on both
// full and incremental updates, so a detached tire carries the same air.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Pressure {
    item: i32,
    pub(super) max: f32,
    pub(super) psi: f32,
}

impl PartState {
    pub(super) fn pressure(&self) -> Option<Pressure> {
        let item = installed_item(self)?;
        let fields = item.base_fields()?;
        let max = fields.max_capacity.filter(|&v| v > 0)? as f32;
        let psi = fields.item_capacity.unwrap_or(0.0);
        (0.0..=max + 5.0).contains(&psi).then_some(Pressure {
            item: item.id(),
            max,
            psi,
        })
    }

    pub(super) fn set_pressure(&mut self, psi: f32) -> Option<()> {
        let mut item = installed_item(self)?;
        item.set_item_capacity(psi)?;
        self.item = Some(item.into_bytes());
        Some(())
    }

    pub(super) fn install_tire(&mut self, inventory: &Inventory, psi: f32) -> Option<()> {
        let mut item = installed_item(self)?;
        let max = item
            .base_fields()?
            .max_capacity
            .filter(|&v| v > 0)
            .or_else(|| {
                Some(
                    inventory
                        .catalog()
                        .info(item.registry_id())?
                        .script
                        .max_item_capacity as i32,
                )
            })?;
        if max <= 0 || !psi.is_finite() {
            return None;
        }
        item.set_max_capacity(max)?;
        item.set_item_capacity(psi.clamp(0.0, max as f32))?;
        self.item = Some(item.into_bytes());
        Some(())
    }

    pub(super) fn initialize_tire(&mut self, inventory: &Inventory, repaired: bool, durable: i32) {
        // Old mounted tires lacked both fields. Never refill a saved flat.
        let Some(item) = installed_item(self) else {
            return;
        };
        let Some(fields) = item.base_fields() else {
            return;
        };
        if fields.max_capacity.is_some_and(|v| v > 0) {
            return;
        }
        let Some(info) = inventory.catalog().info(item.registry_id()) else {
            return;
        };
        let max = info.script.max_item_capacity as u32;
        if max == 0 {
            return;
        }
        let psi = fields.item_capacity.unwrap_or_else(|| {
            if repaired {
                return max as f32;
            }
            // Vehicles.Create.Tire uses ZombRand(2 * capacity / 3, capacity).
            // Independent, repeatable draw keeps earlier loot/part rolls intact.
            let seed = (durable as u64) << 32 | u64::from(item.id() as u32);
            let low = 2 * max / 3;
            (low + nec_game::loot::Rng::new(seed).below(max - low)) as f32
        });
        self.install_tire(inventory, psi);
    }
}

#[derive(Clone, Debug, PartialEq)]
pub(super) struct Change {
    start: Pressure,
    pump: Option<(ContainerId, i32)>,
    target: f32,
}

impl Change {
    pub(super) fn new(
        start: Pressure,
        pump: Option<(ContainerId, i32)>,
        requested: Option<f64>,
    ) -> Result<Self, &'static str> {
        let target = if pump.is_some() {
            let target = if (start.psi * 100.0).round() < start.max * 100.0 {
                start.max
            } else {
                start.max + 5.0
            };
            if requested != Some(f64::from(target)) || start.psi >= target {
                return Err("invalid inflation target");
            }
            target
        } else {
            if start.psi <= 0.0 || requested.is_some() {
                return Err("invalid deflation target");
            }
            0.0
        };
        Ok(Self {
            start,
            pump,
            target,
        })
    }

    pub(super) fn units(&self) -> i64 {
        if self.pump.is_some() {
            (self.target - self.start.psi).ceil() as i64 * 100
        } else {
            (self.start.psi * 50.0) as i64
        }
    }

    pub(super) fn apply(
        &self,
        game: &mut Game,
        actor: i16,
        part: &mut PartState,
        progress: f32,
    ) -> Result<(), &'static str> {
        if part.pressure() != Some(self.start) {
            return Err("tire or pressure changed");
        }
        if let Some((container, id)) = &self.pump {
            let pump = game
                .own_inventory_item(actor, container, *id)
                .ok_or("missing tire pump")?;
            if game.inventory.catalog().lookup("Base.TirePump") != Some(pump.registry_id()) {
                return Err("not a tire pump");
            }
        }
        let psi = if progress < 1.0 {
            (self.start.psi + (self.target - self.start.psi) * progress).floor()
        } else {
            self.target
        };
        part.set_pressure(psi).ok_or("invalid tire item")
    }
}

#[cfg(test)]
mod tests {
    use super::super::tests::stock_vehicle_game;
    use super::*;

    const NAME: &str = "TireFrontLeft";

    fn pressure(game: &Game) -> Pressure {
        game.vehicles.live[&1].saved.parts[NAME].pressure().unwrap()
    }

    fn change(game: &Game, pump: Option<i32>, target: Option<f64>) -> Job {
        let part = game.vehicles.content.scripts["Base.CarNormal"]
            .parts
            .iter()
            .position(|p| p.name == NAME);
        let change = Change::new(
            pressure(game),
            pump.map(|id| (ContainerId::PlayerInventory { player: 1 }, id)),
            target,
        )
        .unwrap();
        Job {
            id: 1,
            part,
            duration: change.units() * DURATION_UNIT_MS,
            operation: Operation::Tire(change),
        }
    }

    #[test]
    fn stock_air_is_not_cargo_or_fuel_and_flat_tires_survive_restore() {
        let mut game = stock_vehicle_game();
        let spec = &game.vehicles.content.scripts["Base.CarNormal"]
            .parts
            .iter()
            .find(|p| p.name == NAME)
            .unwrap();
        assert!(spec.air && !spec.gas_tank && spec.container.is_none());
        let start = pressure(&game);
        assert!(
            start.max > 0.0
                && start.psi >= (start.max * 2.0 / 3.0).floor()
                && start.psi < start.max
        );
        let mut legacy = game.vehicles.live[&1].saved.parts[NAME].clone();
        assert_eq!(legacy.fuel, None);
        let mut item = installed_item(&legacy).unwrap();
        item.set_item_capacity(-1.0).unwrap();
        item.set_max_capacity(-1).unwrap();
        legacy.item = Some(item.into_bytes());
        legacy.initialize_tire(&game.inventory, true, 1);
        assert_eq!(legacy.pressure().unwrap().psi, start.max);
        let job = change(&game, None, None);
        assert_eq!(job.duration, start.psi as i64 * 1000);
        game.finish_vehicle_action(1, job).unwrap();
        assert_eq!(pressure(&game).psi, 0.0);
        game.set_vehicle_content(game.vehicles.content.clone(), game.vehicles.rules)
            .unwrap();
        assert_eq!(pressure(&game), Pressure { psi: 0.0, ..start });
        assert!(Change::new(pressure(&game), None, None).is_err());
    }

    #[test]
    fn tire_stop_floors_progress_and_rechecks_tool_identity_pressure_and_reach() {
        let mut game = stock_vehicle_game();
        let bag = ContainerId::PlayerInventory { player: 1 };
        for (id, name) in [(300_100, "Base.TirePump"), (300_101, "Base.Wrench")] {
            let reg = game.inventory.catalog().lookup(name).unwrap();
            let item = game.inventory.build_item(reg, id).unwrap();
            game.inventory.insert_item(&bag, item).unwrap();
        }
        let start = pressure(&game);
        let target = Some(f64::from(start.max));
        let pump = Some((bag.clone(), 300_100));
        for invalid in [
            None,
            Some(f64::NAN),
            Some(-1.0),
            Some(f64::from(start.max + 5.0)),
        ] {
            assert!(Change::new(start, pump.clone(), invalid).is_err());
        }
        for invalid in [300_101, 300_102] {
            assert!(
                game.finish_vehicle_action(1, change(&game, Some(invalid), target))
                    .is_err()
            );
        }
        let fill = change(&game, Some(300_100), target);
        assert_eq!(fill.duration, (start.max - start.psi) as i64 * 2000);
        let at = game.positions.insert(1, (100.0, 100.0, 0.0)).unwrap();
        assert!(game.finish_vehicle_action(1, fill.clone()).is_err());
        game.positions.insert(1, at);
        let empty = change(&game, None, None);
        game.apply_vehicle_action(1, empty, 0.25).unwrap();
        assert_eq!(pressure(&game).psi, (start.psi * 0.75).floor());
        assert!(game.finish_vehicle_action(1, fill).is_err());
        game.finish_vehicle_action(1, change(&game, Some(300_100), target))
            .unwrap();
        let extra = change(&game, Some(300_100), Some(f64::from(start.max + 5.0)));
        assert_eq!(extra.duration, 10_000);
        game.finish_vehicle_action(1, extra).unwrap();
        assert_eq!(pressure(&game).psi, start.max + 5.0);
        assert!(Change::new(pressure(&game), pump, Some(f64::from(start.max + 5.0))).is_err());
        let saved = &game.vehicles.live[&1].saved;
        let script = &game.vehicles.content.scripts[&saved.script];
        let mut parts = Vec::new();
        part_sections(&mut parts, vehicle::PART_DATA, script, saved, None);
        let data = fuel_data(start.max + 5.0);
        assert!(parts.windows(data.len()).any(|row| row == data));
        assert_eq!(game.inventory.items_in(&bag).unwrap().len(), 2);
    }
}
