use super::{growth_day, ContainerId, Game, ItemEdit, ItemRecord, PacketType, Record, Species};

impl Game {
    // animal.addBucketMilk grants a full new bucket. It does not milk the
    // selected animal or require the actor to supply a container.
    fn debug_milk_bucket(&mut self, actor: i16, kind: &str) -> Option<()> {
        let reg = self.inventory.catalog().lookup("Base.BucketEmpty")?;
        let id = self.inventory.allocate_container_id();
        let bucket = self.inventory.build_item(reg, id)?;
        let mut fluid = self.inventory_fluid(&bucket)?;
        fluid.add_pure(kind, fluid.capacity())?;
        let edit = ItemEdit {
            container: ContainerId::PlayerInventory { player: actor },
            remove: None,
            insert: Some(fluid.write_item(&bucket)?),
        };
        let committed = self.inventory.commit_item_edits(&[edit], vec![]).ok()?;
        self.publish_item_edits(actor, committed);
        Some(())
    }

    fn debug_ground_egg(
        &mut self,
        dam: &Record,
        species: &Species,
        force: bool,
    ) -> Option<ItemRecord> {
        let layer = species.eggs.as_ref()?;
        if !dam.is_female(species) || self.animals.needs.get(&dam.id).is_some_and(|g| g.no_eggs) {
            return None;
        }
        // Add Egg invokes IsoAnimal.addEgg directly. Force egg now instead
        // runs AnimalData.checkEggs with an expired laying timer.
        if force
            && (dam.is_wild(species)
                || (layer.laying_month > 0
                    && self.animals.rules.tick_seasons
                    && layer.laying_month != self.clock().month as i32 + 1))
        {
            return None;
        }
        let reg = self.inventory.catalog().lookup(&layer.item)?;
        let uid = self.inventory.allocate_container_id();
        let item = self.inventory.build_item(reg, uid)?;
        self.animal_egg(item, dam, 0).ok()
    }

    pub(super) fn editor_yield(
        &mut self,
        actor: i16,
        id: i16,
        mut record: Record,
        verb: &str,
    ) -> Option<()> {
        let species = self.animals.species.get(&record.kind)?.clone();
        if verb == "addBucketMilk" {
            let milk = species
                .breeds
                .get(record.breed(&species))?
                .milk_type
                .as_deref()?;
            return self.debug_milk_bucket(actor, milk);
        }
        let at = record.at();
        let mut writes = vec![];
        let mut edits = vec![];
        let (item, offset) = match verb {
            "dung" => (self.animal_dung_item(&record, &species)?, (0., 0., 0.)),
            "addEgg" | "forceEgg" => {
                let item = self.debug_ground_egg(&record, &species, verb == "forceEgg")?;
                let mut offset = || self.craft_wear_rng.below(5000) as f32 / 10000.;
                (item, (offset(), offset(), 0.))
            }
            _ => return None,
        };
        let (_, index, _) = self.stage_animal_floor_item(at, item, &mut edits)?;
        let update = if verb == "forceEgg" {
            record.egg_day = Some(growth_day(self.world_age, record.born));
            record.eggs = 1;
            Some(self.prepare_animal_change(id, record, &mut writes).ok()?)
        } else {
            None
        };
        let mut saved = self
            .inventory
            .commit_item_edits_with_floor_offset(&edits, writes, offset)
            .ok()?;
        if let Some(update) = update {
            self.install_animal_change(update);
        }
        let item = saved.pop()?.insert?;
        let body = super::super::ground_add_packet(
            self.inventory.world_hours(),
            at.0,
            at.1,
            at.2,
            index as i32,
            offset,
            item,
        );
        self.announce_m8_square(at, PacketType::AddItemToMap, body);
        Some(())
    }
}
