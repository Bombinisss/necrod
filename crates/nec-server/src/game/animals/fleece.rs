//! ISShearAnimal.serverStart schedules one IsoAnimal.shearAnimal per period.
use super::{ContainerId, Game, ItemEdit, ItemRecord, ItemRef, PacketType, Place, Record, Target};

impl Game {
    fn shears(
        &mut self,
        actor: i16,
        tool: &ItemRef,
    ) -> Result<(ItemRecord, u32, bool), &'static str> {
        let item = self
            .own_inventory_item(actor, &tool.0, tool.1)
            .ok_or("missing shears")?;
        let info = self
            .inventory
            .catalog()
            .info(item.registry_id())
            .ok_or("unknown tool")?;
        let electric = info.script.kind == "drainable";
        if !info.script.tags.iter().any(|tag| tag == "base:shear")
            || item.condition().unwrap_or(info.script.condition_max) == 0
            || (electric && uses(&item) <= 0)
        {
            return Err("unusable shears");
        }
        Ok((item, info.script.condition_lower_standard, electric))
    }

    pub(super) fn shear_period(
        &mut self,
        actor: i16,
        id: i16,
        tool: &ItemRef,
    ) -> Result<u64, &'static str> {
        let a = self.animals.records.get(&id).ok_or("unknown animal")?;
        if a.health <= 0.0
            || a.place != Place::Ground
            || a.wool < 1.0
            || a.age_days(self.world_age) < 200
            || !self
                .animals
                .species
                .get(&a.kind)
                .is_some_and(|s| s.wool > 0.0)
            || !self.near_site(actor, a.at(), 3.0)
        {
            return Err("no accessible fleece");
        }
        let (_, _, electric) = self.shears(actor, tool)?;
        let xp = self
            .bodies
            .get(&actor)
            .ok_or("missing caretaker")?
            .condition
            .husbandry_xp;
        let skill = u64::from(nec_proto::health::perk_level(xp, false));
        Ok(((if electric { 60 } else { 100 }) - skill * 2) * 20)
    }

    pub(super) fn shear_once(
        &mut self,
        actor: i16,
        id: i16,
        mut animal: Record,
        tool: &ItemRef,
    ) -> Result<(), &'static str> {
        self.shear_period(actor, id, tool)?;
        let (mut item, chance, electric) = self.shears(actor, tool)?;
        let wear = chance > 0 && self.craft_wear_rng.below(chance) == 0;
        let mut edits = Vec::new();
        if wear {
            let max = self
                .inventory
                .catalog()
                .info(item.registry_id())
                .unwrap()
                .script
                .condition_max;
            item.set_condition(item.condition().unwrap_or(max) - 1)
                .ok_or("cannot wear shears")?;
        }
        if electric {
            item = item
                .with_uses(uses(&item) - 1)
                .ok_or("cannot drain shears")?;
        }
        if wear || electric {
            edits.push(ItemEdit {
                container: tool.0.clone(),
                remove: Some(tool.1),
                insert: Some(item),
            });
        }
        let at = animal.at();
        let floor = ContainerId::Floor {
            x: at.0,
            y: at.1,
            z: at.2 as i8,
            squares: Vec::new(),
        };
        let base = self
            .inventory
            .ground_objects(at.0, at.1, at.2)
            .ok_or("missing floor")?;
        let index = base
            + self
                .inventory
                .items_in(&floor)
                .map_err(|_| "missing floor items")?
                .len();
        // All three installed sheep breeds use this item.
        let reg = self
            .inventory
            .catalog()
            .lookup("Base.WoolRaw")
            .ok_or("missing raw wool")?;
        let uid = self.inventory.allocate_container_id();
        let wool = self
            .inventory
            .build_item(reg, uid)
            .ok_or("cannot create wool")?;
        edits.push(ItemEdit {
            container: floor,
            remove: None,
            insert: Some(wool.clone()),
        });
        animal.wool -= 1.0;
        let mut body = self
            .bodies
            .get(&actor)
            .cloned()
            .ok_or("missing caretaker")?;
        let gain = 2 + self.craft_wear_rng.below(3);
        self.award_xp(actor, &mut body.condition, "Husbandry", gain as f32);
        let profile = self.profile_write(actor, &body).ok_or("missing profile")?;
        let flight = self
            .shear_breaks(actor, id, &animal, body.condition.husbandry_xp)
            .then(|| self.stage_escape(&mut animal));
        self.commit_animal(id, animal, &edits, vec![profile])?;
        if let Some(flight) = flight {
            self.start_escape(id, flight);
        }
        edits.pop();
        self.publish_item_edits(actor, edits);
        let xp = body.condition.player_xp(actor);
        self.bodies.insert(actor, body);
        self.push(Target::Player(actor), PacketType::PlayerXp, xp);
        let add =
            super::super::ground_add_packet(self.inventory.world_hours(), at.0, at.1, at.2, index as i32, (0.5, 0.5, 0.0), wool);
        self.announce_m8_square(at, PacketType::AddItemToMap, add);
        self.publish_animal(id, true);
        Ok(())
    }
}
fn uses(item: &ItemRecord) -> i32 {
    item.base_fields().and_then(|b| b.uses).unwrap_or(1)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::game::animals::{AnimalRules, Job, Operation};
    use nec_game::fixtures::store_with_failure_injection;
    #[test]
    fn shear_steps_use_tool_charge_and_commit_floor_xp_and_fleece_together() {
        let media = nec_game::find_media_dir().unwrap();
        let data = nec_game::GameData::load(&media, "Muldraugh, KY").unwrap();
        let (store, fail) = store_with_failure_injection(Box::new(nec_persist::MemoryStore::new()));
        let mut game = Game::new(data.inventory(store, 81));
        game.set_world(data.world.clone());
        game.load_topology(Some(&media)).unwrap();
        game.load_animals(Some(&media), "", AnimalRules::default())
            .unwrap();
        let at = (10641, 9463, 0);
        let mut a = Record::newborn(1, "ewe".to_owned(), at, 0.0);
        a.initial_age_days = 220;
        a.wool = 2.25;
        game.commit_animal(1, a, &[], vec![]).unwrap();
        let mut jobs = vec![];
        for (actor, kind, period) in [
            (1, "Base.SheepShears", 2000),
            (2, "Base.SheepElectricShears", 1200),
        ] {
            game.prepare_character(
                actor,
                if actor == 1 { "one" } else { "two" },
                0,
                &[],
                &[],
                &[],
            )
            .unwrap();
            game.positions.insert(actor, (10640.5, 9463.5, 0.0));
            let bag = ContainerId::PlayerInventory { player: actor };
            let reg = game.inventory.catalog().lookup(kind).unwrap();
            assert_eq!(
                game.inventory
                    .catalog()
                    .info(reg)
                    .unwrap()
                    .script
                    .condition_lower_standard,
                if actor == 1 { 25 } else { 40 }
            );
            let uid = game.inventory.allocate_container_id();
            let mut item = game.inventory.build_item(reg, uid).unwrap();
            if actor == 2 {
                item = item.with_uses(1).unwrap();
            }
            game.inventory.insert_item(&bag, item).unwrap();
            let tool = ItemRef(bag, uid);
            assert_eq!(game.shear_period(actor, 1, &tool).unwrap(), period);
            game.bodies.get_mut(&actor).unwrap().condition.husbandry_xp =
                nec_proto::health::xp_for_perk_level(5, false);
            assert_eq!(game.shear_period(actor, 1, &tool).unwrap(), period - 200);
            game.bodies.get_mut(&actor).unwrap().condition.husbandry_xp = 0.0;
            jobs.push(Job {
                id: 1,
                target: Some(("ewe".into(), Place::Ground)),
                operation: Operation::Shear(tool, period),
                duration: -1,
            });
        }
        let floor = ContainerId::Floor {
            x: at.0,
            y: at.1,
            z: 0,
            squares: vec![],
        };
        let count = game.inventory.items_in(&floor).unwrap().len();
        let before = game.bodies[&2].condition.clone();
        fail();
        assert!(game.advance_animal_action(2, &mut jobs[1]).is_err());
        assert_eq!(game.animals.records[&1].wool, 2.25);
        assert_eq!(game.inventory.items_in(&floor).unwrap().len(), count);
        assert_eq!(game.bodies[&2].condition, before);
        assert!(!game.advance_animal_action(2, &mut jobs[1]).unwrap());
        assert_eq!(game.animals.records[&1].wool, 1.25);
        assert!(game.bodies[&2].condition.husbandry_xp > 0.0);
        assert!(game.advance_animal_action(2, &mut jobs[1]).is_err());
        assert!(!game.advance_animal_action(1, &mut jobs[0]).unwrap());
        assert!(game.advance_animal_action(1, &mut jobs[0]).is_err());
        assert_eq!(game.animals.records[&1].wool, 0.25);
        assert_eq!(game.inventory.items_in(&floor).unwrap().len(), count + 2);
    }
}
