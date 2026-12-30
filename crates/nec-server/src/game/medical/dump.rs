//! Inventory menu "Pour on Ground" for disposable foods and drainables.
//! FluidContainer emptying uses the separate fluid-transfer action.
use super::*;
use nec_proto::timed_action::{self, Argument, TimedRequest};

#[derive(Clone, Debug, PartialEq)]
pub(in crate::game) struct Job {
    item: ItemRecord,
    output: i16,
    drainable: bool,
}

// Match canReplaceStoreWater2. The icon of the replacement, not the
// existence of a fluid component on the original, enables a drainable.
fn has_empty_vessel<'a>(catalog: &'a ItemCatalog, mut name: &'a str) -> bool {
    let mut seen = HashSet::new();
    loop {
        let Some(id) = catalog.lookup(name) else {
            return false;
        };
        if !seen.insert(id) {
            return false;
        }
        let Some(info) = catalog.info(id) else {
            return false;
        };
        let script = &info.script;
        if script.icon_fluid_mask {
            return true;
        }
        let Some(next) = script.replace_on_use.as_deref().or_else(|| {
            if script.kind == "drainable" {
                script.replace_on_deplete.as_deref()
            } else {
                None
            }
        }) else {
            return false;
        };
        name = next;
    }
}

impl Game {
    pub(in crate::game) fn prepare_dump(
        &mut self,
        actor: i16,
        req: &TimedRequest,
    ) -> Result<Job, &'static str> {
        let args = timed_action::arguments(&req.arguments).map_err(|_| "invalid dump request")?;
        if !matches!(Argument::named(&args,"character"),Some(Argument::Player(id,0)) if self.wire_player_is(actor,*id))
        {
            return Err("wrong dump actor");
        }
        let Some(Argument::Item(ContainerId::PlayerInventory { player }, id)) =
            Argument::named(&args, "item")
        else {
            return Err("missing carried item");
        };
        if !self.wire_player_is(actor, *player) {
            return Err("wrong dump owner");
        }
        self.dump_job(actor, *id)
    }

    fn dump_job(&mut self, actor: i16, id: i32) -> Result<Job, &'static str> {
        let root = ContainerId::PlayerInventory { player: actor };
        let item = self
            .own_inventory_item(actor, &root, id)
            .ok_or("missing dump item")?;
        let cat = self.inventory.catalog();
        let info = cat.info(item.registry_id()).ok_or("unknown dump item")?;
        let script = &info.script;
        let drainable = script.kind == "drainable";
        if self.dead.contains(&actor)
            || matches!(script.kind.as_str(), "literature" | "container")
            || script.tags.iter().any(|t| t == "base:nopour")
        {
            return Err("cannot pour item");
        }
        // finalItem in the installed Lua returns nil at the leaf. The
        // actual UseAndSync therefore follows one replacement, not the tail.
        let name = if drainable {
            let next = script
                .replace_on_deplete
                .as_deref()
                .ok_or("no empty container")?;
            if !has_empty_vessel(cat, next) {
                return Err("not a pourable vessel");
            }
            next
        } else {
            if !script.disappear_on_use || script.keep_on_deplete {
                return Err("not disposable");
            }
            script
                .replace_on_use
                .as_deref()
                .ok_or("no use replacement")?
        };
        let output = cat.lookup(name).ok_or("unknown empty vessel")?;
        Ok(Job {
            item,
            output,
            drainable,
        })
    }

    pub(in crate::game) fn finish_dump(&mut self, actor: i16, job: Job) -> Result<(), Reject> {
        let source = &job.item;
        let current = self
            .dump_job(actor, source.id())
            .map_err(Reject::Unsupported)?;
        if current.output != job.output || current.item.registry_id() != source.registry_id() {
            return Err(Reject::NotInSource);
        }
        // Age may have advanced during the action. Copy the current state.
        let old = current.item;
        let id = self.inventory.allocate_container_id();
        let mut item = self
            .inventory
            .build_item(job.output, id)
            .ok_or(Reject::NotInSource)?;
        let cat = self.inventory.catalog();
        let original = &cat
            .info(old.registry_id())
            .ok_or(Reject::NotInSource)?
            .script;
        let target = &cat.info(job.output).ok_or(Reject::NotInSource)?.script;
        item = crafting::copy_condition_mod_data(item, &old)?;
        item = crafting::set_condition_from(item, target, &old, original)?;
        item = item
            .with_repairs(old.repairs().ok_or(Reject::NotInSource)?)
            .ok_or(Reject::NotInSource)?;
        let root = ContainerId::PlayerInventory { player: actor };
        let edits = if job.drainable {
            vec![ItemEdit {
                container: root,
                remove: Some(old.id()),
                insert: Some(item),
            }]
        } else {
            item = item
                .with_favorite_state(old.favorite())
                .ok_or(Reject::NotInSource)?;
            item = item
                .with_packed_rgb(old.packed_rgb().ok_or(Reject::NotInSource)?)
                .ok_or(Reject::NotInSource)?;
            item.set_model_index(old.model_index())
                .ok_or(Reject::NotInSource)?;
            vec![
                ItemEdit {
                    container: root.clone(),
                    remove: None,
                    insert: Some(item),
                },
                ItemEdit {
                    container: root,
                    remove: Some(old.id()),
                    insert: None,
                },
            ]
        };
        let hands = self.hands_after_edits(actor, &edits);
        self.inventory.apply_item_edits(&edits, vec![])?;
        self.publish_consumed_worn(actor, &[old.id()]);
        self.publish_item_edits(actor, edits);
        self.publish_edited_hands(actor, hands);
        self.sync_carry_change(actor);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use nec_game::fixtures::store_with_failure_injection;

    fn native(s: &str) -> TimedRequest {
        let bytes: Vec<_> = (0..s.len())
            .step_by(2)
            .map(|p| u8::from_str_radix(&s[p..p + 2], 16).unwrap())
            .collect();
        timed_action::NetTimedAction::decode(&bytes)
            .unwrap()
            .request
            .unwrap()
    }
    #[test]
    fn native_pour_distinguishes_food_and_drainable_and_retries_once() {
        let media = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
        let data = nec_game::GameData::load_default(&media, "Muldraugh, KY").unwrap();
        let (store, fail) = store_with_failure_injection(Box::new(nec_persist::MemoryStore::new()));
        let mut game = Game::new(data.inventory(store, 52));
        game.prepare_character(1, "maker", 0, &[], &[], &[])
            .unwrap();
        game.slots.insert(1, 0);
        let root = ContainerId::PlayerInventory { player: 1 };
        let food = 0x26ebef30;
        let plaster = 0x7451a88b;
        for (name, id) in [
            ("Base.MayonnaiseFull", food),
            ("Base.BucketPlasterFull", plaster),
            ("Base.DuctTape", 11),
            ("Base.EmptySandbag", 12),
        ] {
            let reg = game.inventory.catalog().lookup(name).unwrap();
            let it = game.inventory.build_item(reg, id).unwrap();
            let it = if id == food {
                it.with_favorite().unwrap().with_repairs(2).unwrap()
            } else {
                it
            };
            game.inventory.insert_item(&root, it).unwrap();
        }
        assert!(game.dump_job(1, 11).is_err());
        assert!(game.dump_job(1, 12).is_err());
        // stock49 pourNormal frame 75 and pourPlaster frame 61.
        for (wire,item,result) in [
            ("010100000014495344756d70436f6e74656e7473416374696f6e000000000002010009636861726163746572080000000100046974656d0607000026ebef30",food,"Base.MayonnaiseEmpty"),
            ("030100000014495344756d70436f6e74656e7473416374696f6e000000000002010009636861726163746572080000000100046974656d060700007451a88b",plaster,"Base.Bucket"),
        ]{
            let req=native(wire);
            assert!(game.prepare_dump(2,&req).is_err());
            game.hands.insert(1,(item,-1));
            let job=game.prepare_dump(1,&req).unwrap();
            let before=game.inventory.items_in(&root).unwrap();
            game.outbox.clear();
            fail();
            assert!(game.finish_dump(1,job.clone()).is_err());
            assert!(game.outbox.is_empty());
            assert_eq!(game.inventory.items_in(&root).unwrap(),before);
            game.finish_dump(1,job.clone()).unwrap();
            assert!(game.finish_dump(1,job).is_err());
            let items=game.inventory.items_in(&root).unwrap();
            assert!(!items.iter().any(|it|it.id()==item));
            let registry=game.inventory.catalog().lookup(result).unwrap();
            let mut matching=items.iter().filter(|it|it.registry_id()==registry);
            let dst=matching.next().unwrap();
            assert!(matching.next().is_none());
            let count=|kind|game.outbox.iter().filter(|p|p.kind==kind).count();
            if item==food{
                assert!(dst.favorite());
                assert_eq!(dst.repairs(),Some(2));
                assert_eq!(game.hands[&1].0,-1);
                assert_eq!(count(PacketType::AddInventoryItemToContainer),1);
                assert_eq!(count(PacketType::RemoveInventoryItemFromContainer),1);
            }else{
                assert_eq!(game.hands[&1].0,dst.id());
                assert_eq!(count(PacketType::ReplaceInventoryItemInContainer),1);
            }
        }
    }
}
