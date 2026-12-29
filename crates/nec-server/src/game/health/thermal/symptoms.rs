use super::{Armor, Game, Target};
use nec_game::{
    inventory::{ItemEdit, Reject},
    thermal::RespiratoryEvent,
};
use nec_proto::{inventory::ContainerId, PacketType};

impl Game {
    pub(super) fn prepare_sneeze_muffler(
        &mut self,
        player: i16,
        armor: &Armor,
    ) -> Result<Option<ItemEdit>, Reject> {
        let (main, off) = self.hands.get(&player).copied().unwrap_or((-1, -1));
        let held = [main, off].into_iter().find_map(|id| {
            let item = armor.item(id)?;
            let info = self.inventory.catalog().info(item.registry_id())?;
            let item_name = info.full_type.rsplit('.').next().unwrap_or_default();
            let muffler = matches!(item_name, "Tissue" | "ToiletPaper")
                || info
                    .script
                    .tags
                    .iter()
                    .any(|tag| tag == "base:mufflesneeze");
            muffler.then_some((item, &info.script))
        });
        let Some((item, script)) = held else {
            return Ok(None);
        };
        let uses = item
            .base_fields()
            .and_then(|fields| fields.uses)
            .unwrap_or(1);
        if uses <= 0 {
            return Ok(None);
        }
        let consume = |catalog: &nec_game::inventory::ItemCatalog| {
            catalog.with_item_uses(&item, uses - 1)
                .ok_or(Reject::Unsupported("muffler uses"))
        };
        let insert = if uses > 1 {
            Some(consume(self.inventory.catalog())?)
        } else if let Some(replacement) = &script.replace_on_deplete {
            let replacement = self.inventory.catalog().lookup(replacement);
            let replacement = replacement.and_then(|registry| {
                let id = self.inventory.allocate_container_id();
                self.inventory.build_item(registry, id)
            });
            Some(replacement.map_or_else(|| consume(self.inventory.catalog()), Ok)?)
        } else if !script.disappear_on_use {
            Some(consume(self.inventory.catalog())?)
        } else {
            None
        };
        Ok(Some(ItemEdit {
            container: ContainerId::PlayerInventory { player },
            remove: Some(item.id()),
            insert,
        }))
    }

    pub(super) fn publish_respiratory_event(
        &mut self,
        player: i16,
        event: RespiratoryEvent,
        muffled: bool,
    ) {
        let mut payload = player.to_be_bytes().to_vec();
        payload.push(
            u8::from(event.cough)
                | (u8::from(muffled) << 1)
                | (u8::from(event.alternate_sneeze) << 2),
        );
        let observers: Vec<_> = self
            .remote_players
            .iter()
            .filter_map(|&(viewer, subject)| (subject == player).then_some(viewer))
            .collect();
        self.push(
            Target::Player(player),
            PacketType::SneezeCough,
            payload.clone(),
        );
        for viewer in observers {
            self.push(
                Target::Player(viewer),
                PacketType::SneezeCough,
                payload.clone(),
            );
        }
        if !muffled {
            self.emit_symptom_noise(player, event.cough);
        }
    }
}
