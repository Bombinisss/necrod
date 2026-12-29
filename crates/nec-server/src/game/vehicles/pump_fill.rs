//! ISTakeFuel fills a held container, independently of vehicle tank refuelling.
use super::{
    write_supply, Argument, ContainerId, Effect, Game, ItemEdit, ObjectRef, PumpSupply, Target,
    TimedRequest, DURATION_UNIT_MS,
};
use crate::game::medical::consumption::fluid_item_update;
use nec_proto::timed_action::arguments;

#[derive(Clone, Debug, PartialEq)]
pub(in crate::game) struct PumpFill {
    object: ObjectRef,
    sprite: i32,
    container: ContainerId,
    item: i32,
    registry: i16,
    start: f32,
    target: f32,
    current: f32,
    started: u64,
    pub(in crate::game) duration: i64,
}

impl Game {
    fn accessible_fuel_pump(
        &mut self,
        actor: i16,
        object: ObjectRef,
    ) -> Result<super::pump::PumpStatus, &'static str> {
        if !self.near_site(actor, (object.x, object.y, object.z.into()), 2.0)
            || !self.house_interaction_allowed(actor, object.x, object.y)
            || self.seated_position(actor).is_some()
        {
            return Err("pump out of reach");
        }
        self.pump_source(object, true)
            .filter(|s| s.powered && s.supply.amount() > 0.0)
            .ok_or("pump empty or unpowered")
    }

    pub(in crate::game) fn prepare_pump_fill(
        &mut self,
        actor: i16,
        request: &TimedRequest,
    ) -> Result<PumpFill, &'static str> {
        let args = arguments(&request.arguments).map_err(|_| "invalid pump arguments")?;
        let (
            Some(Argument::Player(player, 0)),
            Some(Argument::Object(object)),
            Some(Argument::Item(container, item)),
        ) = (
            Argument::named(&args, "character"),
            Argument::named(&args, "fuelStation"),
            Argument::named(&args, "petrolCan"),
        )
        else {
            return Err("missing pump or bottle");
        };
        if !self.wire_player_is(actor, *player)
            || self
                .timed
                .iter()
                .any(|a| a.online_id == actor && matches!(a.effect, Effect::TakeFuel(_)))
        {
            return Err("invalid or busy pump user");
        }
        let mut container = container.clone();
        self.resolve_container_player(actor, &mut container);
        let record = self
            .own_inventory_item(actor, &container, *item)
            .ok_or("missing bottle")?;
        let fluid = self
            .inventory_fluid(&record)
            .ok_or("not a fluid container")?;
        if fluid.ingredients().any(|(name, _)| name != Some("Petrol")) {
            return Err("incompatible fluid");
        }
        let pump = self.accessible_fuel_pump(actor, *object)?;
        let amount = self
            .fill_room(actor, *item, &fluid)
            .min(pump.supply.amount());
        if amount <= 0.0 {
            return Err("no room for fuel");
        }
        Ok(PumpFill {
            object: *object,
            sprite: pump.sprite,
            item: *item,
            registry: record.registry_id(),
            container,
            start: fluid.amount(),
            target: fluid.amount() + amount,
            current: fluid.amount(),
            started: self.now_ms(),
            duration: (amount * 50.0 * DURATION_UNIT_MS as f32).ceil() as i64,
        })
    }

    pub(in crate::game) fn advance_pump_fill(
        &mut self,
        actor: i16,
        job: &mut PumpFill,
        now: u64,
    ) -> Result<Option<u64>, &'static str> {
        let elapsed = now.saturating_sub(job.started);
        let duration = job.duration.max(1) as u64;
        let done = elapsed >= duration;
        // ISTakeFuel.updateUse earns whole units during the action. Its
        // completion remainder is still a withdrawal, never a pump credit.
        let desired = if done {
            job.target
        } else {
            (job.start + (job.target - job.start) * elapsed as f32 / duration as f32 + 0.001)
                .floor()
                .min(job.target)
        };
        let status = self.accessible_fuel_pump(actor, job.object)?;
        let item = self
            .own_inventory_item(actor, &job.container, job.item)
            .ok_or("bottle missing")?;
        let mut fluid = self.inventory_fluid(&item).ok_or("bottle changed")?;
        if status.sprite != job.sprite
            || item.registry_id() != job.registry
            || (fluid.amount() - job.current).abs() > 0.0001
            || fluid.ingredients().any(|(name, _)| name != Some("Petrol"))
        {
            return Err("pump or bottle changed");
        }
        let next = (!done).then(|| (duration - elapsed).min(100));
        if desired <= job.current {
            return Ok(next);
        }
        let amount = (desired - job.current)
            .min(status.supply.amount())
            .min(self.fill_room(actor, job.item, &fluid));
        if amount <= 0.0 {
            return Err("no fuel capacity");
        }
        fluid
            .add_pure("Petrol", amount)
            .ok_or("cannot fill bottle")?;
        let updated = fluid.write_item(&item).ok_or("cannot update bottle")?;
        let script = &self
            .inventory
            .catalog()
            .info(job.registry)
            .ok_or("unknown bottle")?
            .script;
        let (kind, payload) = fluid_item_update(actor, &job.container, &updated, script, &fluid);
        let mut writes = Vec::new();
        let remaining = if let PumpSupply::Finite(before) = status.supply {
            let after = before - amount;
            writes.push(write_supply(
                self.stored_pump_ref(job.object),
                job.sprite,
                after,
            ));
            after
        } else {
            status.supply.amount()
        };
        let edit = ItemEdit {
            container: job.container.clone(),
            remove: Some(job.item),
            insert: Some(updated),
        };
        self.inventory
            .apply_item_edits(&[edit], writes)
            .map_err(|_| "cannot save pump transfer")?;
        self.push(Target::Player(actor), kind, payload);
        self.publish_pump(job.object, remaining);
        job.current = fluid.amount();
        Ok(next)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use nec_proto::services::put_utf;
    use nec_proto::PacketType;
    use std::{path::Path, sync::Arc};

    #[test]
    fn pump_bottle_rechecks_access_and_debits_only_committed_petrol() {
        let mut game = super::super::tests::stock_vehicle_game();
        let media = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
        game.set_world(Arc::new(
            nec_game::WorldMap::open(&media, "Muldraugh, KY").unwrap(),
        ));
        let pump = ObjectRef {
            x: 10654,
            y: 10629,
            z: 0,
            index: 1,
        };
        let at = (10655.5, 10629.5, 0.0);
        game.positions.insert(1, at);
        game.sandbox.pump.empty_chance = 0;
        game.sandbox.pump.minimum = 0.25;
        game.sandbox.pump.maximum = 0.25;
        let supply = game.pump_source(pump, true).unwrap().supply.amount();
        assert!(supply > 2.0);
        let id = game.inventory.allocate_container_id();
        let reg = game
            .inventory
            .catalog()
            .lookup("Base.BottleCrafted")
            .unwrap();
        let bottle = game.inventory.build_item(reg, id).unwrap();
        let bag = ContainerId::PlayerInventory { player: 1 };
        game.inventory.insert_item(&bag, bottle).unwrap();
        game.hands.insert(1, (-1, id));
        let mut args = 3i32.to_be_bytes().to_vec();
        args.push(1);
        put_utf(&mut args, "character");
        args.extend([8, 0, 1, 0, 1]);
        put_utf(&mut args, "fuelStation");
        args.extend([7, 1]);
        args.extend(pump.index.to_be_bytes());
        args.extend(pump.x.to_be_bytes());
        args.extend(pump.y.to_be_bytes());
        args.extend([0, 1]);
        put_utf(&mut args, "petrolCan");
        args.push(6);
        args.extend(bag.encode());
        args.extend(id.to_be_bytes());
        let request = TimedRequest {
            kind: "ISTakeFuel".into(),
            name: String::new(),
            object: Some(pump),
            equip: None,
            wear_item: None,
            lock: None,
            health: None,
            arguments: args,
        };
        let mut job = game.prepare_pump_fill(1, &request).unwrap();
        let end = job.started + job.duration as u64;
        assert!(game
            .advance_pump_fill(1, &mut job, end - 100)
            .unwrap()
            .is_some());
        assert_eq!(job.current, 0.0);
        game.positions.insert(1, (0.0, 0.0, 0.0));
        assert!(game.advance_pump_fill(1, &mut job, end).is_err());
        assert_eq!(
            game.pump_source(pump, false).unwrap().supply.amount(),
            supply
        );
        game.positions.insert(1, at);
        let mut stale = job.clone();
        game.outbox.clear();
        assert_eq!(game.advance_pump_fill(1, &mut job, end).unwrap(), None);
        assert!(game.advance_pump_fill(1, &mut stale, end).is_err());
        assert_eq!(
            game.pump_source(pump, false).unwrap().supply.amount(),
            supply - 1.0
        );
        assert_eq!(game.hands[&1], (-1, id));
        assert!(game
            .outbox
            .iter()
            .any(|m| m.kind == PacketType::SyncItemFields));
        assert!(game.prepare_pump_fill(1, &request).is_err());
    }
}
