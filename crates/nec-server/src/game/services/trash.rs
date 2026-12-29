use super::Game;
use nec_game::inventory::ItemEdit;
use nec_proto::inventory::{encode_remove_items, ContainerId};
use nec_proto::{table::Command, PacketType};

impl Game {
    // Stock ISInventoryPage gates the button. Also require the current option
    // here in case a confirmation dialog outlives an options reload.
    pub(in crate::game) fn empty_trash(&mut self, actor: i16, command: &Command) -> Option<()> {
        let x = command.integer("x")?;
        let y = command.integer("y")?;
        let z = i8::try_from(command.integer("z")?).ok()?;
        let index = i16::try_from(command.integer("index")?).ok()?;
        let at = (x, y, i32::from(z));
        let container = ContainerId::ObjectContainer {
            x,
            y,
            z,
            index,
            container_index: 0,
        };
        if !self.services.options.flag("TrashDeleteAll")
            || !self.near_site(actor, at, 2.5)
            || !self.services.house_container_allowed(actor, &container)
        {
            return None;
        }
        let square = self.site(at)?;
        let sprite = square
            .sprites
            .get(usize::try_from(index).ok()?)
            .copied()
            .or_else(|| {
                self.dynamic_object(at, i32::from(index))
                    .map(|(_, row)| row.visible_sprite())
            })?;
        if !self
            .map
            .as_ref()?
            .tiles()
            .containers_of(sprite)?
            .is_trash_can
        {
            return None;
        }
        self.clear_trash_contents(at, container)
    }

    fn clear_trash_contents(&mut self, at: (i32, i32, i32), container: ContainerId) -> Option<()> {
        let items = self.inventory.items_in(&container).ok()?;
        if items.is_empty() {
            return Some(());
        }
        let ids: Vec<_> = items.iter().map(|item| item.id()).collect();
        let edits: Vec<_> = ids
            .iter()
            .map(|&id| ItemEdit {
                container: container.clone(),
                remove: Some(id),
                insert: None,
            })
            .collect();
        self.inventory.apply_item_edits(&edits, vec![]).ok()?;
        for batch in ids.chunks(i16::MAX as usize) {
            self.announce_m8_square(
                at,
                PacketType::RemoveInventoryItemFromContainer,
                encode_remove_items(&container, batch),
            );
        }
        Some(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use nec_game::fixtures::{crate_id, plain, World};
    use nec_proto::table::Value;

    #[test]
    fn trash_clear_is_atomic_and_only_reports_committed_ids_once() {
        let mut world = World::new();
        let ids = [
            world.put_in_crate(1, plain(0, 0)),
            world.put_in_crate(1, plain(3, 0)),
        ];
        world.fail_next_store_commit();
        let mut game = Game::new(world.inventory);
        game.positions.insert(1, (11.5, 10.5, 0.0));
        game.positions.insert(2, (12.5, 10.5, 0.0));
        game.positions.insert(3, (150.5, 10.5, 0.0));
        let at = (11, 10, 0);
        let bin = crate_id(1);
        assert!(game.clear_trash_contents(at, bin.clone()).is_none());
        assert!(game.outbox.is_empty());
        assert_eq!(game.inventory.items_in(&bin).unwrap().len(), 2);
        game.clear_trash_contents(at, bin.clone()).unwrap();
        game.clear_trash_contents(at, bin.clone()).unwrap();
        assert!(game.inventory.items_in(&bin).unwrap().is_empty());
        assert_eq!(game.outbox.len(), 2);
        for id in [1, 2] {
            assert!(game
                .outbox
                .iter()
                .any(|m| m.target == crate::game::Target::Player(id)
                    && m.kind == PacketType::RemoveInventoryItemFromContainer
                    && m.payload == encode_remove_items(&bin, &ids)));
        }
    }

    #[test]
    fn trash_command_checks_real_tile_range_option_and_slot() {
        let assets = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
        let data = nec_game::GameData::load(&assets, "Muldraugh, KY").unwrap();
        let mut game = Game::new(data.inventory(Box::new(nec_persist::MemoryStore::new()), 19));
        game.set_world(data.world.clone());
        let bin = ContainerId::ObjectContainer {
            x: 10612,
            y: 9472,
            z: 0,
            index: 1,
            container_index: 0,
        };
        let item = game
            .inventory
            .build_item(game.inventory.catalog().lookup("Base.Pencil").unwrap(), 999)
            .unwrap();
        game.inventory.insert_item(&bin, item).unwrap();
        let request = |slot, index| {
            let command = Command {
                slot,
                module: "object".into(),
                verb: "emptyTrash".into(),
                args: [("x", 10612.0), ("y", 9472.0), ("z", 0.0), ("index", index)]
                    .into_iter()
                    .map(|(k, v)| (Value::Text(k.into()), Value::Number(v)))
                    .collect(),
            };
            let mut bytes = vec![slot];
            bytes.extend(command.encode_server());
            bytes
        };
        game.slots.insert(1, 0);
        let near = (10612.0, 9471.0, 0.0);
        game.positions.insert(1, near);
        game.setup_m7_options("", None, None).unwrap();
        assert!(game.public_options().contains(&("TrashDeleteAll", "false")));
        game.on_client_command(1, &request(0, 1.0));
        game.setup_m7_options("TrashDeleteAll=true", None, None)
            .unwrap();
        for (slot, index) in [(1, 1.0), (0, 0.0), (0, 1.5), (0, -1.0), (0, 65537.0)] {
            game.on_client_command(1, &request(slot, index));
        }
        game.positions.insert(1, (10640.0, 9463.0, 0.0));
        game.on_client_command(1, &request(0, 1.0));
        assert!(game.outbox.is_empty());
        assert!(game
            .inventory
            .items_in(&bin)
            .unwrap()
            .iter()
            .any(|item| item.id() == 999));
        game.positions.insert(1, near);
        game.on_client_command(1, &request(0, 1.0));
        assert!(game.inventory.items_in(&bin).unwrap().is_empty());
        assert_eq!(game.outbox.len(), 1);
    }
}
