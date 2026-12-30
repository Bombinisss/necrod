use super::{Game, Key, PacketType, StoreWrite, Target, RECORD_PREFIX};
use std::collections::BTreeSet;

pub(super) const REMOVED: &str = "m8:removed-vehicle:";

impl Game {
    pub(in crate::game) fn remove_local_vehicles(
        &mut self,
        centers: &[(f32, f32, f32)],
        range: f32,
    ) -> Result<(), &'static str> {
        self.remove_matching_vehicles(|_, [x, y, z]| {
            centers.iter().any(|&(px, py, pz)| {
                (x - px).abs() < range && (y - py).abs() < range && (z - pz).abs() < range
            })
        })
    }

    pub(super) fn remove_matching_vehicles(
        &mut self,
        matches: impl Fn(i16, [f32; 3]) -> bool,
    ) -> Result<(), &'static str> {
        self.remove_vehicles_with(matches, |game, writes| {
            game.inventory.store_mut().commit(&writes)
                .map_err(|_| "Vehicle removal save failed")
        }).map(drop)
    }

    /// A caller awarding salvage must commit it together with the tombstone.
    /// No match (including an occupied target) never invokes the callback.
    pub(super) fn remove_vehicles_with<T>(
        &mut self,
        matches: impl Fn(i16, [f32; 3]) -> bool,
        commit: impl FnOnce(&mut Game, Vec<StoreWrite>) -> Result<T, &'static str>,
    ) -> Result<Option<T>, &'static str> {
        let mut removed = BTreeSet::new();
        let mut durable = BTreeSet::new();
        let mut writes = Vec::new();
        for (&id, car) in &self.vehicles.live {
            if car.seats.iter().any(|&occupant| occupant >= 0)
                || !matches(id, car.position())
            {
                continue;
            }
            removed.insert(id);
            let key = car.saved.durable;
            durable.insert(key);
            writes.push(StoreWrite::delete(Key::Meta(format!(
                "{RECORD_PREFIX}{key}"
            ))));
            writes.push(StoreWrite::put(
                Key::Meta(format!("{REMOVED}{key}")),
                car.saved.spawn.as_bytes().to_vec(),
            ));
        }
        if removed.is_empty() {
            return Ok(None);
        }
        for (name, _) in self
            .inventory
            .store()
            .meta_entries("m8:vehicle-container:")
            .map_err(|_| "Vehicle storage unavailable")?
        {
            if name
                .split(':')
                .nth(2)
                .and_then(|s| s.parse::<i32>().ok())
                .is_some_and(|id| durable.contains(&id))
            {
                writes.push(StoreWrite::delete(Key::Meta(name)));
            }
        }
        let mut edges = Vec::new();
        for (&from, car) in &self.vehicles.live {
            let Some(edge) = &car.saved.towing else {
                continue;
            };
            let Some(&to) = self.vehicles.ids.get(&edge.to) else {
                continue;
            };
            if !removed.contains(&from) && !removed.contains(&to) {
                continue;
            }
            if !removed.contains(&from) {
                let mut saved = car.saved.clone();
                saved.towing = None;
                writes.push(saved.write().map_err(|_| "Vehicle detach failed")?);
            }
            edges.push((from, to));
        }
        let animals = self.stage_removed_trailer_animals(&durable, &mut writes)?;
        let result = commit(self, writes)?;
        self.finish_removed_animals(&animals);
        for (from, to) in edges {
            if let Some(car) = self.vehicles.live.get_mut(&from) {
                car.saved.towing = None;
            }
            if let Some(car) = self.vehicles.live.get_mut(&to) {
                car.towed_by = None;
                car.lease = None;
            }
            let mut payload = from.to_be_bytes().to_vec();
            payload.extend(to.to_be_bytes());
            for actor in self.vehicle_targets(from) {
                if self.vehicles.knows(actor, to) {
                    self.push(
                        Target::Player(actor),
                        PacketType::VehicleTowingDetach,
                        payload.clone(),
                    );
                }
            }
        }
        for id in removed {
            for (owner, reply) in self.transactions.vehicle_removed(id) {
                self.push(
                    Target::Player(owner as i16),
                    PacketType::ItemTransaction,
                    reply.encode(),
                );
            }
            self.inventory.unregister_vehicle(id);
            if let Some(car) = self.vehicles.live.remove(&id) {
                self.vehicles.ids.remove(&car.saved.durable);
            }
            for actor in self.vehicle_targets(id) {
                self.vehicles.known.get_mut(&actor).unwrap().remove(&id);
                self.push(
                    Target::Player(actor),
                    PacketType::VehicleRemove,
                    id.to_be_bytes().to_vec(),
                );
            }
        }
        Ok(Some(result))
    }
}
