use super::{clothing, wear_visual, worn_visual_payload, Armor, Game, ItemCatalog, PacketType, Target};
use nec_proto::{equip::VisualReport, lifecycle::merge_human_stains};
use std::net::SocketAddr;

impl Game {
    /// IsoPlayer.syncVisuals reports the local player's appearance after
    /// contact. Rebuild the observer packets from committed records.
    pub(in crate::game) fn on_visual_report(
        &mut self,
        peer: SocketAddr,
        actor: i16,
        kind: PacketType,
        payload: &[u8],
    ) {
        if self.dead.contains(&actor) || self.pending_player_deaths.contains_key(&actor) {
            return;
        }
        let hands = self.hands.get(&actor).copied().unwrap_or((-1, -1));
        let response = match kind {
            PacketType::HumanVisual => {
                let Some(saved) = self.visuals.get(&actor) else { return };
                let Some(skin) = merge_human_stains(saved, &payload[2..]) else { return };
                if *saved != skin {
                    let Some(body) = self.bodies.get(&actor) else { return };
                    let Some(write) = self.profile_write_with_visual(actor, body, hands, Some(&skin))
                    else { return };
                    match self.inventory.store_mut().commit_profile(write) {
                        Ok(Some(receipt)) => {
                            self.after_commit(receipt, move |game, result| {
                                match result {
                                    Ok(()) => {
                                        let mut packet = actor.to_be_bytes().to_vec();
                                        packet.extend_from_slice(&skin);
                                        game.visuals.insert(actor, skin);
                                        game.push(Target::Others(peer), kind, packet);
                                    }
                                    Err(error) => eprintln!("saving skin appearance: {error}"),
                                }
                            });
                            return;
                        }
                        Ok(None) => {}
                        Err(error) => {
                            eprintln!("queueing skin appearance: {error}");
                            return;
                        }
                    }
                    self.visuals.insert(actor, skin.clone());
                }
                let mut packet = actor.to_be_bytes().to_vec();
                packet.extend(skin);
                packet
            }
            PacketType::SyncVisuals => {
                let Ok(report) = VisualReport::decode(payload) else { return };
                let Some(mut armor) = Armor::read(self, actor) else { return };
                if armor.merge_stains(self.inventory.catalog(), hands.0, report).is_none() {
                    return;
                }
                if armor.changed() {
                    let worn = crate::game::saved_worn_indices(&armor.inventory.items, &armor.worn);
                    match self.inventory.queue_wear_refresh(actor, &armor.inventory, &worn) {
                        Ok(Some(receipt)) => {
                            self.begin_contact(actor, peer);
                            self.after_commit(receipt, move |game, result| {
                                match result {
                                    Ok(()) => {
                                        let response = worn_visual_payload(game, actor, &armor.inventory.items, &armor.worn);
                                        game.inventory.install_committed_wear(actor, armor.inventory.clone());
                                        armor.apply_committed(game, actor);
                                        game.push(Target::Others(peer), kind, response);
                                    }
                                    Err(error) => eprintln!("saving contact appearance: {error}"),
                                }
                            });
                            return;
                        }
                        Ok(None) => {
                            if armor.commit(self, actor, vec![]).is_err() {
                                return;
                            }
                        }
                        Err(error) => {
                            eprintln!("queueing contact appearance: {error:?}");
                            return;
                        }
                    }
                }
                worn_visual_payload(self, actor, &armor.inventory.items, &armor.worn)
            }
            _ => return,
        };
        self.push(Target::Others(peer), kind, response);
    }
}

impl Armor {
    // Order matches worn_visual_payload. Stage the whole report before
    // committing so a stale count cannot apply a partial change.
    fn merge_stains(&mut self, catalog: &ItemCatalog, primary: i32, report: VisualReport) -> Option<()> {
        let mut rows = report.worn.into_iter();
        for garment in &self.worn {
            let item = self.inventory.items.iter_mut().find(|it| it.id() == garment.item_id)?;
            let info = catalog.info(item.registry_id())?;
            let Some(mut visual) = wear_visual(item, info) else { continue };
            let row = rows.next()?;
            let mut changed = false;
            for (marks, incoming) in visual.arrays.iter_mut().zip([row.blood, row.dirt]) {
                for (i, value) in incoming.into_iter().enumerate() {
                    if value > marks.get(i).copied().unwrap_or(0) {
                        marks.resize(marks.len().max(18), 0);
                        marks[i] = value;
                        changed = true;
                    }
                }
            }
            if changed {
                item.set_visual(&visual)?;
                if let (Some(mut tail), Some((dirt, blood))) = (clothing(item, &info.script), row.levels) {
                    if dirt > tail.dirtyness.unwrap_or_default() {
                        tail.dirtyness = Some(dirt);
                    }
                    if blood > tail.blood_level.unwrap_or_default() {
                        tail.blood_level = Some(blood);
                    }
                    item.set_clothing_tail(&tail)?;
                }
                self.changed.insert(item.id());
            }
        }
        if rows.next().is_some() {
            return None;
        }
        if let Some((id, level)) = report.primary.filter(|(id, _)| *id == primary && *id != -1) {
            if let Some(item) = self.inventory.items.iter_mut().find(|it| it.id() == id) {
                if let Some(mut weapon) = item.weapon() {
                    if level > weapon.blood_level {
                        weapon.blood_level = level;
                        *item = item.with_weapon(&weapon)?;
                        self.changed.insert(id);
                    }
                }
            }
        }
        Some(())
    }
}
