use super::{ContainerId, Game, ItemEdit, PacketType, Target};
use nec_proto::{animal::AnimalGene, item::ItemRecord};

impl Game {
    // Food.checkEggHatch processes one step on an observed hour change.
    // Scan each streamed trailer once even with several clients in the area.
    pub(in crate::game::animals) fn tick_trailer_eggs(&mut self) {
        for (container, actors) in self.visible_egg_containers() {
            let ContainerId::Vehicle { vehicle, part, .. } = container else {
                continue;
            };
            let Some(contents) = self.inventory.vehicle_contents(vehicle, part as usize) else {
                continue;
            };
            for item in contents.items {
                if let Err(why) = self.incubate_trailer_egg(&container, &actors, item) {
                    eprintln!("trailer {vehicle} incubation: {why}");
                }
            }
        }
    }

    fn incubate_trailer_egg(
        &mut self,
        container: &ContainerId,
        actors: &[i16],
        item: ItemRecord,
    ) -> Result<(), &'static str> {
        let Some(mut food) = self.fertile_egg(&item) else {
            return Ok(());
        };
        let f = food.fertilized.as_mut().ok_or("missing fertility")?;
        f.fertilized_time = f.fertilized_time.saturating_add(1);
        let mut edit = ItemEdit {
            container: container.clone(),
            remove: Some(item.id()),
            insert: None,
        };
        if f.fertilized_time >= f.time_to_hatch {
            // A non-floor container takes the inventory branch before inCar.
            let ContainerId::Vehicle { x, y, z, .. } = *container else {
                return Err("not a vehicle");
            };
            let id = self
                .animals
                .next
                .checked_add(1)
                .ok_or("no available animal ID")?;
            let species = self
                .animals
                .species
                .get(&f.animal_hatch)
                .cloned()
                .ok_or("missing species")?;
            let mut child =
                self.newborn_animal(id, f.animal_hatch.clone(), (x, y, z.into()), self.world_age);
            child.breed = Some(f.animal_hatch_breed.clone());
            child.genome = f.genome.iter().map(AnimalGene::encode).collect();
            child.mother = Some(f.mother_id);
            edit.insert = Some(self.animal_inventory_item(id, &mut child, &species)?);
            self.commit_animal(id, child, std::slice::from_ref(&edit), vec![])?;
            self.publish_trailer_meals(&[edit]);
        } else {
            let updated = item.with_food(&food).ok_or("cannot encode egg")?;
            let catalog = self.inventory.catalog();
            let name = match catalog
                .info(item.registry_id())
                .map(|i| i.full_type.as_str())
            {
                Some("Base.TurkeyEgg") => "Turkey Egg",
                _ => "Egg",
            };
            let payload = crate::game::item_stats::food_item_stats(
                container,
                &updated,
                &food,
                catalog,
                Some(name),
            )
            .ok_or("cannot encode egg update")?;
            edit.insert = Some(updated);
            self.inventory
                .apply_item_edits(&[edit], vec![])
                .map_err(|_| "egg save failed")?;
            for &actor in actors {
                self.push(
                    Target::Player(actor),
                    PacketType::ItemStats,
                    payload.clone(),
                );
            }
        }
        Ok(())
    }
}
