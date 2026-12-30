//! ISHutchUI debug controls, after the common AnimalCheats check.
use super::{animal_chunk_at, growth_day, At, ContainerId, Game, ItemEdit, Place, Record};
use nec_proto::table::Command;

impl Game {
    pub(super) fn return_hutch(&self, record: &Record, species: &super::Species) -> Option<At> {
        if let Some((host, until)) = record.forced_hutch {
            if self.world_age <= until
                && self.hutch_door_open(host)
                && self.hutch_supports_species(host, &record.kind)
                && self.free_hutch_slots(host).next().is_some()
                && super::pens::connected(&self.animals.pens, record.at(), host)
            {
                return Some(host);
            }
        }
        self.night_hutch(record.at(), species)
    }

    pub(super) fn hutch_exit_due(&self, record: &Record, species: &super::Species) -> bool {
        // Expiration requests exit even when the ordinary night period has
        // begun. A closed main door still prevents exit.
        match record.forced_hutch {
            Some((host, until)) if record.place == Place::Hutch(host) => self.world_age > until,
            _ => !self.hutch_roosting(species),
        }
    }

    pub(in crate::game) fn editor_hutch_access(&self, actor: i16, at: At) -> bool {
        self.near_site(actor, at, 6.)
            && self.house_interaction_allowed(actor, at.0, at.1)
            && self
                .animals
                .view
                .get(&actor)
                .is_some_and(|v| v.streamed.contains(&animal_chunk_at(at.0, at.1)))
            && self.hutch_identity(at).is_some()
    }

    pub(super) fn add_editor_resident(
        &mut self,
        actor: i16,
        command: &Command,
        at: At,
        id: i16,
        mut record: Record,
    ) -> Option<()> {
        if !self.editor_hutch_access(actor, at)
            || !self.hutch_supports_species(at, &record.kind)
            || record.breed.is_none()
        {
            return None;
        }
        let slots: Vec<_> = self.free_hutch_slots(at).collect();
        let slot = match command.args.len() {
            6 => {
                let requested = u8::try_from(command.integer("index")?).ok()?;
                if requested >= 20 || !self.hutch_door_open(at) {
                    return None;
                }
                if slots.contains(&requested) {
                    requested
                } else {
                    // Occupied preferences fall back to another free roost.
                    if slots.is_empty() {
                        return None;
                    }
                    slots[self.craft_wear_rng.below(slots.len() as u32) as usize]
                }
            }
            5 => {
                let slot = *slots.first()?;
                if !self.hutch_can_accept(at, &record.kind)
                    || self.animals.species[&record.kind].eggs.is_none()
                {
                    return None;
                }
                record.nesting = Some(self.begin_nesting(at)?);
                slot
            }
            _ => return None,
        };
        record.hutch_slot = Some(slot);
        record.place = Place::Hutch(at);
        self.commit_animal(id, record, &[], vec![]).ok()?;
        self.animals.next_relevance = 0;
        Some(())
    }

    pub(super) fn edit_hutch(&mut self, actor: i16, command: &Command) -> Option<()> {
        if command.verb == "removeEggFromNestBox" {
            let at = (
                command.integer("x")?,
                command.integer("y")?,
                command.integer("z")?,
            );
            if command.args.len() != 4 || !self.editor_hutch_access(actor, at) {
                return None;
            }
            let nest = usize::try_from(command.integer("nestIdx")?).ok()?;
            let host = self.hutch_identity(at)?;
            let mut state = self.hutch_egg_state(at, host).ok()?;
            let eggs = state.eggs.get_mut(nest)?;
            if eggs.is_empty() {
                return None;
            }
            // ClientCommands transfers one random existing egg, without
            // the Husbandry XP of the ordinary timed collection action.
            let item = eggs
                .remove(self.craft_wear_rng.below(eggs.len() as u32) as usize)
                .item()
                .ok()?;
            let edit = ItemEdit {
                container: ContainerId::PlayerInventory { player: actor },
                remove: None,
                insert: Some(item),
            };
            let committed = self
                .inventory
                .commit_item_edits(&[edit], vec![state.write(at).ok()?])
                .ok()?;
            self.publish_hutch_state(at, state);
            self.publish_item_edits(actor, committed);
            return Some(());
        }
        let id = i16::try_from(command.integer("id")?).ok()?;
        let mut record = self.animals.records.get(&id)?.clone();
        if command.verb == "forceHutch" {
            let origin = record.at();
            if command.args.len() != 1
                || record.health <= 0.
                || record.place != Place::Ground
                || record.tied.is_some()
                || self.animals.leads.contains_key(&id)
                || !self.near_site(actor, origin, 24.)
                || !self.house_interaction_allowed(actor, origin.0, origin.1)
                || !self.animals.known.get(&actor)?.contains(&id)
            {
                return None;
            }
            let host =
                self.connected_hutch(origin, self.animals.species.get(&record.kind)?, true)?;
            if !self.house_interaction_allowed(actor, host.0, host.1) {
                return None;
            }
            if !self.hutch_door_open(host) {
                self.hutch_change(actor, host, "door").ok()?;
            }
            self.animals.records.get_mut(&id)?.forced_hutch = Some((host, self.world_age + 2.));
            return Some(());
        }
        let Place::Hutch(at) = record.place else {
            return None;
        };
        if record.nesting.is_some()
            || !self.editor_hutch_access(actor, at)
            || !self.hutch_door_open(at)
            || !self.animals.known.get(&actor)?.contains(&id)
        {
            return None;
        }
        match command.verb.as_str() {
            "removeFromHutch" if command.args.len() == 1 => self.remove_editor_animal(id),
            "kill" if command.args.len() == 5 && record.health > 0. && !record.invincible => {
                let expected = (
                    command.integer("x")?,
                    command.integer("y")?,
                    command.integer("z")?,
                );
                let index = u8::try_from(command.integer("index")?).ok()?;
                if at != expected || index >= 20 || record.hutch_slot != Some(index) {
                    return None;
                }
                // IsoHutch produces its own body on seeing a dead resident.
                // Do not also create a second carcass on the ground.
                record.health = 0.;
                self.commit_animal(id, record, &[], vec![]).ok()?;
                self.publish_animal(id, true);
                self.publish_hutch(at);
            }
            "forceEgg" if command.args.len() == 1 && record.health > 0. => {
                let species = self.animals.species.get(&record.kind)?;
                let layer = species.eggs.as_ref()?;
                if !record.is_female(species)
                    || record.is_wild(species)
                    || self
                        .animals
                        .needs
                        .get(&record.id)
                        .is_some_and(|g| g.no_eggs)
                    || (layer.laying_month > 0
                        && self.animals.rules.tick_seasons
                        && layer.laying_month != self.clock().month as i32 + 1)
                {
                    return None;
                }
                record.egg_day = Some(growth_day(self.world_age, record.born));
                record.eggs = 0;
                record.yield_at = self.world_age + 24.;
                record.nesting = Some(self.begin_nesting(at)?);
                self.commit_animal(id, record, &[], vec![]).ok()?;
                self.publish_animal(id, true);
            }
            _ => return None,
        }
        Some(())
    }
}
