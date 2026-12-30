//! Held light callbacks in ISInventoryPaneContextMenu. The lit and unlit
//! items have different registry IDs. Commit the new item and hand together.

use super::{Game, Reject, crafting, item_tag, item_type, refused};
use nec_game::inventory::ItemEdit;
use nec_proto::{
    inventory::ContainerId,
    item::ItemRecord,
    timed_action::{Argument, TimedRequest, arguments},
};

#[derive(Clone, Debug, PartialEq)]
pub(in crate::game) struct Job {
    item: i32,
    registry: i16,
    pub(in crate::game) lantern: bool,
}

impl Game {
    fn held_light(&mut self, actor: i16, id: i32) -> Option<ItemRecord> {
        let hands = self.hands.get(&actor)?;
        if (hands.0 != id && hands.1 != id) || !self.medical_range(actor, actor) {
            return None;
        }
        self.own_inventory_item(actor, &ContainerId::PlayerInventory { player: actor }, id)
    }

    pub(in crate::game) fn prepare_extinguish(
        &mut self,
        actor: i16,
        request: &TimedRequest,
    ) -> Result<Job, &'static str> {
        let args = arguments(&request.arguments).map_err(|_| "invalid light request")?;
        let (
            Some(Argument::Player(sender, slot)),
            Some(Argument::Item(ContainerId::PlayerInventory { player }, id)),
        ) = (
            Argument::named(&args, "character"),
            Argument::named(&args, "item"),
        )
        else {
            return Err("missing character or light");
        };
        if !self.wire_player_is(actor, *sender)
            || !self.wire_player_is(actor, *player)
            || self.slots.get(&actor) != Some(&i16::from(*slot))
        {
            return Err("wrong light owner");
        }
        let registry = self
            .held_light(actor, *id)
            .ok_or("light is not held")?
            .registry_id();
        let info = self
            .inventory
            .catalog()
            .info(registry)
            .ok_or("unknown light")?;
        let lantern = request.kind == "ISHurricaneLanternExtinguish";
        if info.script.kind != "drainable"
            || info.script.replace_on_extinguish.is_none()
            || (lantern && !item_tag(&info.script, "base:litlantern"))
            || (!lantern && item_type(&info.full_type) != "CandleLit")
        {
            return Err("wrong light type");
        }
        Ok(Job {
            item: *id,
            registry,
            lantern,
        })
    }

    pub(in crate::game) fn finish_extinguish(
        &mut self,
        actor: i16,
        job: &Job,
    ) -> Result<(), Reject> {
        let old = self
            .held_light(actor, job.item)
            .filter(|item| item.registry_id() == job.registry)
            .ok_or(Reject::NotInSource)?;
        let id = self.inventory.allocate_container_id();
        let catalog = self.inventory.catalog();
        let source = &catalog
            .info(job.registry)
            .ok_or(Reject::NotInSource)?
            .script;
        let result = source
            .replace_on_extinguish
            .as_deref()
            .and_then(|name| catalog.lookup(name))
            .ok_or_else(|| refused("missing unlit item"))?;
        let output = &catalog.info(result).ok_or(Reject::NotInSource)?.script;
        let mut item = self
            .inventory
            .build_item(result, id)
            .ok_or(Reject::NotInSource)?;
        if job.lantern {
            item = crafting::copy_condition_mod_data(item, &old)?;
            item = crafting::set_condition_from(item, output, &old, source)?;
            item = item
                .with_repairs(old.repairs().ok_or(Reject::NotInSource)?)
                .ok_or(Reject::NotInSource)?;
        } else {
            item.set_condition(old.condition().unwrap_or(source.condition_max))
                .ok_or(Reject::NotInSource)?;
        }
        // DrainableComboItem.setCurrentUsesFloat rounds to the output's use delta.
        let step = |script: &nec_game::scripts::ItemScript| {
            script
                .use_delta
                .unwrap_or(nec_game::item_build::DEFAULT_USE_DELTA)
        };
        let uses = old
            .base_fields()
            .and_then(|fields| fields.uses)
            .unwrap_or(1);
        let remaining = (uses as f32 * step(source)).clamp(0.0, 1.0);
        if output.kind != "drainable" || step(output) <= 0.0 {
            return Err(refused("invalid unlit item"));
        }
        let item = item
            .with_uses((remaining / step(output)).round() as i32)
            .and_then(|it| it.with_favorite_state(old.favorite()))
            .ok_or(Reject::NotInSource)?;
        let edits = [ItemEdit {
            container: ContainerId::PlayerInventory { player: actor },
            remove: Some(job.item),
            insert: Some(item),
        }];
        let hands = self.hands_after_edits(actor, &edits);
        let profile = self
            .profile_write_with_hands(actor, &self.bodies[&actor], hands)
            .ok_or_else(|| refused("missing light owner profile"))?;
        let committed = self.inventory.commit_item_edits(&edits, vec![profile])?;
        self.send_medical_edits(actor, committed);
        self.publish_edited_hands(actor, hands);
        self.sync_carry_change(actor);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use nec_game::fixtures::store_with_failure_injection;
    use nec_proto::{PacketType, services::put_utf, timed_action::NetTimedAction};

    const ROOT: ContainerId = ContainerId::PlayerInventory { player: 1 };

    fn request(id: i32, lantern: bool, owner: u8) -> Vec<u8> {
        let mut bytes = vec![1, 1, 0, 0];
        put_utf(
            &mut bytes,
            if lantern {
                "ISHurricaneLanternExtinguish"
            } else {
                "ISLitCandleExtinguish"
            },
        );
        put_utf(&mut bytes, "");
        bytes.extend([0, 0, 0, 2, 1]);
        put_utf(&mut bytes, "character");
        bytes.extend([8, 0, 0, 0, 1]);
        put_utf(&mut bytes, "item");
        bytes.extend([6, 7, 0, owner]);
        bytes.extend(id.to_be_bytes());
        bytes
    }

    #[test]
    fn burning_item_stats_only_decrease_a_valid_owned_light() {
        let assets = nec_game::find_media_dir().unwrap();
        let data = nec_game::GameData::load(&assets, "Muldraugh, KY").unwrap();
        let (store, fail) = store_with_failure_injection(Box::new(nec_persist::MemoryStore::new()));
        let mut game = Game::new(data.inventory(store, 42));
        game.prepare_character(1, "light", 0, &[], &[], &[])
            .unwrap();
        game.player_ready(1, (10752.5, 9410.5, 0.0));
        game.slots.insert(1, 0);
        for (id, name) in [
            (22, "Base.CandleLit"),
            (23, "Base.Lantern_HurricaneLit"),
            (24, "Base.Candle"),
        ] {
            let reg = game.inventory.catalog().lookup(name).unwrap();
            let item = game
                .inventory
                .build_item(reg, id)
                .unwrap()
                .with_uses(100)
                .unwrap();
            game.inventory.insert_item(&ROOT, item).unwrap();
        }
        let stats = |id: i32, uses: i32, step: f32| {
            let mut packet = vec![7, 0, 0];
            packet.extend(id.to_be_bytes());
            packet.extend(10i32.to_be_bytes());
            packet.extend(uses.to_be_bytes());
            packet.extend((uses as f32 * step).to_be_bytes());
            packet.extend([0, 63, 128, 0, 0, 0, 0]);
            packet
        };
        let charge = |g: &mut Game, id| {
            g.own_inventory_item(1, &ROOT, id)
                .unwrap()
                .base_fields()
                .unwrap()
                .uses
                .unwrap()
        };
        let candle = stats(22, 98, 0.003);
        game.on_light_stats(2, &candle);
        game.on_light_stats(1, &stats(22, 98, 0.004));
        assert_eq!(charge(&mut game, 22), 100);
        fail();
        game.on_light_stats(1, &candle);
        assert_eq!(charge(&mut game, 22), 100);
        game.on_light_stats(1, &candle);
        game.on_light_stats(1, &stats(22, 100, 0.003));
        assert_eq!(charge(&mut game, 22), 97);
        let lantern = stats(23, 98, 0.007);
        game.on_light_stats(1, &lantern);
        assert_eq!(charge(&mut game, 23), 100);
        game.hands.insert(1, (24, 23));
        game.on_light_stats(1, &lantern);
        game.on_light_stats(1, &stats(24, 98, 0.003));
        assert_eq!(charge(&mut game, 23), 97);
        assert_eq!(charge(&mut game, 24), 100);
    }

    #[test]
    fn installed_lights_replace_in_hand_once_with_charge_and_favorite() {
        let assets = nec_game::find_media_dir().unwrap();
        let data = nec_game::GameData::load(&assets, "Muldraugh, KY").unwrap();
        let (store, fail) = store_with_failure_injection(Box::new(nec_persist::MemoryStore::new()));
        let mut game = Game::new(data.inventory(store, 42));
        game.prepare_character(1, "light", 0, &[], &[], &[])
            .unwrap();
        game.player_ready(1, (10752.5, 9410.5, 0.0));
        game.slots.insert(1, 0);
        let peer = "127.0.0.1:23456".parse().unwrap();
        for (i, name) in [
            "Candle",
            "Lantern_Hurricane",
            "Lantern_Hurricane_Copper",
            "Lantern_Hurricane_Forged",
            "Lantern_Hurricane_Silver",
            "Lantern_Hurricane_Gold",
        ]
        .iter()
        .enumerate()
        {
            let lantern = i > 0;
            let id = 600 + i as i32;
            let reg = game
                .inventory
                .catalog()
                .lookup(&format!("Base.{name}Lit"))
                .unwrap();
            let mut item = game
                .inventory
                .build_item(reg, id)
                .unwrap()
                .with_uses(61)
                .unwrap()
                .with_favorite()
                .unwrap();
            item.set_condition(7).unwrap();
            game.inventory.insert_item(&ROOT, item.clone()).unwrap();
            let hands = if lantern { (-1, id) } else { (id, -1) };
            game.hands.insert(1, hands);
            game.on_net_timed_action(peer, 1, &request(id, !lantern, 0));
            game.on_net_timed_action(peer, 1, &request(id, lantern, 5));
            assert!(game.timed.is_empty());
            game.outbox.clear();
            game.on_net_timed_action(peer, 1, &request(id, lantern, 0));
            assert_eq!(
                game.outbox[0].payload,
                NetTimedAction::accept(1, 1, 20).encode()
            );
            let end = game.timed[0].due_ms;
            game.outbox.clear();
            fail();
            game.finish_after_animals(end);
            assert!(game.outbox.is_empty());
            assert_eq!(game.hands[&1], hands);
            assert_eq!(game.own_inventory_item(1, &ROOT, id), Some(item));
            game.finish_after_animals(end + 100);
            let reply = if lantern {
                NetTimedAction::reject(1, 1)
            } else {
                NetTimedAction::done(1, 1)
            };
            assert_eq!(game.outbox.last().unwrap().payload, reply.encode());
            assert_eq!(
                game.outbox
                    .iter()
                    .filter(|p| p.kind == PacketType::ReplaceInventoryItemInContainer)
                    .count(),
                1
            );
            let (main, off) = game.hands[&1];
            let new_id = if lantern { off } else { main };
            assert_ne!(id, new_id);
            assert!(game.own_inventory_item(1, &ROOT, id).is_none());
            let new = game.own_inventory_item(1, &ROOT, new_id).unwrap();
            assert_eq!(
                game.inventory
                    .catalog()
                    .info(new.registry_id())
                    .unwrap()
                    .full_type,
                format!("Base.{name}")
            );
            assert_eq!(new.base_fields().unwrap().uses, Some(61));
            assert_eq!(new.condition(), Some(7));
            assert!(new.favorite());
            game.on_net_timed_action(peer, 1, &request(id, lantern, 0));
            assert!(game.timed.is_empty());
        }
    }
}
