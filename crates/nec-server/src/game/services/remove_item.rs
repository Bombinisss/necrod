use super::Game;
use nec_game::inventory::ItemEdit;
use nec_proto::inventory::ContainerId;

const HELP: &str = r#"Remove items from yourself. Removes all items of type if count set to 0. Use: /removeitem "module.item" count. Example: /removeitem Base.Axe 5"#;
const FAILED: &str = "Could not save inventory.";

impl Game {
    pub(in crate::game) fn remove_item_command(
        &mut self,
        caller: Option<i16>,
        line: &str,
    ) -> Option<String> {
        let line = line.trim().trim_start_matches('/');
        if !line
            .split_whitespace()
            .next()?
            .eq_ignore_ascii_case("removeitem")
        {
            return None;
        }
        let executor = match caller {
            Some(id) => {
                let name = &self.services.online.get(&id)?.username;
                if !self.has_capability(id, "EditItem") {
                    let line = if line.len() > 4096 {
                        "removeitem"
                    } else {
                        line
                    };
                    return Some(format!(
                        "Player \"{name}\" has not right to execute \"{line}\" command"
                    ));
                }
                name.clone()
            }
            None => "admin".to_owned(),
        };
        let args = nec_game::commands::split_words(line);
        let [_, kind, value] = args.as_slice() else {
            return Some(HELP.into());
        };
        let Some(count) = value
            .parse::<i32>()
            .ok()
            .filter(|_| value.bytes().all(|b| b.is_ascii_digit()))
        else {
            return Some(HELP.into());
        };
        if !kind.bytes().any(|b| b.is_ascii_alphabetic())
            || !kind
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
        {
            return Some(HELP.into());
        }
        let Some(id) = self.service_player(&executor).filter(|id| {
            self.services.online[id].username == executor
                && !self.dead.contains(id)
                && !self.pending_player_deaths.contains_key(id)
                && !self.delayed_exits.contains_key(id)
        }) else {
            return Some(format!("User {executor} not found."));
        };
        let removed = match self.remove_inventory_type(id, kind, count) {
            Ok(n) => n,
            Err(()) => return Some(FAILED.into()),
        };
        let message = format!("{executor} removed {removed} items {kind} from inventory");
        self.append_server_log("admin.log", &message);
        Some(message)
    }

    fn remove_inventory_type(&mut self, player: i16, kind: &str, count: i32) -> Result<i32, ()> {
        let mut edits = Vec::new();
        let mut removed = 0;
        let root = ContainerId::PlayerInventory { player };
        let mut pending = vec![(
            root.clone(),
            self.inventory.items_in(&root).map_err(|_| ())?,
        )];
        // RemoveAll only visits the root. RemoveOneOf searches direct matches
        // first, then each bag depth-first. Work is bounded by the inventory.
        while let Some((container, items)) = pending.pop() {
            let mut bags = Vec::new();
            for item in items {
                let Some(info) = self.inventory.catalog().info(item.registry_id()) else {
                    continue;
                };
                if info.full_type != kind && info.full_type.rsplit('.').next() != Some(kind) {
                    if count > 0 && info.script.kind == "container" {
                        if let Some(bag) = item.bag() {
                            bags.push((
                                ContainerId::InventoryContainer {
                                    player,
                                    world_item_id: item.id(),
                                },
                                bag.contents.items,
                            ));
                        }
                    }
                    continue;
                }
                let uses = item.base_fields().and_then(|b| b.uses).unwrap_or(1).max(1);
                let take = if count == 0 {
                    uses
                } else {
                    uses.min(count - removed)
                };
                let insert = if take < uses {
                    Some(item.with_uses(uses - take).ok_or(())?)
                } else {
                    None
                };
                edits.push(ItemEdit {
                    container: container.clone(),
                    remove: Some(item.id()),
                    insert,
                });
                removed += if count == 0 { 1 } else { take };
                if removed == count {
                    break;
                }
            }
            if removed == count {
                break;
            }
            pending.extend(bags.into_iter().rev());
        }
        if edits.is_empty() {
            return Ok(0);
        }
        let hands = self.hands_after_edits(player, &edits);
        let body = self.bodies.get(&player).ok_or(())?;
        let profile = self
            .profile_write_with_hands(player, body, hands)
            .ok_or(())?;
        let committed = self
            .inventory
            .commit_item_edits(&edits, vec![profile])
            .map_err(|_| ())?;
        let gone: Vec<_> = committed
            .iter()
            .filter(|e| e.insert.is_none())
            .filter_map(|e| e.remove)
            .collect();
        self.publish_consumed_worn(player, &gone);
        self.publish_edited_hands(player, hands);
        self.send_medical_edits(player, committed);
        Ok(removed)
    }
}
