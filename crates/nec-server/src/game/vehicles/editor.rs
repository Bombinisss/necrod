//! Native ISSpawnVehicleUI, ISVehicleMechanics and vehicle debug editors.
//! Use the server's visible car and parts, never records supplied by the editor.
use super::*;

pub(super) fn handles(verb: &str) -> bool {
    matches!(
        verb,
        "getKey"
            | "remove"
            | "repair"
            | "repairPart"
            | "setPartCondition"
            | "setContainerContentAmount"
            | "setRust"
            | "setAlarmed"
            | "cheatHotwire"
            | "setHSV"
            | "setSkinIndex"
            | "setBloodIntensity"
    )
}

fn number(command: &Command, key: &str) -> Option<f32> {
    let Value::Number(value) = Value::get(&command.args, key)? else {
        return None;
    };
    let value = *value as f32;
    value.is_finite().then_some(value)
}

fn flag(command: &Command, key: &str) -> Option<bool> {
    let Value::Bool(value) = Value::get(&command.args, key)? else {
        return None;
    };
    Some(*value)
}

// BaseVehicle.createVehicleKey uses Color.HSBtoRGB with half the paint saturation.
pub(super) fn key_tint([_, h, s, v]: [f32; 4]) -> [u8; 3] {
    let h = h.fract() * 6.0;
    let s = s * 0.5;
    let p = v * (1.0 - s);
    let q = v * (1.0 - s * h.fract());
    let t = v * (1.0 - s * (1.0 - h.fract()));
    match h as u8 {
        0 => [v, t, p],
        1 => [q, v, p],
        2 => [p, v, t],
        3 => [p, q, v],
        4 => [t, p, v],
        _ => [v, p, q],
    }
    .map(|n| nec_proto::fluid::pack_color_channel((n * 255.0).round() / 255.0))
}

impl Game {
    // BaseVehicle.createVehicleKey / keyNamerVehicle. The server saves
    // the translated model name on the key, never on its enclosing ring.
    pub(super) fn create_vehicle_key(&mut self, saved: &Saved) -> io::Result<ItemRecord> {
        let style = self.vehicle_key_style(saved);
        self.styled_vehicle_key(saved.key_id, Some(&style))
    }

    pub(super) fn key_vehicle_name<'a>(&'a self, saved: &'a Saved) -> &'a str {
        let model = self.vehicles.content.scripts.get(&saved.script)
            .and_then(|s| s.car_model_name.as_deref())
            .unwrap_or_else(|| saved.script.rsplit('.').next().unwrap_or(&saved.script));
        self.key_names.vehicle_name(model).unwrap_or(model)
    }

    pub(super) fn vehicle_key_style(&self, saved: &Saved) -> crate::game::outdoor::CrashKeyStyle {
        let label = self.inventory.catalog().display_name("Base.CarKey").unwrap_or("Vehicle Key");
        let name = self.key_vehicle_name(saved);
        crate::game::outdoor::CrashKeyStyle {
            name: format!("{label} - {name}"),
            tint: key_tint(saved.color()),
        }
    }

    pub(in crate::game) fn styled_vehicle_key(
        &mut self,
        id: i32,
        style: Option<&crate::game::outdoor::CrashKeyStyle>,
    ) -> io::Result<ItemRecord> {
        let key = self.bare_story_key(id)?;
        // Queues written before styles were saved contain only the lock ID.
        let legacy;
        let style = if let Some(style) = style {
            style
        } else {
            let Some(car) = self.vehicles.live.values().find(|car| car.saved.key_id == id) else {
                return Ok(key);
            };
            legacy = self.vehicle_key_style(&car.saved);
            &legacy
        };
        key.with_display_name(&style.name)
            .and_then(|k| k.with_packed_rgb(style.tint))
            .ok_or_else(|| io::Error::other("vehicle key name or color"))
    }

    pub(super) fn edit_vehicle(
        &mut self,
        actor: i16,
        id: i16,
        command: &Command,
        now: i64,
    ) -> Option<()> {
        // Stock omits the check on a few visual setters. Those still edit a
        // shared world entity and must never be granted to ordinary clients.
        if !self.has_capability(actor, "UseMechanicsCheat")
            || self.dead.contains(&actor)
            || !self.vehicles.knows(actor, id)
        {
            return None;
        }
        let car = self.vehicles.live.get(&id)?;
        let content = self.vehicles.content.clone();
        let script = content.scripts.get(&car.saved.script)?;
        let unit = |name| number(command, name).filter(|v| (0.0..=1.0).contains(v));
        let mut saved = car.saved.clone();
        let mut updates = Vec::new();
        let mut common = vehicle::PROPERTIES;
        match command.verb.as_str() {
            "remove" => return self.remove_matching_vehicles(|target, _| target == id).ok(),
            "getKey" => {
                let key = self.create_vehicle_key(&saved).ok()?;
                let edit = ItemEdit {
                    container: ContainerId::PlayerInventory { player: actor },
                    remove: None,
                    insert: Some(key),
                };
                let edits = self.inventory.commit_item_edits(&[edit], vec![]).ok()?;
                self.send_medical_edits(actor, edits);
                return Some(());
            }
            "setRust" => saved.rust_level = Some(unit("rust")?),
            "setHSV" => saved.paint = Some([unit("h")?, unit("s")?, unit("v")?]),
            "setSkinIndex" => {
                let index = command.integer("index")?;
                if index < 0 || index as usize >= script.skins {
                    return None;
                }
                saved.skin = index;
            }
            "setBloodIntensity" => {
                let area = command.text("id")?;
                let index = vehicle::BLOOD_AREAS.iter().position(|&a| a == area)?;
                saved.blood[index] = (unit("intensity")? * 100.0).round() as u8;
            }
            "cheatHotwire" => {
                saved.hotwired = flag(command, "hotwired")?;
                saved.hotwire_broken = flag(command, "broken")?;
            }
            "setAlarmed" => saved.alarms = flag(command, "alarmed")?,
            "repair" | "repairPart" | "setPartCondition" | "setContainerContentAmount" => {
                let all = command.verb == "repair";
                if all {
                    saved.rusty = false;
                    saved.rust_level = None;
                    saved.blood = [0; 4];
                } else {
                    common = 0;
                    let name = command.text("part")?;
                    if !saved.parts.contains_key(name) {
                        return None;
                    }
                }
                for (index, spec) in script.parts.iter().enumerate() {
                    if !all && Some(spec.name.as_str()) != command.text("part") {
                        continue;
                    }
                    let part = saved.parts.get_mut(&spec.name)?;
                    let mask = match command.verb.as_str() {
                        "setContainerContentAmount" if spec.air => {
                            let max = part.pressure()?.max;
                            part.set_pressure(number(command, "amount")?.clamp(0.0, max))?;
                            vehicle::PART_DATA
                        }
                        "setContainerContentAmount" if spec.gas_tank && part.item.is_some() => {
                            let max = tank_capacity(&self.inventory, part);
                            part.set_fuel(number(command, "amount")?.clamp(0.0, max));
                            vehicle::PART_DATA
                        }
                        "setPartCondition" => {
                            let c = number(command, "condition")?.clamp(0.0, 100.0) as i32;
                            set_condition(part, c)?;
                            vehicle::PART_CONDITION
                        }
                        "repair" | "repairPart" => {
                            if spec.name == "Engine" {
                                saved.engine_quality = 100;
                                common |= vehicle::ENGINE;
                            }
                            repair(&mut self.inventory, spec, part)?
                        }
                        _ => return None,
                    };
                    if mask != 0 {
                        updates.push((index, mask))
                    }
                }
            }
            _ => return None,
        }
        if matches!(command.verb.as_str(), "repair" | "repairPart") {
            saved.previous_attraction = None;
        }
        // Commit all parts in one record. Per-part deltas keep large cars
        // bounded and refresh the corresponding storage capacity.
        let write = saved.write().ok()?;
        self.inventory.store_mut().commit(&[write]).ok()?;
        self.vehicles.live.get_mut(&id)?.saved = saved;
        for (index, mask) in updates {
            self.broadcast_vehicle_delta(id, mask, now, Some(index));
        }
        if common != 0 {
            self.broadcast_vehicle_delta(id, common, now, None)
        }
        Some(())
    }
}

fn set_condition(part: &mut PartState, condition: i32) -> Option<()> {
    part.condition = condition;
    if part.item.is_some() {
        let mut item = installed_item(part)?;
        item.set_condition(condition as u8)?;
        part.item = Some(item.into_bytes());
    }
    Some(())
}

fn repair(inventory: &mut Inventory, spec: &Part, part: &mut PartState) -> Option<i16> {
    let mut mask = 0;
    if part.item.is_none() && !spec.items.is_empty() {
        let choices: Vec<_> = spec
            .items
            .iter()
            .filter_map(|s| {
                inventory
                    .catalog()
                    .lookup(s)
                    .or_else(|| inventory.catalog().lookup(&format!("Base.{s}")))
            })
            .collect();
        if !choices.is_empty() {
            use rand_core::{OsRng, RngCore};
            let reg = choices[(OsRng.next_u32() as usize) % choices.len()];
            let id = inventory.allocate_container_id();
            part.item = Some(inventory.build_item(reg, id)?.into_bytes());
            part.installer_skill = 0;
            part.initialize_storage(inventory, spec);
            if spec.air {
                part.install_tire(inventory, 0.0)?;
            }
            if spec.gas_tank {
                part.initialize_tank(inventory, 0.0);
            }
            mask |= vehicle::PART_ITEM | vehicle::PART_MODELS;
        }
    }
    if spec.door && part.lock_broken {
        part.lock_broken = false;
        mask |= vehicle::PART_DOOR;
    }
    if part.condition != 100 {
        set_condition(part, 100)?;
        mask |= vehicle::PART_CONDITION;
        if part.item.is_some() {
            mask |= vehicle::PART_ITEM;
        }
    }
    if spec.air && part.item.is_some() {
        let current = part.pressure()?;
        if current.psi != current.max {
            part.set_pressure(current.max)?;
            mask |= vehicle::PART_DATA;
        }
    }
    if spec.gas_tank && part.item.is_some() {
        let max = tank_capacity(inventory, part);
        if part.fuel != Some(max) {
            part.set_fuel(max);
            mask |= vehicle::PART_DATA;
        }
    }
    if let Some(item) = installed_item(part) {
        if let Some(delta) = inventory
            .catalog()
            .info(item.registry_id())?
            .script
            .use_delta
            .filter(|&d| d > 0.0)
        {
            let full = (1.0 / delta).round() as i32;
            if item.base_fields()?.uses.unwrap_or(1) < full {
                part.item = Some(item.with_uses(full)?.into_bytes());
                mask |= vehicle::PART_ITEM;
            }
        }
    }
    Some(mask)
}

#[cfg(test)]
mod tests {
    use super::*;
    use nec_game::fixtures::store_with_failure_injection;
    use nec_persist::MemoryStore;

    fn request(verb: &str, args: &[(&str, Value)]) -> Command {
        let mut command = Command {
            slot: 0,
            module: "vehicle".into(),
            verb: verb.into(),
            args: vec![(Value::Text("vehicle".into()), Value::Number(1.0))],
        };
        command.args.extend(
            args.iter()
                .map(|(k, v)| (Value::Text((*k).into()), v.clone())),
        );
        command
    }

    #[test]
    fn attraction_edit_waits_for_part_stats_while_engine_modifier_is_live() {
        let (store, fail) = store_with_failure_injection(Box::new(MemoryStore::new()));
        let mut game =
            super::super::tests::installed_vehicle("Base.ModernCarLightsMeadeSheriff", store);
        game.setup_m7_options("", None, None).unwrap();
        game.load_services().unwrap();
        game.login_account(
            1,
            std::net::Ipv4Addr::LOCALHOST.into(),
            &nec_proto::Login {
                username: "driver".into(),
                password: crate::game::services::FIXTURE_VERIFIER.into(),
                client_version: "42.23.0".into(),
                auth_type: 1,
            },
        )
        .unwrap();
        game.mark_services_joined(1);
        let level = |game: &Game, saved: &Saved| {
            game.engine_loudness(&game.vehicles.content.scripts[&saved.script], saved)
        };
        let initial = level(&game, &game.vehicles.live[&1].saved);
        assert!(initial > 0);
        for rate in ["2", "5"] {
            game.edit_vehicle_options(
                &[("ZombieAttractionMultiplier".to_string(), rate.into())].into(),
            );
            assert_eq!(level(&game, &game.vehicles.live[&1].saved), initial);
        }
        let car = &game.vehicles.live[&1].saved;
        let reload: Saved = serde_json::from_slice(&serde_json::to_vec(car).unwrap()).unwrap();
        assert!(reload.previous_attraction.is_none());
        assert!(level(&game, &reload) >= initial * 5);
        let repair = request("repair", &[]);
        game.on_vehicle_command(1, &repair, 1);
        assert_eq!(level(&game, &game.vehicles.live[&1].saved), initial);
        game.console_command("setrole driver admin");
        fail();
        game.on_vehicle_command(1, &repair, 2);
        assert_eq!(level(&game, &game.vehicles.live[&1].saved), initial);
        game.on_vehicle_command(1, &repair, 3);
        assert!(game.vehicles.live[&1].saved.previous_attraction.is_none());
        assert!(level(&game, &game.vehicles.live[&1].saved) >= initial * 5);
    }

    #[test]
    fn vehicle_editor_requires_live_role_and_commits_before_broadcast() {
        let (store, fail) = store_with_failure_injection(Box::new(MemoryStore::new()));
        let mut game = super::super::tests::stock_vehicle_game_with_store(store);
        game.setup_m7_options("", None, None).unwrap();
        game.load_services().unwrap();
        game.login_account(
            1,
            std::net::Ipv4Addr::LOCALHOST.into(),
            &nec_proto::Login {
                username: "driver".into(),
                password: crate::game::services::FIXTURE_VERIFIER.into(),
                client_version: "42.23.0".into(),
                auth_type: 1,
            },
        )
        .unwrap();
        game.mark_services_joined(1);
        let key_id = game.vehicles.live[&1].saved.key_id;
        let rust = request("setRust", &[("rust", Value::Number(0.6))]);
        let key = request("getKey", &[]);
        let remove = request("remove", &[]);
        let change = request(
            "setPartCondition",
            &[
                ("part", Value::Text("EngineDoor".into())),
                ("condition", Value::Number(55.0)),
            ],
        );
        let air = request("setContainerContentAmount", &[
            ("part", Value::Text("TireFrontLeft".into())),
            ("amount", Value::Number(12.5)),
        ]);
        let psi = |game: &Game| game.vehicles.live[&1].saved.parts["TireFrontLeft"].pressure().unwrap().psi;
        let initial = psi(&game);
        game.outbox.clear();
        for cmd in [&rust, &key, &remove, &change, &air] {
            game.on_vehicle_command(1, cmd, 0);
        }
        assert_eq!(psi(&game), initial);
        assert!(game.outbox.is_empty());
        assert!(game.vehicle_key(1, key_id, None).is_none());
        assert_eq!(
            game.vehicles.live[&1].saved.parts["EngineDoor"].condition,
            100
        );
        game.console_command("setrole driver admin");
        assert!(game.has_capability(1, "UseMechanicsCheat"));
        game.outbox.clear();
        fail();
        game.on_vehicle_command(1, &air, 0);
        assert!(game.outbox.is_empty());
        assert_eq!(psi(&game), initial);
        game.on_vehicle_command(1, &air, 0);
        assert_eq!(psi(&game), 12.5);
        game.outbox.clear();
        fail();
        game.on_vehicle_command(1, &change, 0);
        assert!(game.outbox.is_empty());
        assert_eq!(
            game.vehicles.live[&1].saved.parts["EngineDoor"].condition,
            100
        );
        game.on_vehicle_command(1, &change, 0);
        assert_eq!(
            game.vehicles.live[&1].saved.parts["EngineDoor"].condition,
            55
        );
        assert!(game
            .outbox
            .iter()
            .any(|e| e.kind == PacketType::VehicleUpdate));
        game.on_vehicle_command(1, &key, 0);
        assert!(game.vehicle_key(1, key_id, None).is_some());
        game.on_vehicle_command(1, &rust, 1);
        game.on_vehicle_command(
            1,
            &request(
                "setHSV",
                &[
                    ("h", Value::Number(0.2)),
                    ("s", Value::Number(0.4)),
                    ("v", Value::Number(0.7)),
                ],
            ),
            1,
        );
        for invalid in [f64::NAN, 1.01, -1.0] {
            game.on_vehicle_command(
                1,
                &request("setRust", &[("rust", Value::Number(invalid))]),
                1,
            );
        }
        game.set_vehicle_content(game.vehicles.content.clone(), game.vehicles.rules)
            .unwrap();
        game.vehicle_chunk(1, 1, 1);
        game.tick_vehicles();
        assert_eq!(game.vehicles.live[&1].saved.color(), [0.6, 0.2, 0.4, 0.7]);
        assert_eq!(psi(&game), 12.5);
        assert_eq!(
            game.vehicles.live[&1].saved.parts["EngineDoor"].condition,
            55
        );
        let repair = request("repair", &[]);
        fail();
        game.on_vehicle_command(1, &repair, 1);
        assert_eq!(
            game.vehicles.live[&1].saved.parts["EngineDoor"].condition,
            55
        );
        game.on_vehicle_command(1, &repair, 1);
        assert_eq!(
            game.vehicles.live[&1].saved.parts["EngineDoor"].condition,
            100
        );
        assert_eq!(game.vehicles.live[&1].saved.color(), [0.0, 0.2, 0.4, 0.7]);
        game.console_command("setrole driver user");
        let full = game.vehicles.live[&1].saved.parts["TireFrontLeft"].pressure().unwrap().max;
        assert_eq!(psi(&game), full);
        game.on_vehicle_command(1, &air, 2);
        assert_eq!(psi(&game), full);
        game.on_vehicle_command(1, &remove, 2);
        assert!(game.vehicles.live.contains_key(&1));
        game.console_command("setrole driver admin");
        game.on_vehicle_command(1, &remove, 2);
        assert!(!game.vehicles.live.contains_key(&1));
    }
}
