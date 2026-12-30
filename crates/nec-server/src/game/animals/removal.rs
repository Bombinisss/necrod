use super::{Game, Place, Record, StoreWrite};
use nec_proto::{animal, lifecycle::DeadBody};
use std::collections::BTreeSet;

fn retired(record: &Record) -> Record {
    // Keep the original spawn consumed when the ranch is loaded again.
    let mut dead = record.clone();
    dead.place = Place::Dead;
    dead.health = 0.0;
    dead.hutch_slot = None;
    dead.tied = None;
    dead.mother = None;
    dead
}

impl Game {
    pub(super) fn remove_editor_animal(&mut self, id: i16) {
        let Some(record) = self.animals.records.get(&id) else { return };
        let Ok(write) = retired(record).write() else { return };
        if self.inventory.store_mut().commit(&[write]).is_ok() {
            self.finish_removed_animals(&[id]);
        }
    }

    pub(in crate::game) fn stage_removed_trailer_animals(
        &self,
        trailers: &BTreeSet<i32>,
        writes: &mut Vec<StoreWrite>,
    ) -> Result<Vec<i16>, &'static str> {
        let mut ids = Vec::new();
        for (&id, record) in &self.animals.records {
            if matches!(record.place, Place::Trailer(key) if trailers.contains(&key)) {
                writes.push(retired(record).write()?);
                ids.push(id);
            }
        }
        Ok(ids)
    }

    pub(in crate::game) fn finish_removed_animals(&mut self, ids: &[i16]) {
        for &id in ids {
            let record = self.animals.records.get_mut(&id).unwrap();
            *record = retired(record);
            self.animals.leads.remove(&id);
            self.animals.idle.remove(&id);
            self.animals.pursuing.remove(&id);
            self.animals.player_cooldown.remove(&id);
        }
        let mut updates = Vec::new();
        for (&actor, known) in &mut self.animals.known {
            let lost: Vec<_> = ids.iter().copied().filter(|id| known.remove(id)).collect();
            for batch in lost.chunks(100) {
                updates.push((actor, animal::update_deleted(batch)));
            }
        }
        for (actor, payload) in updates {
            self.push_ordered_animal_update(actor, payload);
        }
        self.animals.next_relevance = 0;
    }

    pub(in crate::game) fn remove_active_animals(
        &mut self,
        centers: &[(f32, f32, f32)],
    ) -> Result<(), &'static str> {
        if centers.is_empty() {
            return Ok(());
        }
        // AnimalInstanceManager first clears registered instances across all
        // connections, then scans an inclusive local square on floors 0..63.
        let local = |x: i32, y: i32, z: i32| {
            (0..64).contains(&z)
                && centers
                    .iter()
                    .any(|&(px, py, _)| x.abs_diff(px as i32) <= 64 && y.abs_diff(py as i32) <= 64)
        };
        let mut ids = Vec::new();
        let mut writes = Vec::new();
        for (&id, record) in &self.animals.records {
            let registered = self.animals.known.values().any(|known| known.contains(&id));
            let (x, y, z) = record.at();
            let remove = match record.place {
                Place::Ground => registered || (local(x, y, z) && self.server_cell_loaded(x, y)),
                Place::Hutch(_) | Place::Trailer(_) => registered,
                _ => false,
            };
            if remove {
                ids.push(id);
                writes.push(retired(record).write()?);
            }
        }
        if !ids.is_empty() {
            self.inventory
                .store_mut()
                .commit(&writes)
                .map_err(|_| "Animal removal save failed")?;
            self.finish_removed_animals(&ids);
        }
        for (square, bytes) in self.loaded_corpses() {
            if !local(square.x, square.y, square.z)
                || !matches!(DeadBody::saved_human(&bytes), Ok(None))
            {
                continue;
            }
            let (id, kind) = DeadBody::saved_id(&bytes).map_err(|_| "Invalid animal corpse")?;
            self.retire_ground_carcass(square, id)?;
            self.publish_retired_body(square, id, kind, 0);
        }
        Ok(())
    }
}
