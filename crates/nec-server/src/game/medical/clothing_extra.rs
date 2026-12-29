use super::{
    crafting, refused, ContainerId, FluidContainer, Game, ItemEdit, ItemRecord, ItemRef, Reject,
};
use nec_proto::timed_action::{arguments, Argument, TimedRequest, DURATION_UNIT_MS};

#[derive(Debug, Clone, PartialEq)]
pub(in crate::game) struct Job {
    source: i32,
    extra: String,
    pub(in crate::game) duration: i64,
}

impl Game {
    pub(in crate::game) fn prepare_clothing_extra(
        &mut self,
        actor: i16,
        request: &TimedRequest,
    ) -> Result<Job, &'static str> {
        let args = arguments(&request.arguments).map_err(|_| "invalid clothing arguments")?;
        let (Some(Argument::Item(container, id)), Some(Argument::Text(extra))) = (
            Argument::named(&args, "item"),
            Argument::named(&args, "extra"),
        ) else {
            return Err("missing clothing or style");
        };
        let mut source = container.clone();
        self.resolve_container_player(actor, &mut source);
        if source != (ContainerId::PlayerInventory { player: actor }) {
            return Err("clothing must be carried");
        }
        let equipped = self
            .worn_garments
            .get(&actor)
            .is_some_and(|w| w.iter().any(|g| g.item_id == *id));
        let job = Job {
            source: *id,
            extra: extra.clone(),
            duration: if equipped { 1 } else { 50 } * DURATION_UNIT_MS,
        };
        self.clothing_extra_source(actor, &job)?;
        Ok(job)
    }

    fn clothing_extra_source(&mut self, actor: i16, job: &Job) -> Result<ItemRecord, &'static str> {
        let source = self
            .lookup_medical_item(&ItemRef {
                container: ContainerId::PlayerInventory { player: actor },
                id: job.source,
            })
            .ok_or("missing clothing")?;
        let catalog = self.inventory.catalog();
        let info = catalog
            .info(source.registry_id())
            .ok_or("unknown clothing")?;
        let target = catalog
            .lookup(&job.extra)
            .and_then(|id| catalog.info(id))
            .ok_or("unknown clothing style")?;
        let same = info.script.clothing_extra_submenu && info.full_type == job.extra;
        if source.condition() == Some(0)
            || !matches!(
                info.script.kind.as_str(),
                "clothing" | "alarmclockclothing" | "container"
            )
            || info.script.kind != target.script.kind
            || !(same || info.script.clothing_item_extra.contains(&job.extra))
        {
            return Err("incompatible clothing style");
        }
        Ok(source)
    }

    pub(in crate::game) fn finish_clothing_extra(
        &mut self,
        actor: i16,
        job: Job,
    ) -> Result<(), Reject> {
        let mut source = self.clothing_extra_source(actor, &job).map_err(refused)?;
        let mut created = self.give_medical_item(actor, &job.extra)?;
        let mut item = created.insert.take().ok_or(Reject::NotInSource)?;
        for record in [&mut source, &mut item] {
            if record.visual().is_none() {
                let visual = self
                    .inventory
                    .item_visual(record)
                    .ok_or_else(|| refused("missing garment visual"))?;
                record
                    .set_visual(&visual)
                    .ok_or_else(|| refused("invalid garment visual"))?;
            }
        }
        let catalog = self.inventory.catalog();
        let old = &catalog
            .info(source.registry_id())
            .ok_or(Reject::NotInSource)?
            .script;
        let new = &catalog
            .info(item.registry_id())
            .ok_or(Reject::NotInSource)?
            .script;
        item = crafting::copy_wearable_state(&source, old, item, new)?;
        if new.components.iter().any(|c| c == "FluidContainer") {
            if let Some(fluid) = FluidContainer::from_item(&source) {
                item = fluid
                    .write_item(&item)
                    .ok_or_else(|| refused("invalid clothing fluid"))?;
            }
        }
        let slot = new
            .can_be_equipped
            .as_deref()
            .or(new.body_location.as_deref())
            .ok_or_else(|| refused("missing clothing slot"))?;
        let garment = crate::game::worn_garment(&item, &job.extra, slot);
        let locations = catalog.body_locations();
        let mut worn = self.worn_garments.get(&actor).cloned().unwrap_or_default();
        worn.retain(|g| g.item_id != source.id() && !locations.replaces(slot, &g.location));
        worn.push(garment);
        worn.sort_by_key(|g| locations.order(&g.location).unwrap_or(usize::MAX));
        let remove = ItemEdit {
            container: created.container.clone(),
            remove: Some(job.source),
            insert: None,
        };
        let mut hands = self.hands_after_edits(actor, std::slice::from_ref(&remove));
        if new.tags.iter().any(|t| t == "base:replaceprimary") {
            hands.0 = item.id();
        }
        created.insert = Some(item);
        self.commit_wear_edits(actor, vec![remove, created], worn, hands)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use nec_persist::MemoryStore;

    #[test]
    fn clothing_extra_only_replaces_an_owned_compatible_source_once() {
        let assets = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
        let data = nec_game::GameData::load(&assets, "Muldraugh, KY").unwrap();
        let mut game = Game::new(data.inventory(Box::new(MemoryStore::new()), 42));
        let desc = nec_proto::default_survivor_desc("Wear", "Fixture");
        game.prepare_character(1, "wear", 0, &[], &desc, &[])
            .unwrap();
        game.player_ready(1, (10637.5, 10267.5, 0.0));
        let root = ContainerId::PlayerInventory { player: 1 };
        for (n, (src, dst)) in [
            ("Glasses_Eyepatch_Left", "Glasses_Eyepatch_Right"),
            (
                "WristWatch_Left_ClassicBlack",
                "WristWatch_Right_ClassicBlack",
            ),
            ("Bag_FannyPackFront", "Bag_FannyPackBack"),
            ("KnapsackSprayer", "KnapsackSprayer_Stowed"),
        ]
        .into_iter()
        .enumerate()
        {
            let id = n as i32 + 110;
            let registry = game
                .inventory
                .catalog()
                .lookup(&format!("Base.{src}"))
                .unwrap();
            let mut item = game
                .inventory
                .build_item(registry, id)
                .unwrap()
                .with_favorite()
                .unwrap();
            if let Some(mut bag) = item.bag() {
                let nail = game.inventory.catalog().lookup("Base.Nails").unwrap();
                bag.contents
                    .items
                    .push(game.inventory.build_item(nail, 301).unwrap());
                item = item
                    .with_bag(&bag)
                    .unwrap()
                    .with_custom_name(Some("kit"))
                    .unwrap();
            }
            game.inventory.insert_item(&root, item.clone()).unwrap();
            let before = game.inventory.items_in(&root).unwrap();
            let job = |name: &str| Job {
                source: id,
                extra: format!("Base.{name}"),
                duration: 1000,
            };
            assert!(game
                .finish_clothing_extra(1, job("MakeUp_LipsRed"))
                .is_err());
            assert_eq!(before, game.inventory.items_in(&root).unwrap());
            game.finish_clothing_extra(1, job(dst))
                .unwrap_or_else(|e| panic!("{src}: {e:?}"));
            assert!(game.finish_clothing_extra(1, job(dst)).is_err());
            let after = game.inventory.items_in(&root).unwrap();
            assert_eq!(before.len(), after.len());
            assert!(!after.iter().any(|it| it.id() == id));
            let converted = after
                .iter()
                .find(|it| {
                    it.registry_id() == game.inventory.catalog().lookup(&job(dst).extra).unwrap()
                })
                .unwrap();
            assert!(converted.favorite());
            if src.starts_with("Bag_") {
                assert_eq!(converted.saved_display_name(), Some("kit"));
                assert_eq!(converted.bag().unwrap().contents.items[0].id(), 301);
            }
            if src.starts_with("WristWatch") {
                assert_eq!(
                    converted.alarm_clothing().unwrap().alarm,
                    item.alarm_clothing().unwrap().alarm
                );
            }
            assert!(game.worn_garments[&1]
                .iter()
                .any(|g| g.item_id == converted.id()));
        }
    }
}
