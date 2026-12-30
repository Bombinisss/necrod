use super::*;
use crate::game::{ground_add_packet, medical::consumption::item_stats};
use nec_game::loot::Rng;

// 42.23 ISRemoveBurntVehicle.checkAddItem. Each line is tried twice per
// round. A second-chance scrap piece grants no XP. The IronBand fallback
// is "IronScrap " in Lua and does not resolve in the stock registry.
const SALVAGE: &[(&str, u32, Option<&str>)] = &[
    ("AluminumScrap", 12, Some("AluminumFragments")),
    ("CopperScrap", 12, None),
    ("ElectricWire", 25, None),
    ("EngineParts", 25, Some("IronScrap")),
    ("IronBand", 25, None),
    ("IronBandSmall", 15, Some("IronScrap")),
    ("IronScrap", 12, Some("IronPiece")),
    ("MetalBar", 15, Some("SteelRodHalf")),
    ("MetalPipe", 15, Some("MetalPipe_Broken")),
    ("NutsBolts", 25, None),
    ("ScrapMetal", 12, None),
    ("Screws", 25, None),
    ("SheetMetal", 25, Some("UnusableMetal")),
    ("SmallSheetMetal", 15, Some("UnusableMetal")),
    ("SteelBar", 25, Some("SteelBarHalf")),
    ("SteelBarHalf", 15, Some("SteelBarQuarter")),
    ("SteelBarQuarter", 12, Some("SteelScrap")),
    ("SteelBlock", 25, Some("SteelScrap")),
    ("SteelChunk", 15, Some("SteelScrap")),
    ("SteelPiece", 12, None),
    ("Wire", 25, None),
];

fn salvage(
    welding: u8,
    mechanics: u8,
    mut roll: impl FnMut(u32) -> u32,
) -> (Vec<&'static str>, u32) {
    let mut drops = Vec::new();
    let mut xp = 5;
    for _ in 0..welding.max(5) {
        for &(part, chance, scrap) in SALVAGE {
            let skill = if part == "EngineParts" {
                welding.min(mechanics)
            } else {
                welding
            };
            for _ in 0..2 {
                if roll(chance - u32::from(skill)) == 0 {
                    drops.push(part);
                    xp += 1;
                } else if roll(chance - u32::from(welding)) == 0 {
                    drops.extend(scrap);
                }
            }
        }
    }
    (drops, xp)
}

impl Game {
    fn wreck_inputs(
        &mut self,
        actor: i16,
        vehicle: i16,
    ) -> Result<(i32, ItemRecord), &'static str> {
        if !self.vehicle_access(actor, vehicle, true) || self.seated_position(actor).is_some() {
            return Err("wreck unavailable");
        }
        let car = &self.vehicles.live[&vehicle];
        let script = &car.saved.script;
        if !(script.contains("Burnt") || script.contains("Smashed"))
            || car.seats.iter().any(|&occupant| occupant >= 0)
        {
            return Err("not an empty wreck");
        }
        let durable = car.saved.durable;
        let hand = self.hands.get(&actor).ok_or("missing torch")?.0;
        let bag = ContainerId::PlayerInventory { player: actor };
        let torch = self
            .own_inventory_item(actor, &bag, hand)
            .ok_or("torch must be equipped")?;
        let catalog = self.inventory.catalog();
        let info = catalog.info(torch.registry_id()).ok_or("unknown torch")?;
        if catalog.lookup("Base.BlowTorch") != Some(torch.registry_id())
            && !info.script.tags.iter().any(|tag| tag == "base:blowtorch")
        {
            return Err("not a blowtorch");
        }
        let left = torch.base_fields().and_then(|f| f.uses).unwrap_or(1);
        if left < 10 {
            return Err("insufficient torch fuel");
        }
        let drained = catalog
            .with_item_uses(&torch, left - 10)
            .ok_or("invalid torch fuel")?;
        Ok((durable, drained))
    }

    pub(super) fn prepare_dismantle(
        &mut self,
        actor: i16,
        args: &nec_proto::timed_action::Arguments,
    ) -> Result<Job, &'static str> {
        let Some(Argument::Vehicle(id)) = Argument::named(args, "vehicle") else {
            return Err("missing wreck");
        };
        let Some(Argument::Player(player, slot)) = Argument::named(args, "character") else {
            return Err("missing mechanic");
        };
        if args.len() != 2
            || *player != actor
            || self.slots.get(&actor).copied() != Some(i16::from(*slot))
        {
            return Err("wrong mechanic");
        }
        let (durable, torch) = self.wreck_inputs(actor, *id)?;
        let skill = self
            .bodies
            .get(&actor)
            .ok_or("missing mechanic")?
            .condition
            .skill_level("MetalWelding");
        let units = if self.player_mechanics_cheat(actor) || self.instant_actions_enabled(actor) {
            10
        } else {
            800 - 20 * i64::from(skill)
        };
        Ok(Job {
            id: *id,
            part: None,
            operation: Operation::Dismantle {
                durable,
                torch: torch.id(),
            },
            duration: units * DURATION_UNIT_MS,
        })
    }

    pub(super) fn dismantle_wreck(
        &mut self,
        actor: i16,
        id: i16,
        durable: i32,
        torch: i32,
    ) -> Result<(), &'static str> {
        let (current, drained) = self.wreck_inputs(actor, id)?;
        if current != durable || drained.id() != torch {
            return Err("wreck or torch changed");
        }
        let [x, y, z] = self.vehicles.live[&id].tile();
        let floor = ContainerId::Floor {
            x,
            y,
            z: z as i8,
            squares: vec![],
        };
        let mut index = self
            .inventory
            .ground_objects(x, y, z)
            .ok_or("wreck square missing")?
            + self
                .inventory
                .items_in(&floor)
                .map_err(|_| "wreck floor unavailable")?
                .len();
        let mut body = self.bodies.get(&actor).ok_or("missing mechanic")?.clone();
        let mut rng = Rng::new(crate::server_nanos() as u64 ^ self.zombie_seed);
        let (drops, xp) = salvage(
            body.condition.skill_level("MetalWelding"),
            body.condition.skill_level("Mechanics"),
            |n| rng.below(n),
        );
        self.award_xp(actor, &mut body.condition, "MetalWelding", xp as f32);
        let profile = self
            .profile_write(actor, &body)
            .ok_or("missing mechanic profile")?;
        let bag = ContainerId::PlayerInventory { player: actor };
        let script = &self
            .inventory
            .catalog()
            .info(drained.registry_id())
            .ok_or("missing torch script")?
            .script;
        let stats = item_stats(&bag, &drained, script);
        let mut edits = vec![ItemEdit {
            container: bag,
            remove: Some(torch),
            insert: Some(drained),
        }];
        let mut offsets = HashMap::new();
        for name in drops {
            let registry = self
                .inventory
                .catalog()
                .lookup(&format!("Base.{name}"))
                .ok_or("missing salvage script")?;
            let item_id = self.inventory.allocate_container_id();
            let item = self
                .inventory
                .build_item(registry, item_id)
                .ok_or("invalid salvage item")?;
            let mut offset = || rng.below(9000) as f32 / 10000.;
            offsets.insert(item_id, (offset(), offset(), 0.));
            edits.push(ItemEdit {
                container: floor.clone(),
                remove: None,
                insert: Some(item),
            });
        }
        let committed = self
            .remove_vehicles_with(
                |target, _| target == id,
                |game, mut writes| {
                    writes.push(profile);
                    game.inventory
                        .commit_item_edits_with_floor_offsets(&edits, writes, &offsets)
                        .map_err(|_| "wreck salvage commit failed")
                },
            )?
            .ok_or("wreck no longer available")?;
        let xp = body.condition.player_xp(actor);
        self.bodies.insert(actor, body);
        self.push(Target::Player(actor), PacketType::ItemStats, stats);
        self.push(Target::Player(actor), PacketType::PlayerXp, xp);
        for edit in committed {
            if edit.container == floor {
                if let Some(item) = edit.insert {
                    let packet = ground_add_packet(
                        self.inventory.world_hours(),
                        x,
                        y,
                        z,
                        index as i32,
                        offsets[&item.id()],
                        item,
                    );
                    self.announce_m8_square((x, y, z), PacketType::AddItemToMap, packet);
                    index += 1;
                }
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use nec_game::fixtures::store_with_failure_injection;

    #[test]
    fn stock_rolls_count_only_primary_drops_and_limit_engine_parts_by_both_skills() {
        let (all, xp) = salvage(0, 0, |_| 0);
        assert_eq!((all.len(), xp), (210, 215));
        assert_eq!(all.iter().filter(|&&name| name == "Wire").count(), 10);
        let mut step = 0;
        let (scraps, xp) = salvage(5, 5, |_| {
            step += 1;
            step % 2
        });
        assert_eq!(step, 420);
        assert_eq!(xp, 5);
        assert_eq!(
            scraps.iter().filter(|&&name| name == "IronScrap").count(),
            20
        );
        assert_eq!(
            scraps.iter().filter(|&&name| name == "SteelScrap").count(),
            30
        );
        let mut bounds = vec![];
        let (all, xp) = salvage(10, 2, |n| {
            bounds.push(n);
            0
        });
        assert_eq!((all.len(), xp), (420, 425));
        assert_eq!(bounds.iter().filter(|&&bound| bound == 23).count(), 20);
        assert_eq!(salvage(10, 10, |_| 1), (Vec::new(), 5));
    }

    #[test]
    fn wreck_removal_binds_tool_and_vehicle_and_retries_without_double_rewards() {
        let (store, fail) = store_with_failure_injection(Box::new(nec_persist::MemoryStore::new()));
        let mut game = super::super::tests::stock_vehicle_game_with_store(store);
        for &(name, _, fallback) in SALVAGE {
            for kind in [Some(name), fallback].into_iter().flatten() {
                let key = format!("Base.{kind}");
                let reg = game
                    .inventory
                    .catalog()
                    .lookup(&key)
                    .unwrap_or_else(|| panic!("missing {key}"));
                assert!(game.inventory.build_item(reg, 90004).is_some(), "{key}");
            }
        }
        let args = vec![
            (
                Argument::Text("character".to_owned()),
                Argument::Player(1, 0),
            ),
            (Argument::Text("vehicle".to_owned()), Argument::Vehicle(1)),
        ];
        let bag = ContainerId::PlayerInventory { player: 1 };
        let floor = ContainerId::Floor {
            x: 11,
            y: 10,
            z: 0,
            squares: vec![],
        };
        let reg = game.inventory.catalog().lookup("Base.BlowTorch").unwrap();
        let item = game.inventory.build_item(reg, 90005).unwrap();
        let tool = game.inventory.catalog().with_item_uses(&item, 10).unwrap();
        game.inventory.insert_item(&bag, tool).unwrap();
        game.hands.insert(1, (90005, -1));
        assert!(game.prepare_dismantle(1, &args).is_err());
        game.vehicles.live.get_mut(&1).unwrap().saved.script = "Base.CarNormalBurnt".into();
        let job = game.prepare_dismantle(1, &args).unwrap();
        assert_eq!(job.duration, 16000);
        let durable = game.vehicles.live[&1].saved.durable;
        game.outbox.clear();
        game.hands.insert(1, (-1, -1));
        assert!(game.finish_vehicle_action(1, job.clone()).is_err());
        game.hands.insert(1, (90005, -1));
        game.vehicles.live.get_mut(&1).unwrap().saved.durable += 1;
        assert!(game.finish_vehicle_action(1, job.clone()).is_err());
        game.vehicles.live.get_mut(&1).unwrap().saved.durable = durable;
        fail();
        assert!(game.finish_vehicle_action(1, job.clone()).is_err());
        assert!(game.outbox.is_empty());
        assert!(game.vehicles.live.contains_key(&1));
        assert_eq!(game.bodies[&1].condition.skill_xp("MetalWelding"), 0.);
        assert!(game.inventory.items_in(&floor).unwrap().is_empty());
        let uses = |game: &mut Game| {
            game.own_inventory_item(1, &bag, 90005)
                .unwrap()
                .base_fields()
                .unwrap()
                .uses
        };
        assert_eq!(uses(&mut game), Some(10));
        game.finish_vehicle_action(1, job.clone()).unwrap();
        assert_eq!(uses(&mut game), Some(0));
        assert!(!game.vehicles.live.contains_key(&1));
        let xp = game.bodies[&1].condition.skill_xp("MetalWelding");
        assert!(xp > 0.);
        let drops = game.inventory.items_in(&floor).unwrap();
        assert!(game.finish_vehicle_action(1, job).is_err());
        assert_eq!(game.inventory.items_in(&floor).unwrap().len(), drops.len());
        assert_eq!(game.bodies[&1].condition.skill_xp("MetalWelding"), xp);
    }
}
