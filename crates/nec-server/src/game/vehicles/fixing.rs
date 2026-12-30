use super::*;
use nec_game::{loot::Rng, vehicle_content::Fixer};

pub(super) struct Attempt {
    pub method: Fixer,
    pub index: usize,
    pub modifier: f32,
    pub part: String,
}

impl Attempt {
    // FixingManager.getChanceOfFail and getCondRepaired both use the
    // number of prior successful repairs, not the number of attempts.
    fn chances(&self, prior: i16, mut level: impl FnMut(&str) -> u8) -> (i32, f64) {
        let attempts = 1 + i32::from(prior.max(0));
        let mut failure = 3 + 2 * attempts;
        let mut restore = match self.index {
            0 => 50.,
            1 => 20.,
            _ => 10.,
        } / f64::from(attempts);
        for (skill, required) in &self.method.skills {
            let diff = i32::from(level(skill)) - i32::from(*required);
            if diff < 0 {
                failure -= 30 * diff;
                restore += f64::from(15 * diff);
            } else {
                failure -= 5 * diff;
                restore += f64::from((5 * diff).min(25));
            }
        }
        (
            failure.clamp(0, 100),
            (restore * f64::from(self.modifier)).clamp(0., 100.),
        )
    }
}
use nec_game::{body_damage::BodyHealth, inventory::Reject};

#[derive(Clone, Debug, PartialEq)]
pub(in crate::game) struct CarriedRepair {
    id: i32,
    fixing: usize,
    fixer: usize,
    condition: u8,
    prior: i16,
}

struct Plan {
    target: ItemRecord,
    maximum: u8,
    attempt: Attempt,
    costs: Vec<ItemEdit>,
    donors: Vec<ItemRecord>,
    tape: bool,
}

impl Game {
    // FixingManager.fixItem shares the roll between vehicle and inventory repairs.
    fn roll_fix(
        &self,
        actor: i16,
        item: &mut ItemRecord,
        attempt: &Attempt,
        condition: i32,
        maximum: i32,
        rng: &mut Rng,
    ) -> Result<(i32, Option<BodyHealth>), &'static str> {
        let mut body = self
            .bodies
            .get(&actor)
            .ok_or("missing repair profile")?
            .clone();
        let prior = item.repairs().ok_or("missing repair counter")?.max(0);
        let (failure, _) = attempt.chances(prior, |name| body.condition.skill_level(name));
        let (next, trained) = if rng.below(100) < failure as u32 {
            ((condition - 1).max(0), None)
        } else {
            for (name, _) in &attempt.method.skills {
                self.award_xp(actor, &mut body.condition, name, (3 + rng.below(3)) as f32);
            }
            // Stock awards XP before computing the restoration percentage.
            let (_, percent) = attempt.chances(prior, |name| body.condition.skill_level(name));
            let amount = (f64::from(maximum - condition) * percent / 100.).round() as i32;
            *item = item
                .with_repairs(prior.saturating_add(1))
                .ok_or("invalid repair counter")?;
            ((condition + amount.max(1)).min(maximum), Some(body))
        };
        item.set_condition(next as u8)
            .ok_or("cannot encode repair")?;
        Ok((next, trained))
    }

    pub(super) fn resolve_fix(
        &self,
        actor: i16,
        result: &mut VehicleActionResult,
        rng: &mut Rng,
    ) -> Result<bool, &'static str> {
        let Some(attempt) = result.fix.take() else {
            return Ok(false);
        };
        let part = result
            .saved
            .parts
            .get_mut(&attempt.part)
            .ok_or("missing repair part")?;
        let mut item = installed_item(part).ok_or("missing repair item")?;
        let (next, trained) =
            self.roll_fix(actor, &mut item, &attempt, part.condition, 100, rng)?;
        let failed = trained.is_none();
        if let Some(body) = trained {
            result.writes.push(
                self.profile_write(actor, &body)
                    .ok_or("missing repair profile")?,
            );
            result.body = Some(body);
        }
        part.condition = next;
        part.item = Some(item.into_bytes());
        Ok(failed)
    }

    pub(in crate::game) fn prepare_carried_repair(
        &mut self,
        actor: i16,
        req: &TimedRequest,
    ) -> Result<CarriedRepair, &'static str> {
        let args = nec_proto::timed_action::arguments(&req.arguments)
            .map_err(|_| "bad repair arguments")?;
        let arg = |k| Argument::named(&args, k);
        let (
            Some(Argument::Player(player, 0)),
            Some(Argument::Item(ContainerId::PlayerInventory { player: owner }, id)),
        ) = (arg("character"), arg("item"))
        else {
            return Err("repair requires an owned item");
        };
        if !self.wire_player_is(actor, *player) || !self.wire_player_is(actor, *owner) {
            return Err("wrong repair actor");
        }
        let index = |k| match arg(k) {
            Some(Argument::Number(n)) if *n == (*n as u16) as f64 => Ok(*n as usize),
            _ => Err("invalid repair method"),
        };
        let item = self
            .own_inventory_item(actor, &ContainerId::PlayerInventory { player: actor }, *id)
            .ok_or("missing repair target")?;
        let job = CarriedRepair {
            id: *id,
            fixing: index("fixingNum")?,
            fixer: index("fixerNum")?,
            condition: item.condition().ok_or("undamaged item")?,
            prior: item.repairs().ok_or("bad repair count")?,
        };
        self.carried_repair_plan(actor, &job)?;
        Ok(job)
    }

    fn carried_repair_plan(
        &mut self,
        actor: i16,
        job: &CarriedRepair,
    ) -> Result<Plan, &'static str> {
        if self.dead.contains(&actor) || self.pending_player_deaths.contains_key(&actor) {
            return Err("repair actor unavailable");
        }
        let root = ContainerId::PlayerInventory { player: actor };
        let items = self
            .inventory
            .items_in(&root)
            .map_err(|_| "missing repair inventory")?;
        let target = items
            .iter()
            .find(|it| it.id() == job.id)
            .ok_or("missing repair target")?;
        let catalog = self.inventory.catalog();
        let info = catalog
            .info(target.registry_id())
            .ok_or("unknown repair target")?;
        let maximum = info.script.condition_max;
        if job.condition == 0
            || job.condition >= maximum
            || target.condition() != Some(job.condition)
            || target.repairs() != Some(job.prior)
        {
            return Err("repair target changed or ineligible");
        }
        let recipe = self
            .vehicles
            .content
            .repairs
            .get(&info.full_type)
            .and_then(|v| v.get(job.fixing))
            .ok_or("unknown repair")?;
        let method = recipe
            .fixers
            .get(job.fixer)
            .ok_or("unknown repair method")?
            .clone();
        let mut needs = BTreeMap::from([method.material.clone()]);
        if let Some((name, n)) = &recipe.global {
            *needs.entry(name.clone()).or_default() += n;
        }
        let mut costs = vec![];
        let mut donors = vec![];
        let mut tape = false;
        for (name, mut count) in needs {
            let reg = catalog
                .lookup(&name)
                .ok_or("missing repair material type")?;
            let script = &catalog.info(reg).ok_or("unknown repair material")?.script;
            tape |= matches!(name.as_str(), "Base.DuctTape" | "Base.Scotchtape");
            for it in items
                .iter()
                .filter(|it| it.id() != job.id && it.registry_id() == reg)
            {
                let insert = if script.kind == "drainable" {
                    let uses = it
                        .base_fields()
                        .ok_or("bad repair material")?
                        .uses
                        .unwrap_or(1);
                    if uses <= 0 {
                        continue;
                    }
                    let take = uses.min(count);
                    count -= take;
                    if take < uses {
                        Some(
                            catalog
                                .with_item_uses(it, uses - take)
                                .ok_or("bad repair uses")?,
                        )
                    } else {
                        None
                    }
                } else {
                    if script.kind == "weapon" {
                        donors.push(it.clone());
                    }
                    count -= 1;
                    None
                };
                costs.push(ItemEdit {
                    container: root.clone(),
                    remove: Some(it.id()),
                    insert,
                });
                if count == 0 {
                    break;
                }
            }
            if count != 0 {
                return Err("missing repair materials");
            }
        }
        Ok(Plan {
            target: target.clone(),
            maximum,
            attempt: Attempt {
                method,
                index: job.fixer,
                modifier: recipe.modifier,
                part: String::new(),
            },
            costs,
            donors,
            tape,
        })
    }

    // FixingManager.useFixer returns attached items and the donor's remaining contents.
    fn return_donor_contents(
        &mut self,
        actor: i16,
        donor: &ItemRecord,
        edits: &mut Vec<ItemEdit>,
    ) -> Result<(), Reject> {
        let tail = donor.weapon().ok_or(Reject::NotInSource)?;
        let catalog = self.inventory.catalog();
        let script = &catalog
            .info(donor.registry_id())
            .ok_or(Reject::NotInSource)?
            .script;
        let clip = tail.contains_clip && script.weapon.magazine_type.is_some();
        let magazine = catalog.magazine_registry(script);
        let ammo = catalog.ammo_registry(script);
        let chamber = tail.round_chambered && script.weapon.have_chamber.unwrap_or(true);
        let count = donor.current_ammo_count().ok_or(Reject::NotInSource)?;
        if !(0..=script.max_ammo.unwrap_or(0).max(tail.clip_size).min(1024)).contains(&count) {
            return Err(Reject::Unsupported("bad donor count"));
        }
        for part in tail.attachments {
            edits.push(ItemEdit {
                container: ContainerId::PlayerInventory { player: actor },
                remove: None,
                insert: Some(part),
            });
        }
        if clip {
            edits.push(self.new_ammo(actor, magazine.ok_or(Reject::NotInSource)?, count)?);
        }
        let loose = if clip { 0 } else { count };
        for _ in 0..loose + i32::from(chamber) {
            edits.push(self.new_ammo(actor, ammo.ok_or(Reject::NotInSource)?, 0)?);
        }
        Ok(())
    }

    pub(in crate::game) fn finish_carried_repair(
        &mut self,
        actor: i16,
        job: CarriedRepair,
    ) -> Result<(), Reject> {
        let mut plan = self
            .carried_repair_plan(actor, &job)
            .map_err(Reject::Unsupported)?;
        let mut rng = self.craft_wear_rng.clone();
        let (_, trained) = self
            .roll_fix(
                actor,
                &mut plan.target,
                &plan.attempt,
                i32::from(job.condition),
                i32::from(plan.maximum),
                &mut rng,
            )
            .map_err(Reject::Unsupported)?;
        for donor in &plan.donors {
            self.return_donor_contents(actor, donor, &mut plan.costs)?;
        }
        let root = ContainerId::PlayerInventory { player: actor };
        let hands = self.hands_after_edits(actor, &plan.costs);
        let mut records = vec![];
        if trained.is_some() || self.hands.get(&actor).is_some_and(|h| *h != hands) {
            let body = trained
                .as_ref()
                .or_else(|| self.bodies.get(&actor))
                .ok_or(Reject::NotInSource)?;
            records.push(
                self.profile_write_with_hands(actor, body, hands)
                    .ok_or(Reject::Unsupported("missing repair profile"))?,
            );
        }
        plan.costs.push(ItemEdit {
            container: root.clone(),
            remove: Some(job.id),
            insert: Some(plan.target.clone()),
        });
        self.inventory.apply_item_edits(&plan.costs, records)?;
        self.craft_wear_rng = rng;
        plan.costs.pop();
        self.publish_crafted_condition(actor, &root, &plan.target);
        let mut deltas = vec![];
        for edit in plan.costs {
            if let (Some(_), Some(left)) = (edit.remove, &edit.insert) {
                if let Some(bytes) =
                    self.inventory
                        .catalog()
                        .info(left.registry_id())
                        .and_then(|i| {
                            left.base_field_sync(
                                actor,
                                &root,
                                i.script.condition_max,
                                i.script.weight,
                            )
                        })
                {
                    self.push(Target::Player(actor), PacketType::SyncItemFields, bytes);
                    continue;
                }
            }
            deltas.push(edit);
        }
        self.publish_item_edits(actor, deltas);
        self.publish_edited_hands(actor, hands);
        if let Some(body) = trained {
            self.push(
                Target::Player(actor),
                PacketType::PlayerXp,
                body.condition.player_xp(actor),
            );
            self.bodies.insert(actor, body);
        } else {
            self.emit_character_audio(actor, "FixingItemFailed");
        }
        if plan.tape {
            self.emit_character_audio(actor, "FixWithTape");
        }
        self.sync_carry_change(actor);
        Ok(())
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn stock_hood_methods_use_both_skills_and_success_history() {
        let media = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
        let content = VehicleContent::load(&media, "");
        let rules = &content.repairs["Base.EngineDoor1"];
        let method = |i: usize, j: usize| Attempt {
            method: rules[i].fixers[j].clone(),
            index: j,
            modifier: rules[i].modifier,
            part: "EngineDoor".into(),
        };
        let level = |name: &str| u8::from(name == "Mechanics");
        assert_eq!(method(1, 0).chances(0, level), (35, 17.5));
        assert_eq!(method(1, 0).chances(1, level), (37, 5.));
        let (risk, restore) = method(0, 0).chances(0, level);
        assert_eq!(risk, 65);
        assert!((restore - 24.).abs() < 0.001);
        assert_eq!(method(0, 1).chances(0, level), (65, 0.));
        assert_eq!(method(0, 0).chances(0, |_| 10), (0, 100.));
        assert_eq!(method(1, 0).chances(100, |_| 0), (100, 0.));
    }

    #[test]
    fn native_carried_repairs_recheck_items_and_use_success_history() {
        let media = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
        let data = nec_game::GameData::load_default(&media, "Muldraugh, KY").unwrap();
        let (store, fail) = nec_game::fixtures::store_with_failure_injection(Box::new(
            nec_persist::MemoryStore::new(),
        ));
        let mut game = Game::new(data.inventory(store, 42));
        game.vehicles.content = data.vehicles.clone();
        let root = ContainerId::PlayerInventory { player: 0 };
        game.prepare_character(0, "repair", 0, &[], &[], &[])
            .unwrap();
        game.slots.insert(0, 0);
        assert!(game.player_ready(0, (10638.5, 10271.5, 0.)));
        game.bodies
            .get_mut(&0)
            .unwrap()
            .condition
            .set_skill_level("Mechanics", 6);
        // stock46 gloveFast, 122 frame 57.
        let hex = concat!(
            "02010000000b4953466978416374696f6e00000000000401000963686172616374657208000000",
            "0100046974656d0607000031120acc010009666978696e674e756d020000000000000000010008",
            "66697865724e756d020000000000000000",
        );
        let wire: Vec<_> = (0..hex.len())
            .step_by(2)
            .map(|p| u8::from_str_radix(&hex[p..p + 2], 16).unwrap())
            .collect();
        let req = nec_proto::timed_action::NetTimedAction::decode(&wire)
            .unwrap()
            .request
            .unwrap();
        let id = 823265996;
        let mut item = game
            .inventory
            .build_item(data.items.lookup("Base.GloveBox1").unwrap(), id)
            .unwrap();
        item.set_condition(40).unwrap();
        game.inventory.insert_item(&root, item).unwrap();
        assert!(game.prepare_carried_repair(0, &req).is_err());
        let tape = data.items.lookup("Base.DuctTape").unwrap();
        for n in 1..=2 {
            game.inventory
                .insert_item(
                    &root,
                    ItemRecord::fresh_drainable(tape, 100 + n, if n == 1 { 1 } else { 3 }),
                )
                .unwrap();
        }
        let job = game.prepare_carried_repair(0, &req).unwrap();
        assert!(game.prepare_carried_repair(1, &req).is_err());
        for v in [-1., 1.5, 1., f64::INFINITY] {
            let mut bad = req.clone();
            let n = bad.arguments.len();
            bad.arguments[n - 8..].copy_from_slice(&v.to_be_bytes());
            assert!(game.prepare_carried_repair(0, &bad).is_err());
        }
        let xp = |game: &Game| game.bodies[&0].condition.skill_xp("Mechanics");
        let initial = xp(&game);
        let before = game.inventory.items_in(&root).unwrap();
        game.outbox.clear();
        fail();
        assert!(game.finish_carried_repair(0, job.clone()).is_err());
        assert_eq!(before, game.inventory.items_in(&root).unwrap());
        assert_eq!(initial, xp(&game));
        assert!(game.outbox.is_empty());
        game.finish_carried_repair(0, job.clone()).unwrap();
        assert!(game.finish_carried_repair(0, job).is_err());
        assert!(xp(&game) > initial);
        let first = game.own_inventory_item(0, &root, id).unwrap();
        assert_eq!((first.condition(), first.repairs()), (Some(85), Some(1)));
        assert!(game.own_inventory_item(0, &root, 101).is_none());
        assert_eq!(
            game.own_inventory_item(0, &root, 102)
                .unwrap()
                .base_fields()
                .unwrap()
                .uses,
            Some(2)
        );
        let next = game.prepare_carried_repair(0, &req).unwrap();
        game.finish_carried_repair(0, next).unwrap();
        let second = game.own_inventory_item(0, &root, id).unwrap();
        assert_eq!((second.condition(), second.repairs()), (Some(93), Some(2)));
        assert!(game.own_inventory_item(0, &root, 102).is_none());
        assert!(game.prepare_carried_repair(0, &req).is_err());

        // The general fixing file shares the bucket with vehicle methods.
        // One matching item cannot act as its own donor. A failed roll still
        // spends the donor, returns its contents and does not award XP.
        let reg = data.items.lookup("Base.Pistol").unwrap();
        let mut item = game.inventory.build_item(reg, 201).unwrap();
        item.set_condition(3).unwrap();
        game.inventory.insert_item(&root, item).unwrap();
        let job = CarriedRepair {
            id: 201,
            fixing: 0,
            fixer: 0,
            condition: 3,
            prior: 0,
        };
        assert!(game.carried_repair_plan(0, &job).is_err());
        let donor = game.inventory.build_item(reg, 202).unwrap();
        let mut tail = donor.weapon().unwrap();
        tail.contains_clip = true;
        tail.round_chambered = true;
        let attachment = game
            .inventory
            .build_item(data.items.lookup("Base.RedDot").unwrap(), 203)
            .unwrap();
        tail.attachments.push(attachment);
        let donor = donor
            .with_weapon(&tail)
            .unwrap()
            .with_current_ammo_count(4)
            .unwrap();
        game.inventory.insert_item(&root, donor).unwrap();
        game.hands.insert(0, (202, -1));
        game.craft_wear_rng = (1..1000)
            .map(Rng::new)
            .find(|r| r.clone().below(100) < 5)
            .unwrap();
        let skill = game.bodies[&0].condition.skill_xp("Aiming");
        game.finish_carried_repair(0, job).unwrap();
        assert_eq!(game.bodies[&0].condition.skill_xp("Aiming"), skill);
        assert!(game.own_inventory_item(0, &root, 202).is_none());
        assert!(game.own_inventory_item(0, &root, 203).is_some());
        assert_ne!(game.hands[&0].0, 202);
        let result = game.own_inventory_item(0, &root, 201).unwrap();
        assert_eq!((result.condition(), result.repairs()), (Some(2), Some(0)));
        let script = &data.items.info(reg).unwrap().script;
        let items = game.inventory.items_in(&root).unwrap();
        assert_eq!(
            items
                .iter()
                .filter(|i| Some(i.registry_id()) == data.items.ammo_registry(script))
                .count(),
            1
        );
        assert_eq!(
            items
                .iter()
                .find(|i| Some(i.registry_id()) == data.items.magazine_registry(script))
                .unwrap()
                .current_ammo_count(),
            Some(4)
        );
    }
}
