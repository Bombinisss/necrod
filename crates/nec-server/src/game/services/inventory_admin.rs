//! Stock inventory inspector and debug removal actions.
use super::{Game, Target};
use nec_game::inventory::ItemEdit;
use nec_proto::inventory::{self, ContainerId, StaffItem};
use nec_proto::item::ItemRecord;
use nec_proto::PacketType::{self, *};

impl Game {
    pub(crate) fn staff_inventory(&mut self, sender: i16, kind: PacketType, bytes: &[u8]) {
        let Some((_, capability)) = crate::packet_checks::privileged_packet(kind.id()) else {
            return;
        };
        if !self.has_capability(sender, capability) {
            return;
        }
        if kind == PlayerInventory {
            self.inspect_inventory(sender, bytes);
        } else if matches!(kind, DebugRemoveItem | RemoveInventoryItemFromContainer) {
            self.debug_remove_items(sender, bytes);
        } else if let Ok((player, action)) = inventory::decode_staff_item(kind, bytes) {
            self.edit_carried_item(sender, player, action);
        }
    }

    fn inspected_item(
        &mut self,
        player: i16,
        action: &StaffItem,
    ) -> Option<(ContainerId, ItemRecord)> {
        let root = ContainerId::PlayerInventory { player };
        let items = self.inventory.items_in(&root).ok()?;
        let mut pending = vec![(root, items)];
        while let Some((container, items)) = pending.pop() {
            let mut bags = Vec::new();
            for item in items {
                let info = self.inventory.catalog().info(item.registry_id())?;
                let found = match action {
                    StaffItem::TakeId { id, .. } | StaffItem::Remove(id) => item.id() == *id,
                    StaffItem::Update(new) => new.id() == item.id(),
                    StaffItem::TakeType { name, .. } => {
                        info.full_type == *name
                            || info.full_type.rsplit('.').next() == Some(name.as_str())
                    }
                };
                if found {
                    return Some((container, item));
                }
                if info.script.kind == "container" {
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
            }
            pending.extend(bags.into_iter().rev());
        }
        None
    }

    fn edit_carried_item(&mut self, sender: i16, player: i16, action: StaffItem) -> Option<()> {
        self.services
            .online
            .get(&self.connection_owner(player))
            .filter(|p| p.joined)?;
        if self.dead.contains(&player) || self.pending_player_deaths.contains_key(&player) {
            return None;
        }
        let (source, old) = self.inspected_item(player, &action)?;
        let mut edits = vec![ItemEdit {
            container: source.clone(),
            remove: Some(old.id()),
            insert: None,
        }];
        let mut recipient = None;
        match &action {
            StaffItem::TakeType { slot, .. } | StaffItem::TakeId { slot, .. } => {
                let caller = self.local_player(sender, *slot)?;
                if caller == player || self.dead.contains(&caller) {
                    return None;
                }
                // Stock type requests mint a fresh instance. An ID request
                // transfers the entire instance, including its current condition.
                let item = if matches!(action, StaffItem::TakeType { .. }) {
                    let id = self.inventory.allocate_container_id();
                    self.inventory.build_item(old.registry_id(), id)?
                } else {
                    old.clone()
                };
                edits.push(ItemEdit {
                    container: ContainerId::PlayerInventory { player: caller },
                    remove: None,
                    insert: Some(item),
                });
                recipient = Some(caller);
            }
            StaffItem::Update(item) => {
                if item.registry_id() != old.registry_id() {
                    return None;
                }
                edits[0].insert = Some(item.clone());
            }
            StaffItem::Remove(_) => {}
        }
        let hands = self.hands_after_edits(player, &edits);
        let profile = self.profile_write_with_hands(player, self.bodies.get(&player)?, hands)?;
        let committed = self
            .inventory
            .commit_item_edits(&edits, vec![profile])
            .ok()?;
        if let Some(caller) = recipient {
            let grant = &committed[1];
            self.push(
                Target::Player(caller),
                AddInventoryItemToContainer,
                inventory::encode_add_items(&grant.container, grant.insert.as_slice()),
            );
            self.sync_carry_change(caller);
        }
        if let Some(replacement) = &committed[0].insert {
            self.push(
                Target::Near,
                ReplaceInventoryItemInContainer,
                inventory::replace_item(&source, old.id(), replacement),
            );
        } else {
            self.publish_consumed_worn(player, &[old.id()]);
            self.publish_edited_hands(player, hands);
            let (target, packet) = if matches!(action, StaffItem::TakeType { .. }) {
                (Target::Near, SyncItemDelete)
            } else {
                (Target::Player(player), RemoveInventoryItemFromContainer)
            };
            self.push(
                target,
                packet,
                inventory::encode_remove_items(&source, &[old.id()]),
            );
        }
        self.refresh_attachment_models(player);
        self.sync_carry_change(player);
        Some(())
    }

    fn debug_remove_items(&mut self, sender: i16, bytes: &[u8]) -> Option<()> {
        let (container, ids) = inventory::decode_remove_items(bytes).ok()?;
        let mut available: std::collections::HashSet<_> = self
            .inventory
            .items_in(&container)
            .ok()?
            .into_iter()
            .map(|item| item.id())
            .collect();
        let mut missing = Vec::new();
        let mut edits = Vec::new();
        for id in &ids {
            if available.remove(id) {
                edits.push(ItemEdit {
                    container: container.clone(),
                    remove: Some(*id),
                    insert: None,
                });
            } else {
                missing.push(*id);
            }
        }
        if !edits.is_empty() {
            self.inventory.commit_item_edits(&edits, vec![]).ok()?;
        }
        let (x, y) = match &container {
            ContainerId::DeadBody { x, y, .. }
            | ContainerId::WorldObject { x, y, .. }
            | ContainerId::ObjectContainer { x, y, .. }
            | ContainerId::IsoObject { x, y, .. }
            | ContainerId::ObjectInVehicle { x, y, .. }
            | ContainerId::Vehicle { x, y, .. }
            | ContainerId::Floor { x, y, .. } => (*x, *y),
            _ => (0, 0),
        };
        for viewer in self.zombie_connections() {
            if self.connection_owner(viewer.id) != sender && viewer.in_range_of(x as f32, y as f32)
            {
                self.push(
                    Target::Player(viewer.id),
                    RemoveInventoryItemFromContainer,
                    bytes.to_vec(),
                );
            }
        }
        if !missing.is_empty() {
            let mut out = (missing.len() as i16).to_be_bytes().to_vec();
            for id in missing {
                out.extend(id.to_be_bytes());
            }
            self.push(
                Target::Player(sender),
                RemoveContestedItemsFromInventory,
                out,
            );
        }
        Some(())
    }
}

impl Game {
    fn inspect_inventory(&mut self, sender: i16, bytes: &[u8]) -> Option<()> {
        use nec_game::{condition, inventory::Inventory};
        use nec_persist::Key;
        use nec_proto::{health::SavedProfile, item::ItemContainerData};
        let mut reader = nec_proto::Reader::new(bytes);
        let id = reader.i16().ok()?;
        let username = reader.utf().ok()?;
        reader.finish().ok()?;
        let mut equipped = std::collections::HashSet::new();
        let (root, capacity) = if let Some(body) = self.bodies.get(&id) {
            let root = self.inventory.player_inventory(id)?;
            for item in &root.items {
                if self.craft_item_is_worn_or_equipped(id, item.id()) {
                    equipped.insert(item.id());
                }
            }
            (root, condition::carry_capacity(body))
        } else {
            // Stock falls back to the saved primary slot without joining the character.
            let store = self.inventory.store();
            let saved =
                SavedProfile::decode(&store.get(&Inventory::player_profile_key(&username, 0))?)
                    .ok()?;
            let root = ItemContainerData::decode(&store.get(&Key::PlayerInventory {
                username: username.clone(),
                slot: 0,
            })?)
            .ok()?;
            for (_, index) in self.inventory.stored_worn(&username, 0).unwrap_or_default() {
                if let Some(item) = root.items.get(index as usize) {
                    equipped.insert(item.id());
                }
            }
            equipped.extend(
                [saved.hands.0, saved.hands.1]
                    .into_iter()
                    .filter(|&id| id != -1),
            );
            // ServerPlayerDB loads a temporary IsoPlayer. No live update has
            // replaced IsoGameCharacter's initial maxWeight in this view.
            (root, 8)
        };
        let weight = self.inventory.carry_weight(
            &root.items,
            |id| equipped.contains(&id),
            self.health_rules.equipped_carry_multiplier,
        );
        let mut out = bytes.to_vec();
        let start = out.len();
        out.extend(0_i32.to_be_bytes());
        out.extend(weight.to_be_bytes());
        out.extend((capacity as f32).to_be_bytes());
        let count =
            write_inspection_rows(self.inventory.catalog(), &root, &equipped, -1, &mut out)?;
        out[start..start + 4].copy_from_slice(&count.to_be_bytes());
        self.push(Target::Player(sender), PlayerInventory, out);
        Some(())
    }
}

fn write_inspection_rows(
    catalog: &nec_game::inventory::ItemCatalog,
    container: &nec_proto::item::ItemContainerData,
    equipped: &std::collections::HashSet<i32>,
    parent: i32,
    out: &mut Vec<u8>,
) -> Option<i32> {
    use nec_proto::services::put_utf;
    // ItemContainer.getItems4Admin groups within one container, keeping the
    // first item's identity and insertion order. Bags and tools stay distinct.
    let mut groups = std::collections::HashMap::<i16, usize>::new();
    let mut rows: Vec<(&ItemRecord, i32)> = Vec::new();
    for item in &container.items {
        let reg = item.registry_id();
        let info = catalog.info(reg)?;
        // Stock HandWeapon sets its runtime item type, DrainableComboItem
        // does not. Two lighters therefore share a row in the 42.23 viewer.
        if !matches!(info.script.kind.as_str(), "weapon" | "container") {
            let index = *groups.entry(reg).or_insert(rows.len());
            if let Some(row) = rows.get_mut(index) {
                row.1 += 1;
                continue;
            }
        }
        rows.push((item, 1));
    }
    let mut total = rows.len() as i32;
    for (item, count) in rows {
        let info = catalog.info(item.registry_id())?;
        let (module, kind) = info.full_type.split_once('.')?;
        put_utf(out, module);
        put_utf(out, kind);
        out.extend(i64::from(item.id()).to_be_bytes());
        out.extend(i64::from(parent).to_be_bytes());
        out.push(u8::from(equipped.contains(&item.id())));
        let value = if info.script.kind == "drainable" {
            let uses = item.base_fields()?.uses.unwrap_or(1);
            uses as f32 / nec_game::item_build::full_uses(info.script.use_delta) as f32
        } else {
            f32::from(item.condition().unwrap_or(info.script.condition_max))
        };
        out.extend(value.to_be_bytes());
        out.extend(count.to_be_bytes());
        let category = match info.script.kind.as_str() {
            "drainable" => "IGUI_ItemCat_Drainable",
            "weapon" => "Weapon",
            "weaponpart" => "WeaponPart",
            "alarmclock" | "alarmclockclothing" => "AlarmClock",
            "container" => "Container",
            "clothing" => "Clothing",
            "food" => "Food",
            "literature" => "Literature",
            "key" => "Key",
            _ => "Item",
        };
        put_utf(out, category);
        // Existing Necrod saves can still carry a module-qualified bag type.
        let label = if parent == -1 {
            &container.kind
        } else {
            container.kind.rsplit('.').next().unwrap_or(&container.kind)
        };
        put_utf(out, label);
        out.push(0);
        if info.script.kind == "container" {
            if let Some(bag) = item.bag() {
                total += write_inspection_rows(catalog, &bag.contents, equipped, item.id(), out)?;
            }
        }
    }
    Some(total)
}
