use super::{Game, Job, Operation, Target, vehicle};
use nec_game::inventory::{ItemEdit, Reject};
use nec_proto::{
    fluid::FluidContainer,
    inventory::ContainerId,
    item::ItemRecord,
    timed_action::{Argument, Arguments},
};
use std::collections::HashSet;

const AREAS: [(&str, &[&str]); 4] = [
    ("Front", &["Engine"]),
    ("Rear", &["TruckBed"]),
    ("Left", &["SeatLeft", "SeatFrontLeft"]),
    ("Right", &["SeatRight", "SeatFrontRight"]),
];
const WASH_STEP_MS: u64 = 600;

#[derive(Clone, Debug, PartialEq)]
pub(super) struct Wash {
    side: usize,
    area: String,
}

impl Game {
    pub(super) fn prepare_vehicle_wash(
        &mut self,
        actor: i16,
        args: &Arguments,
    ) -> Result<Job, &'static str> {
        let Some(Argument::Vehicle(id)) = Argument::named(args, "vehicle") else {
            return Err("wash names no vehicle");
        };
        let Some(Argument::Text(side)) = Argument::named(args, "id") else {
            return Err("wash names no vehicle side");
        };
        let Some(Argument::Text(area)) = Argument::named(args, "area") else {
            return Err("wash names no vehicle area");
        };
        let side = AREAS
            .iter()
            .position(|(name, areas)| side == name && areas.contains(&area.as_str()))
            .ok_or("wash side and area do not match")?;
        let wash = Wash {
            side,
            area: area.clone(),
        };
        if self.vehicle_wash_blood(actor, *id, &wash)? == 0 {
            return Err("vehicle area is already clean");
        }
        if self
            .vehicle_wash_water(actor)?
            .iter()
            .map(|(_, _, fluid)| fluid.amount())
            .sum::<f32>()
            < 1.0
        {
            return Err("not enough carried water to wash the vehicle");
        }
        if self.timed.iter().any(|action| {
            action.online_id == actor
                && matches!(&action.effect, super::super::Effect::Vehicle(job) if job.vehicle_wash())
        }) {
            return Err("vehicle wash already in progress");
        }
        Ok(Job {
            id: *id,
            part: None,
            operation: Operation::Wash(wash),
            duration: -1,
        })
    }

    fn vehicle_wash_blood(&self, actor: i16, id: i16, wash: &Wash) -> Result<u8, &'static str> {
        if !self.vehicle_access(actor, id, true) {
            return Err("vehicle is out of washing reach");
        }
        let car = &self.vehicles.live[&id];
        let area = self.vehicles.content.scripts[&car.saved.script]
            .areas
            .get(&wash.area)
            .ok_or("vehicle has no such washing area")?;
        if car.seat(actor).is_some()
            || !self
                .positions
                .get(&actor)
                .is_some_and(|&position| car.in_area(position, *area))
        {
            return Err("actor is outside the washing area");
        }
        Ok(car.saved.blood[wash.side])
    }

    fn vehicle_wash_water(
        &mut self,
        actor: i16,
    ) -> Result<Vec<(ContainerId, ItemRecord, FluidContainer)>, &'static str> {
        let mut containers = vec![ContainerId::PlayerInventory { player: actor }];
        let mut seen = HashSet::new();
        let mut water = Vec::new();
        while let Some(container) = containers.pop() {
            let items = self
                .inventory
                .items_in(&container)
                .map_err(|_| "wash inventory unavailable")?;
            for item in &items {
                if let Some(fluid) = self.inventory_fluid(item).filter(|fluid| {
                    fluid.amount() >= 0.1
                        && fluid
                            .ingredients()
                            .any(|(name, _)| matches!(name, Some("Water" | "TaintedWater")))
                }) {
                    water.push((container.clone(), item.clone(), fluid));
                }
            }
            for item in items.iter().rev().filter(|item| item.bag().is_some()) {
                if seen.insert(item.id()) {
                    containers.push(ContainerId::InventoryContainer {
                        player: actor,
                        world_item_id: item.id(),
                    });
                }
            }
        }
        Ok(water)
    }

    pub(in crate::game) fn advance_vehicle_wash(
        &mut self,
        actor: i16,
        job: &Job,
    ) -> Result<Option<u64>, Reject> {
        let Operation::Wash(wash) = &job.operation else {
            return Err(Reject::Unsupported("not a vehicle wash"));
        };
        let current = self
            .vehicle_wash_blood(actor, job.id, wash)
            .map_err(Reject::Unsupported)?;
        if current == 0 {
            return Ok(None);
        }
        let water = self
            .vehicle_wash_water(actor)
            .map_err(Reject::Unsupported)?;
        let available = water
            .iter()
            .map(|(_, _, fluid)| fluid.amount())
            .sum::<f32>();
        if available < 1.0 {
            return Ok(None);
        }
        // ISWashVehicle.complete spends the remaining water for this side
        // together on the finite (instant) path. Normal washes still step.
        let instant = job.duration >= 0 && self.instant_actions_enabled(actor);
        let spend = if instant {
            available.min(f32::from(current.div_ceil(5)))
        } else {
            1.0
        };
        let mut remaining = spend;
        let mut edits = Vec::new();
        let mut updates = Vec::new();
        for (container, item, mut fluid) in water {
            let used = remaining.min(fluid.amount());
            fluid
                .consume(used)
                .ok_or(Reject::Unsupported("could not spend wash water"))?;
            let edited = fluid
                .write_item(&item)
                .ok_or(Reject::Unsupported("could not update wash water"))?;
            let script = &self
                .inventory
                .catalog()
                .info(item.registry_id())
                .ok_or(Reject::Unsupported("unknown wash water vessel"))?
                .script;
            updates.push(super::super::medical::consumption::fluid_item_update(
                actor, &container, &edited, script, &fluid,
            ));
            edits.push(ItemEdit {
                container,
                remove: Some(item.id()),
                insert: Some(edited),
            });
            remaining -= used;
            if remaining <= 0.0 {
                break;
            }
        }
        let next = (f32::from(current) - 5.0 * spend).max(0.0) as u8;
        let mut saved = self.vehicles.live[&job.id].saved.clone();
        saved.blood[wash.side] = next;
        let write = saved
            .write()
            .map_err(|error| Reject::Storage(error.to_string()))?;
        self.inventory.apply_item_edits(&edits, vec![write])?;
        self.vehicles
            .live
            .get_mut(&job.id)
            .expect("validated vehicle")
            .saved = saved;
        for (packet, payload) in updates {
            self.push(Target::Player(actor), packet, payload);
        }
        self.sync_carry_change(actor);
        self.broadcast_vehicle_delta(
            job.id,
            vehicle::PROPERTIES,
            crate::server_nanos() / 1_000_000,
            None,
        );
        Ok((!instant && next > 0 && available - spend >= 1.0).then_some(WASH_STEP_MS))
    }
}
