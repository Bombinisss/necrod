use super::*;
use nec_game::loot::Rng;

#[derive(Debug, PartialEq, Eq)]
pub(super) enum Outcome {
    Success,
    Failure(u8),
}

fn chances(required: Option<u8>, level: u8) -> u32 {
    let deficit = required.unwrap_or_default().saturating_sub(level);
    if deficit == 0 {
        100
    } else {
        100u32.saturating_sub(20 + 15 * u32::from(deficit))
    }
}

fn outcome(success: u32, install: bool, rng: &mut Rng) -> Outcome {
    if rng.below(100) < success {
        return Outcome::Success;
    }
    // ISUninstallVehiclePart tests ZombRand(failure) < 100. Only an
    // installation has a second chance to avoid losing condition.
    let damage = if !install || rng.below(100) < 100 - success {
        5 + rng.below(5) as u8
    } else {
        0
    };
    Outcome::Failure(damage)
}

pub(super) fn bonus(skill: Option<u8>, rng: &mut Rng) -> u32 {
    let (low, high) = match skill {
        Some(6..) => (6, 14),
        Some(4..) => (6, 10),
        Some(2..) => (4, 8),
        Some(_) if rng.below(3) == 0 => (4, 4),
        Some(_) => (2, 2),
        None => (1, 1),
    };
    low + rng.below(high - low)
}

impl Game {
    // Preflight validates inventory, doors and access. Roll only when the
    // timed action commits, before publishing any inventory or vehicle edits.
    pub(super) fn resolve_service(
        &self,
        actor: i16,
        job: &Job,
        result: &mut VehicleActionResult,
        rng: &mut Rng,
    ) -> Result<Outcome, &'static str> {
        let install = match job.operation {
            Operation::Install(..) => true,
            Operation::Uninstall => false,
            _ => return Ok(Outcome::Success),
        };
        let prior = &self.vehicles.live[&job.id].saved;
        let spec = &self.vehicles.content.scripts[&prior.script].parts
            [job.part.ok_or("missing service part")?];
        let mut body = self.bodies.get(&actor).ok_or("missing mechanic")?.clone();
        let level = nec_proto::health::perk_level(body.condition.mechanics_xp, false);
        // Both timed actions consult the install table for success.
        let chance = chances(spec.install.as_ref().and_then(|r| r.skill), level);
        let roll = outcome(chance, install, rng);
        let original = &prior.parts[&spec.name];
        let part = result
            .saved
            .parts
            .get_mut(&spec.name)
            .ok_or("missing part")?;
        let mut item =
            installed_item(if install { part } else { original }).ok_or("missing service item")?;
        let xp = match roll {
            Outcome::Success => {
                part.installer_skill = if install { level } else { 0 };
                let Some(Key::Meta(profile)) = self.inventory.loaded_player_profile_key(actor)
                else {
                    return Err("missing mechanic profile");
                };
                let key = Key::Meta(format!("m8:mechanics-xp:{profile}"));
                let mut stamps: BTreeMap<String, f64> = match self.inventory.store().get(&key) {
                    Some(bytes) => {
                        serde_json::from_slice(&bytes).map_err(|_| "invalid mechanic stamps")?
                    }
                    None => BTreeMap::new(),
                };
                stamps.retain(|_, t| self.world_age - *t <= 24.);
                let stamp = format!("part:{}:{}:{}", prior.durable, item.id(), install);
                let first = stamps.insert(stamp, self.world_age).is_none();
                result.writes.push(StoreWrite::put(
                    key,
                    serde_json::to_vec(&stamps).map_err(|_| "invalid mechanic stamp time")?,
                ));
                if first {
                    bonus(spec.uninstall.as_ref().and_then(|r| r.skill), rng)
                } else {
                    0
                }
            }
            Outcome::Failure(loss) => {
                // The validated transfer is last, after any consumed supplies.
                let mut transfer = result.edits.pop().ok_or("missing part transfer")?;
                *part = original.clone();
                if install {
                    result.mask = 0;
                    if loss > 0 {
                        let condition = item.condition().unwrap_or(100).saturating_sub(loss);
                        item.set_condition(condition)
                            .ok_or("cannot damage carried part")?;
                        transfer.insert = Some(item);
                        result.edits.push(transfer);
                    }
                } else {
                    part.condition = (part.condition - i32::from(loss)).max(0);
                    item.set_condition(part.condition as u8)
                        .ok_or("cannot damage installed part")?;
                    part.item = Some(item.into_bytes());
                    result.mask = vehicle::PART_CONDITION;
                }
                1
            }
        };
        if xp > 0 {
            self.award_xp(actor, &mut body.condition, "Mechanics", xp as f32);
            result.writes.push(
                self.profile_write(actor, &body)
                    .ok_or("missing mechanic profile")?,
            );
            result.body = Some(body);
        }
        Ok(roll)
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn rates_and_damage_match_vehicle_utils_and_both_completion_paths() {
        assert_eq!(
            (0..=7).map(|d| chances(Some(d), 0)).collect::<Vec<_>>(),
            [100, 65, 50, 35, 20, 5, 0, 0]
        );
        assert_eq!(chances(None, 0), 100);
        assert_eq!(chances(Some(6), 7), 100);
        for install in [true, false] {
            let mut rng = Rng::new(27);
            let mut counts = [0; 3];
            for _ in 0..100_000 {
                match outcome(65, install, &mut rng) {
                    Outcome::Success => counts[0] += 1,
                    Outcome::Failure(0) => counts[1] += 1,
                    Outcome::Failure(5..=9) => counts[2] += 1,
                    _ => panic!("invalid condition loss"),
                }
            }
            let expected = if install {
                [65000, 22750, 12250]
            } else {
                [65000, 0, 35000]
            };
            for (n, want) in counts.into_iter().zip(expected) {
                assert!((n as i32 - want).abs() < 500);
            }
        }
    }

    #[test]
    fn mechanics_requires_current_power_for_no_tool_service_and_rechecks_at_commit() {
        let mut game = super::super::tests::stock_vehicle_game();
        game.setup_m7_options("", None, None).unwrap();
        game.load_services().unwrap();
        game.login_account(1, std::net::Ipv4Addr::LOCALHOST.into(), &nec_proto::Login {
            username: "driver".into(),
            password: crate::game::services::FIXTURE_VERIFIER.into(),
            client_version: "42.23.0".into(),
            auth_type: 1,
        }).unwrap();
        game.mark_services_joined(1);
        let mut arguments = vec![0, 0, 0, 3];
        arguments.extend(b"\x01\0\x09character\x08\0\x01\0");
        arguments.extend(b"\x01\0\x04part\x0b\0\x01\0\x07Battery");
        arguments.extend(b"\x01\0\x08workTime\x02");
        arguments.extend(100f64.to_be_bytes());
        let request = TimedRequest {
            kind: "ISUninstallVehiclePart".into(),
            name: String::new(),
            object: None, equip: None, wear_item: None, lock: None, health: None,
            arguments,
        };
        let mut powers = nec_proto::join::PlayerCheats::default();
        powers.0[10] = true;
        game.restore_self_cheats(1, powers.clone());
        assert!(!game.player_mechanics_cheat(1));
        assert!(game.prepare_vehicle_action(1, &request).is_err());
        game.console_command("setrole driver admin");
        game.restore_self_cheats(1, Default::default());
        assert!(game.has_capability(1, "UseMechanicsCheat"));
        assert!(game.prepare_vehicle_action(1, &request).is_err());
        game.restore_self_cheats(1, powers.clone());
        let action = game.prepare_vehicle_action(1, &request).unwrap();
        assert_eq!(action.duration, 20);
        let battery = installed_item(&game.vehicles.live[&1].saved.parts["Battery"]).unwrap().id();
        game.restore_self_cheats(1, Default::default());
        assert!(game.commit_vehicle_action(1, &action, 1.).is_err());
        game.restore_self_cheats(1, powers.clone());
        game.console_command("setrole driver user");
        assert!(game.commit_vehicle_action(1, &action, 1.).is_err());
        assert_eq!(installed_item(&game.vehicles.live[&1].saved.parts["Battery"]).unwrap().id(), battery);
        game.console_command("setrole driver admin");
        game.restore_self_cheats(1, powers);
        game.commit_vehicle_action(1, &action, 1.).unwrap();
        assert!(game.commit_vehicle_action(1, &action, 1.).is_err());
        let bag = ContainerId::PlayerInventory { player: 1 };
        assert!(game.own_inventory_item(1, &bag, battery).is_some());
    }

    #[test]
    fn service_transfers_same_item_and_limits_repeat_xp_per_direction() {
        let mut game = super::super::tests::stock_vehicle_game();
        let index = game.vehicles.content.scripts["Base.CarNormal"]
            .parts
            .iter()
            .position(|p| p.name == "HeadlightLeft")
            .unwrap();
        let pack = ContainerId::PlayerInventory { player: 1 };
        let tool = game.inventory.catalog().lookup("Base.Screwdriver").unwrap();
        let tool = game.inventory.build_item(tool, 900123).unwrap();
        game.inventory.insert_item(&pack, tool).unwrap();
        let id = installed_item(&game.vehicles.live[&1].saved.parts["HeadlightLeft"])
            .unwrap()
            .id();
        let remove = Job {
            id: 1,
            part: Some(index),
            operation: Operation::Uninstall,
            duration: 1,
        };
        let install = Job {
            id: 1,
            part: Some(index),
            operation: Operation::Install(pack.clone(), id),
            duration: 1,
        };
        for (elapsed, expected) in [(0., 0.5), (1., 0.5), (26., 1.)] {
            game.world_age = elapsed;
            game.commit_vehicle_action(1, &remove, 1.).unwrap();
            assert!(game.own_inventory_item(1, &pack, id).is_some());
            assert!(game.vehicles.live[&1].saved.parts["HeadlightLeft"]
                .item
                .is_none());
            game.commit_vehicle_action(1, &install, 1.).unwrap();
            assert!(game.own_inventory_item(1, &pack, id).is_none());
            assert_eq!(
                installed_item(&game.vehicles.live[&1].saved.parts["HeadlightLeft"])
                    .unwrap()
                    .id(),
                id
            );
            assert_eq!(game.bodies[&1].condition.mechanics_xp, expected);
        }
    }
}
