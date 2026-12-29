use super::{refused, ContainerId, Game, ItemEdit, ItemRef, Reject};
use crate::game::worn_garment;
use nec_proto::timed_action::{arguments, Argument, TimedRequest};

#[derive(Debug, Clone, PartialEq)]
pub(in crate::game) struct Job {
    product: i32,
    appearance: String,
}

impl Game {
    pub(in crate::game) fn prepare_makeup(
        &mut self,
        actor: i16,
        request: &TimedRequest,
    ) -> Result<Job, &'static str> {
        let args = arguments(&request.arguments).map_err(|_| "invalid makeup arguments")?;
        let (Some(Argument::Item(container, id)), Some(Argument::Text(name))) = (
            Argument::named(&args, "item"),
            Argument::named(&args, "type"),
        ) else {
            return Err("missing makeup product or style");
        };
        // The native menu moves the product into the player's inventory first.
        let mut source = container.clone();
        self.resolve_container_player(actor, &mut source);
        if source != (ContainerId::PlayerInventory { player: actor }) {
            return Err("makeup must be in the actor's inventory");
        }
        let job = Job {
            product: *id,
            appearance: name.clone(),
        };
        self.check_makeup(actor, &job)?;
        Ok(job)
    }

    fn check_makeup(&mut self, actor: i16, job: &Job) -> Result<(), &'static str> {
        let product = self
            .lookup_medical_item(&ItemRef {
                container: ContainerId::PlayerInventory { player: actor },
                id: job.product,
            })
            .ok_or("missing makeup product")?;
        let catalog = self.inventory.catalog();
        let kind = catalog
            .info(product.registry_id())
            .and_then(|i| i.script.makeup_type.as_deref())
            .ok_or("not a makeup product")?;
        if product.base_fields().and_then(|f| f.uses).unwrap_or(1) < 1
            || !catalog.allows_makeup(kind, &job.appearance)
        {
            return Err("unavailable makeup style");
        }
        Ok(())
    }

    pub(in crate::game) fn finish_makeup(&mut self, actor: i16, job: Job) -> Result<(), Reject> {
        self.check_makeup(actor, &job).map_err(refused)?;
        let root = ContainerId::PlayerInventory { player: actor };
        let product = self.use_medical_item(ItemRef {
            container: root.clone(),
            id: job.product,
        })?;
        let created = self.give_medical_item(actor, &job.appearance)?;
        let item = created.insert.as_ref().ok_or(Reject::NotInSource)?;
        let catalog = self.inventory.catalog();
        let slot = catalog
            .info(item.registry_id())
            .and_then(|i| i.script.body_location.as_deref())
            .ok_or_else(|| refused("missing makeup slot"))?;
        let mut worn = self.worn_garments.get(&actor).cloned().unwrap_or_default();
        let mut edits = Vec::new();
        if let Some(index) = worn.iter().position(|g| g.location == slot) {
            edits.push(ItemEdit {
                container: root,
                remove: Some(worn.remove(index).item_id),
                insert: None,
            });
        }
        worn.push(worn_garment(item, &job.appearance, slot));
        worn.sort_by_key(|g| {
            catalog
                .body_locations()
                .order(&g.location)
                .unwrap_or(usize::MAX)
        });
        edits.extend([created, product]);
        let hands = self.hands_after_edits(actor, &edits);
        self.commit_wear_edits(actor, edits, worn, hands)?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use nec_game::fixtures::store_with_failure_injection;
    use nec_persist::MemoryStore;

    #[test]
    fn makeup_checks_styles_spends_once_and_saves_worn_replacements_atomically() {
        let assets = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
        let data = nec_game::GameData::load(&assets, "Muldraugh, KY").unwrap();
        let (store, fail_next) = store_with_failure_injection(Box::new(MemoryStore::new()));
        let mut game = Game::new(data.inventory(store, 42));
        let descriptor = nec_proto::default_survivor_desc("Beauty", "Fixture");
        game.prepare_character(1, "beauty", 0, &[], &descriptor, &[])
            .unwrap();
        game.player_ready(1, (10637.5, 10267.5, 0.0));
        let root = ContainerId::PlayerInventory { player: 1 };
        let registry = game.inventory.catalog().lookup("Base.Lipstick").unwrap();
        let item = game.inventory.build_item(registry, 100).unwrap();
        game.inventory.insert_item(&root, item).unwrap();
        let job = |name: &str| Job {
            product: 100,
            appearance: format!("Base.MakeUp_{name}"),
        };
        for name in ["EyesShadowRed", "SkullFace1", "Unknown"] {
            assert!(game.finish_makeup(1, job(name)).is_err());
        }
        let catalog = game.inventory.catalog();
        assert!(catalog.allows_makeup("Eyes", "Base.MakeUp_EyesShadowRed"));
        assert!(catalog.allows_makeup("Foundation", "Base.MakeUp_SkullFace1"));
        for (index, name) in ["LipsRed", "LipsBlue", "LipsPink", "LipsBlack", "LipsRed"]
            .iter()
            .enumerate()
        {
            if index == 1 {
                let before = game.inventory.items_in(&root).unwrap();
                let worn = game.inventory.stored_worn("beauty", 0);
                fail_next();
                assert!(game.finish_makeup(1, job(name)).is_err());
                assert_eq!(before, game.inventory.items_in(&root).unwrap());
                assert_eq!(worn, game.inventory.stored_worn("beauty", 0));
            }
            game.finish_makeup(1, job(name)).unwrap();
            let items = game.inventory.items_in(&root).unwrap();
            let saved = game.inventory.stored_worn("beauty", 0).unwrap();
            assert_eq!(saved.len(), 1);
            let current = &items[saved[0].1 as usize];
            assert_eq!(
                current.registry_id(),
                game.inventory
                    .catalog()
                    .lookup(&job(name).appearance)
                    .unwrap()
            );
            assert_eq!(items.len(), if index == 4 { 1 } else { 2 });
        }
        assert!(game.finish_makeup(1, job("LipsRed")).is_err());
    }
}
