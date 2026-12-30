//! Native Character Info and inventory grooming actions. The server owns
//! the saved visual and charges, even when Instant Actions is enabled.
use super::{
    ContainerId, Game, ItemEdit, ItemRecord, ItemRef, Reject, item_tag, item_type, refused,
};
use nec_proto::{
    PacketType,
    lifecycle::Grooming,
    timed_action::{Argument, DURATION_UNIT_MS, TimedRequest, arguments},
};

#[derive(Debug, Clone, PartialEq)]
pub(in crate::game) struct Job {
    item: Option<ItemRef>,
    // None selects dye, while an empty beard model means a clean shave.
    style: Option<String>,
    beard: bool,
    pub(in crate::game) duration: i64,
}

impl Game {
    pub(in crate::game) fn prepare_grooming(
        &mut self,
        actor: i16,
        request: &TimedRequest,
    ) -> Result<Job, &'static str> {
        let args = arguments(&request.arguments).map_err(|_| "invalid grooming arguments")?;
        let get = |name| Argument::named(&args, name);
        let Some(Argument::Player(sender, slot)) = get("character") else {
            return Err("missing character");
        };
        if !self.wire_player_is(actor, *sender) || self.slots.get(&actor) != Some(&i16::from(*slot))
        {
            return Err("wrong grooming actor");
        }
        let dye = request.kind == "ISDyeHair";
        let beard = if dye {
            let Some(Argument::Bool(value)) = get("beard") else {
                return Err("missing dye target");
            };
            *value
        } else {
            request.kind == "ISTrimBeard"
        };
        let style = if dye {
            None
        } else {
            let Some(Argument::Text(name)) = get(if beard { "beardStyle" } else { "hairStyle" })
            else {
                return Err("missing style");
            };
            Some(name.clone())
        };
        let item = match get(if dye { "hairDye" } else { "item" }) {
            Some(Argument::Item(source, id)) => {
                let mut container = source.clone();
                self.resolve_container_player(actor, &mut container);
                if !matches!(&container,ContainerId::PlayerInventory{player}|ContainerId::InventoryContainer{player,..} if *player==actor)
                {
                    return Err("wrong tool owner");
                }
                Some(ItemRef { container, id: *id })
            }
            None if !dye => None,
            _ => return Err("invalid styling item"),
        };
        let units = if dye {
            120
        } else if beard {
            300
        } else {
            match get("maxTimeInit") {
                Some(Argument::Number(100.0)) => 100,
                Some(Argument::Number(300.0)) => 300,
                Some(Argument::Number(10.0)) => 10,
                _ => return Err("invalid haircut duration"),
            }
        };
        let job = Job {
            item,
            style,
            beard,
            duration: units * DURATION_UNIT_MS,
        };
        self.grooming_result(actor, &job)?;
        Ok(job)
    }

    fn grooming_result(
        &mut self,
        actor: i16,
        job: &Job,
    ) -> Result<(Vec<u8>, Vec<ItemEdit>), &'static str> {
        if !self.medical_range(actor, actor) {
            return Err("unavailable actor");
        }
        let mut visual = self
            .visuals
            .get(&actor)
            .and_then(|b| Grooming::read(b))
            .ok_or("missing player visual")?;
        let female = self
            .descriptors
            .get(&actor)
            .and_then(|d| nec_proto::survivor_desc_is_female(d))
            .ok_or("missing player descriptor")?;
        if female && job.beard {
            return Err("invalid beard target");
        }
        let tool = job
            .item
            .as_ref()
            .map(|reference| self.lookup_medical_item(reference).ok_or("item moved"))
            .transpose()?;
        let mut edits = Vec::new();
        if let Some(style) = &job.style {
            let attached = self
                .inventory
                .attached_hair_style(female, job.beard, style)
                .ok_or("unknown style")?;
            let debug = self.has_capability(actor, "ConnectWithDebug");
            let untie = !job.beard && !visual.loose.is_empty() && *style == visual.loose;
            let short = job.duration == 10 * DURATION_UNIT_MS;
            if short && (!debug || style != if female { "Long2" } else { "Fabian" }) {
                return Err("invalid debug haircut");
            }
            if job.duration == 100 * DURATION_UNIT_MS && !(attached || untie) {
                return Err("invalid tie or untie");
            }
            let mut razor = false;
            let mut scissors = false;
            if let Some(item) = &tool {
                let info = self
                    .inventory
                    .catalog()
                    .info(item.registry_id())
                    .ok_or("unknown tool")?;
                let name = item_type(&info.full_type);
                razor = name == "Razor" || item_tag(&info.script, "base:razor");
                scissors = name == "Scissors" || item_tag(&info.script, "base:scissors");
                if (!razor && !scissors) || item.condition() == Some(0) {
                    return Err("invalid grooming tool");
                }
            }
            if job.beard {
                if !(debug || razor || scissors) {
                    return Err("missing shave tool");
                }
                visual.beard = Some(style.clone());
                if style.is_empty() {
                    visual.beard_color = visual
                        .natural_beard
                        .or(visual.natural_hair)
                        .or(visual.hair_color);
                }
            } else {
                let products = self.styling_products(actor, style)?;
                if !debug
                    && !attached
                    && !untie
                    && !scissors
                    && products.is_empty()
                    && !(style == "Bald" && razor)
                {
                    return Err("missing cutting tool");
                }
                edits = products;
                if style.contains("Bald") {
                    visual.hair_color = visual.natural_hair.or(visual.hair_color);
                }
                if attached && visual.loose.is_empty() {
                    visual.loose = visual.hair.clone().unwrap_or_default();
                }
                if !attached {
                    visual.loose.clear();
                }
                visual.hair = Some(style.clone());
            }
        } else {
            let reference = job.item.as_ref().ok_or("missing dye")?;
            let item = tool.ok_or("missing bottle")?;
            let mut fluid = self.inventory_fluid(&item).ok_or("no dye")?;
            if fluid.amount() < 0.5
                || fluid.ingredients().next().and_then(|(name, _)| name) != Some("HairDye")
            {
                return Err("insufficient hair dye");
            }
            // Fluid RGB is signed around 128, HumanVisual RGB is unsigned.
            let color = fluid
                .color()
                .ok_or("missing dye color")?
                .map(|v| v.wrapping_add(128));
            if job.beard {
                if visual.beard.as_deref().is_none_or(str::is_empty) {
                    return Err("no beard to dye");
                }
                visual.natural_beard = visual
                    .natural_beard
                    .or(visual.natural_hair)
                    .or(visual.beard_color);
                visual.beard_color = Some(color);
            } else {
                if matches!(visual.hair.as_deref(), None | Some("Bald")) {
                    return Err("no hair to dye");
                }
                visual.natural_hair = visual.natural_hair.or(visual.hair_color);
                visual.hair_color = Some(color);
            }
            fluid
                .adjust_amount(fluid.amount() - 0.5)
                .ok_or("unable to consume dye")?;
            let updated = fluid.write_item(&item).ok_or("invalid bottle")?;
            edits.push(super::consumption::edited(reference.clone(), updated));
        }
        Ok((visual.encode(), edits))
    }

    fn styling_products(&mut self, actor: i16, style: &str) -> Result<Vec<ItemEdit>, &'static str> {
        // ISCutHair has separate product branches. GreasedBack can spend
        // two uses from the same tube, but never edits the same ID twice.
        let flexible = style != "MohawkFlat"
            && (style.contains("Mohawk")
                || style.contains("Spike")
                || style.contains("GreasedBack"));
        let gel = style.contains("Greased");
        let spray = style.contains("Buffont");
        if !flexible && !gel && !spray {
            return Ok(Vec::new());
        }
        let mut sources = vec![ContainerId::PlayerInventory { player: actor }];
        let mut products = Vec::new();
        let mut pos = 0;
        while pos < sources.len() {
            let source = sources[pos].clone();
            pos += 1;
            for item in self
                .inventory
                .items_in(&source)
                .map_err(|_| "unavailable supplies")?
            {
                let Some(info) = self.inventory.catalog().info(item.registry_id()) else {
                    continue;
                };
                if info.script.kind == "container" {
                    let bag = ContainerId::InventoryContainer {
                        player: actor,
                        world_item_id: item.id(),
                    };
                    if !sources.contains(&bag) {
                        sources.push(bag);
                    }
                }
                let rank = match item_type(&info.full_type) {
                    "Hairgel" => 0,
                    "Hairspray2" => 1,
                    _ if item_tag(&info.script, "base:dohairdo") => 2,
                    _ => continue,
                };
                products.push((rank, source.clone(), item, 0));
            }
        }
        products.sort_by_key(|p| p.0);
        let uses = |r: &ItemRecord| r.base_fields().and_then(|f| f.uses).unwrap_or(1);
        for (needed, kind) in [(flexible, None), (spray, Some(1)), (gel, Some(0))] {
            if !needed {
                continue;
            }
            let found = products.iter_mut().find(|(rank, _, item, count)| {
                kind.is_none_or(|k| k == *rank) && uses(item) > *count
            });
            if let Some(product) = found {
                product.3 += 1;
            } else if kind == Some(0)
                && products
                    .iter()
                    .any(|(rank, _, _, count)| *rank == 0 && *count > 0)
            {
                continue;
            } else {
                return Err("missing styling product");
            }
        }
        let mut edits = Vec::new();
        for (_, container, item, count) in products {
            if count == 0 {
                continue;
            }
            let remaining = uses(&item) - count;
            let insert = if remaining > 0 {
                Some(
                    self.inventory
                        .catalog()
                        .with_item_uses(&item, remaining)
                        .ok_or("invalid product")?,
                )
            } else {
                None
            };
            edits.push(ItemEdit {
                container,
                remove: Some(item.id()),
                insert,
            });
        }
        Ok(edits)
    }

    pub(in crate::game) fn finish_grooming(&mut self, actor: i16, job: &Job) -> Result<(), Reject> {
        let (visual, edits) = self.grooming_result(actor, job).map_err(refused)?;
        let hands = self.hands_after_edits(actor, &edits);
        let body = self.bodies.get(&actor).ok_or(Reject::NotInSource)?;
        let profile = self
            .profile_write_with_visual(actor, body, hands, Some(&visual))
            .ok_or(Reject::NotInSource)?;
        self.inventory.apply_item_edits(&edits, vec![profile])?;
        self.visuals.insert(actor, visual.clone());
        self.publish_consumed_items(actor, edits);
        self.publish_edited_hands(actor, hands);
        let mut packet = actor.to_be_bytes().to_vec();
        packet.extend(visual);
        let (x, y, _) = self.positions[&actor];
        for peer in self.zombie_connections() {
            if peer.id == actor
                || (peer.relevant_to(x, y, f32::from(peer.relevant_range) * 8.0)
                    && self.ensure_remote_player(peer.id, actor))
            {
                self.push(
                    super::Target::Player(peer.id),
                    PacketType::HumanVisual,
                    packet.clone(),
                );
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use nec_game::fixtures::store_with_failure_injection;
    use nec_proto::{health::SavedProfile, timed_action::NetTimedAction};
    const ROOT: ContainerId = ContainerId::PlayerInventory { player: 4 };
    fn setup() -> (Game, impl Fn()) {
        let data = nec_game::GameData::load(&nec_game::find_media_dir().unwrap(), "Muldraugh, KY")
            .unwrap();
        let (store, fail) = store_with_failure_injection(Box::new(nec_persist::MemoryStore::new()));
        let mut game = Game::new(data.inventory(store, 42));
        let desc = nec_proto::default_survivor_desc("Clock", "Test");
        game.prepare_character(4, "groom", 0, &[], &desc, &[])
            .unwrap();
        game.player_ready(4, (10637.5, 10267.5, 0.0));
        game.slots.insert(4, 0);
        let mut g = Grooming::read(&nec_proto::player::default_human_visual()).unwrap();
        g.beard = Some("Full".into());
        g.hair = Some("Fabian".into());
        g.natural_hair = Some([149, 64, 64]);
        g.hair_color = g.natural_hair;
        g.natural_beard = g.natural_hair;
        g.beard_color = g.natural_beard;
        game.set_visual(4, g.encode());
        (game, fail)
    }

    fn add(game: &mut Game, name: &str, id: i32) {
        let reg = game.inventory.catalog().lookup(name).unwrap();
        let item = game.inventory.build_item(reg, id).unwrap();
        game.inventory.insert_item(&ROOT, item).unwrap();
    }
    fn appearance(game: &Game) -> Grooming {
        Grooming::read(&game.visuals[&4]).unwrap()
    }

    #[test]
    fn stock_beard_trim_dye_shave_and_haircut_commit_visual_with_inventory() {
        let (mut game, fail) = setup();
        add(&mut game, "Base.HairDyeCommon", 401132879);
        add(&mut game, "Base.Scissors", 284147672);
        let dye = |game: &mut Game| {
            let item = game.own_inventory_item(4, &ROOT, 401132879).unwrap();
            game.inventory_fluid(&item).unwrap()
        };
        let tint = dye(&mut game).color().unwrap().map(|c| c.wrapping_add(128));
        // Stock39 native actions. The owner is online ID 4, local inventory slot 0.
        let beard = NetTimedAction::decode(&[
            69, 1, 0, 0, 0, 9, 73, 83, 68, 121, 101, 72, 97, 105, 114, 0, 0, 0, 0, 0, 3, 1, 0, 9,
            99, 104, 97, 114, 97, 99, 116, 101, 114, 8, 0, 4, 0, 1, 0, 7, 104, 97, 105, 114, 68,
            121, 101, 6, 7, 0, 0, 23, 232, 205, 79, 1, 0, 5, 98, 101, 97, 114, 100, 5, 1,
        ])
        .unwrap()
        .request
        .unwrap();
        let hair = NetTimedAction::decode(&[
            68, 1, 0, 0, 0, 9, 73, 83, 68, 121, 101, 72, 97, 105, 114, 0, 0, 0, 0, 0, 3, 1, 0, 9,
            99, 104, 97, 114, 97, 99, 116, 101, 114, 8, 0, 4, 0, 1, 0, 7, 104, 97, 105, 114, 68,
            121, 101, 6, 7, 0, 0, 23, 232, 205, 79, 1, 0, 5, 98, 101, 97, 114, 100, 5, 0,
        ])
        .unwrap()
        .request
        .unwrap();
        let trim = NetTimedAction::decode(&[
            71, 1, 0, 0, 0, 11, 73, 83, 84, 114, 105, 109, 66, 101, 97, 114, 100, 0, 0, 0, 0, 0, 3,
            1, 0, 9, 99, 104, 97, 114, 97, 99, 116, 101, 114, 8, 0, 4, 0, 1, 0, 10, 98, 101, 97,
            114, 100, 83, 116, 121, 108, 101, 1, 0, 9, 77, 111, 117, 115, 116, 97, 99, 104, 101, 1,
            0, 4, 105, 116, 101, 109, 6, 7, 0, 0, 16, 239, 191, 216,
        ])
        .unwrap()
        .request
        .unwrap();
        let shave = NetTimedAction::decode(&[
            73, 1, 0, 0, 0, 11, 73, 83, 84, 114, 105, 109, 66, 101, 97, 114, 100, 0, 0, 0, 0, 0, 3,
            1, 0, 9, 99, 104, 97, 114, 97, 99, 116, 101, 114, 8, 0, 4, 0, 1, 0, 10, 98, 101, 97,
            114, 100, 83, 116, 121, 108, 101, 1, 0, 0, 1, 0, 4, 105, 116, 101, 109, 6, 7, 0, 0, 16,
            239, 191, 216,
        ])
        .unwrap()
        .request
        .unwrap();
        let bald = NetTimedAction::decode(&[
            72, 1, 0, 0, 0, 9, 73, 83, 67, 117, 116, 72, 97, 105, 114, 0, 0, 0, 0, 0, 4, 1, 0, 9,
            99, 104, 97, 114, 97, 99, 116, 101, 114, 8, 0, 4, 0, 1, 0, 9, 104, 97, 105, 114, 83,
            116, 121, 108, 101, 1, 0, 4, 66, 97, 108, 100, 1, 0, 4, 105, 116, 101, 109, 6, 7, 0, 0,
            16, 239, 191, 216, 1, 0, 11, 109, 97, 120, 84, 105, 109, 101, 73, 110, 105, 116, 2, 64,
            114, 192, 0, 0, 0, 0, 0,
        ])
        .unwrap()
        .request
        .unwrap();
        assert!(game.prepare_grooming(1, &hair).is_err());
        let job = game.prepare_grooming(4, &beard).unwrap();
        assert_eq!(job.duration, 2400);
        let before = game.visuals[&4].clone();
        game.outbox.clear();
        fail();
        assert!(matches!(
            game.finish_grooming(4, &job),
            Err(Reject::Storage(_))
        ));
        assert_eq!(game.visuals[&4], before);
        assert_eq!(dye(&mut game).amount(), 1.0);
        assert!(game.outbox.is_empty());
        game.finish_grooming(4, &job).unwrap();
        assert_eq!(appearance(&game).beard_color, Some(tint));
        assert_eq!(dye(&mut game).amount(), 0.5);
        assert!(game.outbox.iter().any(|m| m.kind == PacketType::ItemStats));
        assert!(
            game.outbox
                .iter()
                .any(|m| m.kind == PacketType::HumanVisual)
        );
        let job = game.prepare_grooming(4, &hair).unwrap();
        game.finish_grooming(4, &job).unwrap();
        assert_eq!(appearance(&game).hair_color, Some(tint));
        assert_eq!(dye(&mut game).amount(), 0.0);
        assert!(game.finish_grooming(4, &job).is_err());
        for (req, model) in [(trim, "Moustache"), (shave, "")] {
            let job = game.prepare_grooming(4, &req).unwrap();
            assert_eq!(job.duration, 6000);
            game.finish_grooming(4, &job).unwrap();
            let g = appearance(&game);
            assert_eq!(g.beard.as_deref(), Some(model));
            assert_eq!(
                g.beard_color,
                if model.is_empty() {
                    g.natural_beard
                } else {
                    Some(tint)
                }
            );
        }
        let cut = game.prepare_grooming(4, &bald).unwrap();
        game.finish_grooming(4, &cut).unwrap();
        let g = appearance(&game);
        assert_eq!(g.hair.as_deref(), Some("Bald"));
        assert_eq!(g.hair_color, g.natural_hair);
        let key = game.inventory.loaded_player_profile_key(4).unwrap();
        assert_eq!(
            SavedProfile::decode(&game.inventory.store().get(&key).unwrap())
                .unwrap()
                .visual,
            game.visuals[&4]
        );
        game.inventory
            .apply_item_edits(
                &[ItemEdit {
                    container: ROOT,
                    remove: Some(284147672),
                    insert: None,
                }],
                vec![],
            )
            .unwrap();
        assert!(game.finish_grooming(4, &cut).is_err());
    }
    #[test]
    fn ties_products_and_invalid_styles() {
        let (mut game, _) = setup();
        let job = |style: &str, units| Job {
            item: None,
            style: Some(style.to_owned()),
            beard: false,
            duration: units * DURATION_UNIT_MS,
        };
        assert!(game.finish_grooming(4, &job("MadeUp", 300)).is_err());
        assert!(game.finish_grooming(4, &job("Bald", 100)).is_err());
        game.finish_grooming(4, &job("PonyTail", 100)).unwrap();
        assert_eq!(appearance(&game).loose, "Fabian");
        game.finish_grooming(4, &job("Fabian", 100)).unwrap();
        assert!(appearance(&game).loose.is_empty());
        assert_eq!(appearance(&game).hair.as_deref(), Some("Fabian"));
        assert!(game.finish_grooming(4, &job("MohawkFan", 300)).is_err());
        add(&mut game, "Base.Hairgel", 28);
        let uses = |game: &mut Game| {
            game.own_inventory_item(4, &ROOT, 28)
                .unwrap()
                .base_fields()
                .unwrap()
                .uses
                .unwrap()
        };
        let before = uses(&mut game);
        game.finish_grooming(4, &job("MohawkFan", 300)).unwrap();
        assert_eq!(uses(&mut game), before - 1);
        game.finish_grooming(4, &job("GreasedBack", 300)).unwrap();
        assert_eq!(uses(&mut game), before - 3);
    }
}
