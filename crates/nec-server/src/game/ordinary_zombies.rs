//! Durable ordinary-zombie records; runtime integration is separate.
use nec_game::zombies::OrdinarySnapshot;
use nec_persist::{Key,StoreWrite};
use serde::{Deserialize,Serialize};

pub(super) const POSE_PERIOD_MS: usize = 120_000;

#[derive(Serialize,Deserialize)]
pub(super) struct SavedOrdinary {
    pub identity: u64,
    pub packet: Vec<u8>,
    pub health: f32,
    // Legacy records contain inline JSON. Empty means the same durable
    // identity owns a separate appearance in the same transaction.
    pub appearance: Vec<u8>,
    pub building_key: Option<Vec<u8>>,
    // Keep the first item in its original field so existing saves still load.
    #[serde(default, skip_serializing_if="Option::is_none")]
    pub story_key: Option<Vec<u8>>,
    #[serde(default, skip_serializing_if="Vec::is_empty")]
    pub extra_story_keys: Vec<Vec<u8>>,
}

impl SavedOrdinary {
    fn appearance_key(identity: u64) -> Key {
        Key::Meta(format!("zombie:appearance:{identity}"))
    }

    pub(super) fn retire(identity: u64, writes: &mut Vec<StoreWrite>) {
        writes.push(StoreWrite::delete(Key::Meta(format!("zombie:ordinary:{identity}"))));
        writes.push(StoreWrite::delete(Self::appearance_key(identity)));
    }

    fn split(mut self) -> Result<[StoreWrite; 2], &'static str> {
        let appearance = std::mem::take(&mut self.appearance);
        if appearance.is_empty() { return Err("missing zombie appearance"); }
        Ok([self.write()?, StoreWrite::put(Self::appearance_key(self.identity), appearance)])
    }

    pub(super) fn snapshot(&self) -> OrdinarySnapshot {
        OrdinarySnapshot { identity:self.identity,packet:self.packet.clone(),health:self.health }
    }

    pub(super) fn write(&self) -> Result<StoreWrite,&'static str> {
        self.validate()?;
        Ok(StoreWrite::put(Key::Meta(format!("zombie:ordinary:{}",self.identity)),serde_json::to_vec(self).map_err(|_| "invalid ordinary zombie record")?))
    }

    pub(super) fn decode(bytes: &[u8]) -> Result<Self,&'static str> {
        let saved: Self=serde_json::from_slice(bytes).map_err(|_| "invalid ordinary zombie record")?;
        saved.validate()?;
        Ok(saved)
    }

    fn validate(&self) -> Result<(),&'static str> {
        let mut world=nec_game::zombies::ZombieWorld::new();
        world.restore_ordinary(&self.snapshot(),0)?;
        for key in self.building_key.iter().chain(&self.story_key).chain(&self.extra_story_keys) {
            nec_proto::item::ItemRecord::from_bytes(key.clone()).map_err(|_| "invalid saved zombie key")?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn ordinary_record_roundtrip_keeps_health_and_key_bytes() {
        let mut packet=nec_proto::zombie::ZombiePacket::new(7,1.5,2.5);
        packet.health=877;
        let key=nec_proto::item::ItemRecord::plain(1,900).into_bytes();
        let record=SavedOrdinary { identity:42,packet:packet.encode(),health:0.877123,appearance:vec![1,2,3],story_key:None,extra_story_keys:vec![],building_key:Some(key.clone()) };
        record.write().unwrap();
        let saved=SavedOrdinary::decode(&serde_json::to_vec(&record).unwrap()).unwrap();
        assert_eq!(saved.health,record.health);
        assert_eq!(saved.building_key,Some(key));
        assert_eq!(saved.appearance,vec![1,2,3]);
        let invalid=SavedOrdinary { identity:0,..saved };
        assert!(invalid.write().is_err());
    }
}

#[derive(Serialize,Deserialize)]
struct SavedAppearance {
    skin: [[u8;18];3],
    overlays: Vec<Vec<u8>>,
    garments: Vec<(String,Vec<u8>)>,
    hair: (Option<[u8;3]>,Option<String>,Option<String>),
    attachments: Vec<(String,String,u8)>,
}

pub(super) fn save_appearance(appearance: &nec_game::outfit_items::OutfitAppearance) -> Result<Vec<u8>,&'static str> {
    let visual = |visual: &nec_proto::classes::ItemVisual| { let mut bytes=Vec::new(); visual.write(&mut bytes); bytes };
    let saved=SavedAppearance {
        skin:appearance.marks.skin,
        overlays:appearance.marks.overlays.iter().map(visual).collect(),
        garments:appearance.garments.iter().map(|g| (g.stem.clone(),visual(&g.visual))).collect(),
        hair:(appearance.hair.color,appearance.hair.model.clone(),appearance.hair.beard.clone()),
        attachments:appearance.attachments.iter().map(|a| (a.location.clone(),a.full_type.clone(),a.condition)).collect(),
    };
    serde_json::to_vec(&saved).map_err(|_| "invalid zombie appearance")
}

pub(super) fn load_appearance(bytes: &[u8]) -> Result<nec_game::outfit_items::OutfitAppearance,&'static str> {
    use nec_game::outfit_items::{OutfitAppearance,OutfitGarment,OutfitAttachment};
    let saved: SavedAppearance=serde_json::from_slice(bytes).map_err(|_| "invalid zombie appearance")?;
    let read=|bytes: &[u8]| nec_proto::classes::ItemVisual::decode(bytes).map_err(|_| "invalid saved garment visual");
    Ok(OutfitAppearance {
        marks:nec_proto::lifecycle::HumanVisualMarks { skin:saved.skin, overlays:saved.overlays.iter().map(|v| read(v)).collect::<Result<_,_>>()? },
        garments:saved.garments.into_iter().map(|(stem,v)| Ok(OutfitGarment { stem,visual:read(&v)? })).collect::<Result<_,&'static str>>()?,
        hair:nec_proto::lifecycle::OutfitHair { color:saved.hair.0,model:saved.hair.1,beard:saved.hair.2 },
        attachments:saved.attachments.into_iter().map(|(location,full_type,condition)| OutfitAttachment { location,full_type,condition }).collect(),
    })
}

#[cfg(test)]
mod appearance_tests {
    use super::*;
    #[test]
    fn appearance_roundtrip_preserves_choices_and_rejects_corruption() {
        let mut appearance=nec_game::outfit_items::OutfitAppearance::default();
        appearance.marks.skin[1][5]=123;
        appearance.hair.model=Some("TestHair".into());
        appearance.attachments.push(nec_game::outfit_items::OutfitAttachment { location:"Back".into(),full_type:"Base.Axe".into(),condition:73 });
        let bytes=save_appearance(&appearance).unwrap();
        let restored=load_appearance(&bytes).unwrap();
        assert_eq!(restored.marks.skin,appearance.marks.skin);
        assert_eq!(restored.hair.model,appearance.hair.model);
        assert_eq!(restored.attachments[0].condition,73);
        assert!(load_appearance(&[1,2,3]).is_err());
    }
}

/// Only durable identities survive between ticks. Never retain a packet or
/// a prepared write across a retirement, a hit or an explicit world save.
#[derive(Default)]
pub(super) struct Checkpoint {
    ids: Vec<u64>,
    cursor: usize,
    started: u64,
}

impl super::Game {
    pub(super) fn ordinary_record_write(
        &self,
        packet: &nec_proto::zombie::ZombiePacket,
    ) -> Result<StoreWrite, &'static str> {
        self.ordinary_record_with_story_keys(packet, self.story_keys.get(&packet.id).map_or(&[], Vec::as_slice))
    }

    pub(super) fn ordinary_record_with_story_keys(
        &self,
        packet: &nec_proto::zombie::ZombiePacket,
        keys: &[nec_proto::item::ItemRecord],
    ) -> Result<StoreWrite, &'static str> {
        let mut record = self.ordinary_record(packet, keys)?;
        // Single-row route and story updates can reuse a saved appearance.
        // Retain inline data if it changed before the next checkpoint.
        if self.inventory.store().get(&SavedOrdinary::appearance_key(record.identity)).as_ref()
            == Some(&record.appearance) {
            record.appearance.clear();
        }
        record.write()
    }

    fn ordinary_record(
        &self,
        packet: &nec_proto::zombie::ZombiePacket,
        keys: &[nec_proto::item::ItemRecord],
    ) -> Result<SavedOrdinary, &'static str> {
        let id = packet.id;
        let identity = self.zombies.ordinary_identity(id).ok_or("missing zombie identity")?;
        let health = self.zombies.health(id).ok_or("missing zombie health")?;
        let appearance = &self.zombie_appearances.get(&id).ok_or("missing zombie appearance")?.1;
        let record = SavedOrdinary {
            identity,
            packet: packet.encode(),
            health,
            appearance: save_appearance(appearance)?,
            story_key: keys.first().map(|key| key.as_bytes().to_vec()),
            extra_story_keys: keys.iter().skip(1).map(|key| key.as_bytes().to_vec()).collect(),
            building_key: self.zombie_keys.get(&id).map(|key| key.as_bytes().to_vec()),
        };
        Ok(record)
    }

    pub(super) fn commit_population_batch(
        &mut self,
        packets: Vec<nec_proto::zombie::ZombiePacket>,
        writes: Vec<StoreWrite>,
    ) -> Result<usize, &'static str> {
        let count = packets.len();
        self.commit_population_with(packets, writes, |game, writes| {
            game.inventory.store_mut().commit(&writes).map_err(|_| "ordinary spawn save failed")?;
            Ok(count)
        })
    }

    /// Keep a building decision and its living population in one save.
    /// No client may see a new identity before the enclosing commit succeeds.
    pub(super) fn commit_population_with<T>(
        &mut self,
        packets: Vec<nec_proto::zombie::ZombiePacket>,
        mut writes: Vec<StoreWrite>,
        commit: impl FnOnce(&mut Self, Vec<StoreWrite>) -> Result<T, &'static str>,
    ) -> Result<T, &'static str> {
        if packets.is_empty() {
            return commit(self, writes);
        }
        let counter=Key::Meta("zombie:next-identity".into());
        let mut next: u64=match self.inventory.store().get(&counter) {
            Some(bytes)=>serde_json::from_slice(&bytes).map_err(|_| "invalid zombie identity counter")?,
            None=>0,
        };
        let mut ids=std::collections::HashSet::new();
        for packet in &packets {
            if packet.id<0 || self.zombies.contains(packet.id) || !ids.insert(packet.id) || packet.reanimated_body.is_some() { return Err("invalid ordinary spawn batch"); }
        }
        let mut bindings=Vec::new();
        let mut ring_updates = Vec::new();
        for packet in &packets {
            let upgraded = self.stage_zombie_car_key(packet, &mut writes)?;
            let building_key = upgraded.as_ref().map(|(_, item)| item)
                .or_else(|| self.zombie_keys.get(&packet.id))
                .map(|item| item.as_bytes().to_vec());
            if let Some((car, ring)) = upgraded {
                ring_updates.push((packet.id, car, ring));
            }
            next=next.checked_add(1).ok_or("zombie identities exhausted")?;
            self.ensure_zombie_appearance(packet.id,packet.outfit_id);
            let record=SavedOrdinary { identity:next,packet:packet.encode(),health:f32::from(packet.health)/nec_proto::zombie::HEALTH_SCALE,
                appearance:save_appearance(&self.zombie_appearances.get(&packet.id).ok_or("spawn appearance missing")?.1)?,
                story_key:self.story_keys.get(&packet.id).and_then(|v| v.first()).map(|item| item.as_bytes().to_vec()),
                extra_story_keys:self.story_keys.get(&packet.id).into_iter().flatten().skip(1).map(|item| item.as_bytes().to_vec()).collect(),
                building_key };
            writes.extend(record.split()?);
            bindings.push((packet.id,next));
        }
        writes.push(StoreWrite::put(counter,serde_json::to_vec(&next).map_err(|_| "invalid zombie identity counter")?));
        let result = commit(self, writes).inspect_err(|_| {
            for id in ids {
                self.zombie_appearances.remove(&id);
                self.zombie_keys.remove(&id);
                self.story_keys.remove(&id);
            }
        })?;
        for (actor, car, ring) in ring_updates {
            self.publish_vehicle_key_claim(car);
            self.zombie_keys.insert(actor, ring);
        }
        for packet in packets { self.zombies.insert(packet); }
        for (id,identity) in bindings { self.zombies.bind_ordinary_identity(id,identity)?; }
        Ok(result)
    }

    pub fn load_ordinary_zombies(&mut self) -> Result<usize,std::io::Error> {
        self.restore_ordinary_zombies().map_err(std::io::Error::other)
    }

    pub(super) fn trim_zombie_population(
        &mut self,
        now: u64,
        connections: &[nec_game::zombie_owner::Connection],
    ) {
        let threshold = usize::from(self.sandbox.population_timing.trim_threshold);
        if threshold == 0 {
            self.zombie_trim_relays.clear();
            return;
        }
        if now < self.next_zombie_trim_ms {
            return;
        }
        // Stock dedicated rolls one chance in three per candidate on its 10 Hz scheduler.
        self.next_zombie_trim_ms = now.saturating_add(100);
        let mut relays = std::mem::take(&mut self.zombie_trim_relays);
        if self.zombies.len() <= threshold {
            return;
        }
        let mut rng = nec_game::loot::Rng::new(self.zombie_seed ^ now.rotate_left(17));
        let mut selected = std::collections::BTreeSet::new();
        for connection in connections.iter().filter(|connection| connection.fully_connected) {
            let owned = self.zombies.owned_by(connection.id);
            let mut relayed = relays.remove(&connection.id).unwrap_or_default();
            relayed.retain(|id| {
                self.zombies.zombie(*id).is_some_and(|zombie| {
                    zombie.owner.is_some_and(|owner| owner != connection.id)
                        && connection.in_range_of(zombie.x, zombie.y)
                })
            });
            let mut excess = (owned.len() + relayed.len()).saturating_sub(threshold);
            let radius_squared = connection.relevant_radius().powi(2);
            for id in owned.into_iter().chain(relayed) {
                if excess == 0 {
                    break;
                }
                let Some(zombie) = self.zombies.zombie(id) else { continue };
                let Some(packet) = self.zombies.packet(id) else { continue };
                if rng.below(3) != 0
                    || zombie.reanimated_player || zombie.dead || zombie.target.is_some()
                    || packet.target.as_ref().is_some_and(|target| target.target >= 0)
                    || self.zombie_death_pending(id)
                {
                    continue;
                }
                if connections.iter().flat_map(|other| &other.players).any(|player| {
                    (player.x - zombie.x).powi(2) + (player.y - zombie.y).powi(2) <= radius_squared
                }) {
                    continue;
                }
                let z = packet.current_position().2;
                let at = (zombie.x.floor() as i32, zombie.y.floor() as i32, i32::from(z));
                let enclosure = self.thermal_enclosure([at.0, at.1, at.2]);
                if enclosure.room || enclosure.roof || (enclosure.known_square && self.built_roof_above(at)) {
                    continue;
                }
                // Stock applies each connection's quota before deleting the chosen zombies.
                // A shared candidate can satisfy both quotas, but is retired only once.
                // ZombieCountOptimiser counts selections before deduplicating removals.
                self.zombie_cull_selections += 1;
                selected.insert(id);
                excess -= 1;
            }
        }
        if selected.is_empty() {
            return;
        }
        let ids: Vec<_> = selected.into_iter().collect();
        if let Err(error) = self.retire_removed_ordinary_zombies(&ids) {
            eprintln!("zombie trimming pending: {error}");
            return;
        }
        let events = self.zombies.remove_many(&ids, connections);
        for id in ids {
            self.zombie_appearances.remove(&id);
            self.zombie_keys.remove(&id);
            self.story_keys.remove(&id);
        }
        self.push_zombie_events(events);
    }

    pub(super) fn stage_ordinary_zombies(&self, writes: &mut Vec<StoreWrite>) -> Result<(), &'static str> {
        self.stage_ordinary_ids(self.zombies.ordinary_ids(), writes)
    }

    fn stage_ordinary_ids(
        &self,
        ids: impl IntoIterator<Item = i16>,
        writes: &mut Vec<StoreWrite>,
    ) -> Result<(), &'static str> {
        for id in ids {
            let packet = self.zombies.packet(id).ok_or("ordinary zombie packet missing")?;
            let keys = self.story_keys.get(&id).map_or(&[][..], Vec::as_slice);
            // Compare against accepted RAM state. A failed submission cannot
            // mark a row clean, and disk retries stay with the ordered writer.
            for write in self.ordinary_record(packet, keys)?.split()? {
                if self.inventory.store().get(&write.key) != write.value {
                    writes.push(write);
                }
            }
        }
        Ok(())
    }

    fn save_live_ordinary(&mut self, identities: &[u64]) -> Result<(), &'static str> {
        let live = identities.iter().filter_map(|&identity| {
            let id = self.zombies.ordinary_online_id(identity)?;
            (!self.zombies.zombie(id)?.dead).then_some(id)
        });
        let mut writes = Vec::new();
        self.stage_ordinary_ids(live, &mut writes)?;
        if !writes.is_empty() {
            self.inventory.store_mut().schedule_snapshot(writes)
                .map_err(|_| "ordinary checkpoint save failed")?;
        }
        Ok(())
    }

    pub(super) fn save_pending_ordinary(&mut self) {
        // Bound each pass even if a large horde unloads together.
        // Removal drops the durable ID. Retry reads the latest state.
        let ids: Vec<_> = self.zombies.pending_ordinary().take(256).collect();
        if ids.is_empty() { return; }
        match self.save_live_ordinary(&ids) {
            Ok(()) => self.zombies.acknowledge_ordinary(&ids),
            Err(error) => eprintln!("ordinary unload or burn pending: {error}"),
        }
    }

    pub(super) fn checkpoint_ordinary_zombies(&mut self, now: u64) {
        if now<self.next_ordinary_checkpoint_ms { return; }
        let checkpoint = &mut self.ordinary_checkpoint;
        if checkpoint.cursor == checkpoint.ids.len() {
            checkpoint.started = now;
            checkpoint.cursor = 0;
            checkpoint.ids.clear();
            checkpoint.ids.extend(self.zombies.ordinary_ids().into_iter()
                .filter_map(|id| self.zombies.ordinary_identity(id)));
            // Keep each slice adjacent in SQLite's text-key order so that
            // unrelated slices don't keep dirtying the same leaf pages.
            if checkpoint.ids.len() > 256 {
                checkpoint.ids.sort_by_cached_key(|id| id.to_string());
            }
        }
        let count = checkpoint.ids.len();
        let slices = count.div_ceil(256).clamp(1, 32);
        let start = checkpoint.cursor;
        let size = count.div_ceil(slices);
        let end = (start + size).min(count);
        // Only the redundant background snapshot changes cadence. Linked
        // actions, cell unload, world saves and shutdown bypass this timer.
        let period = if count == 0 { 1_000 } else { POSE_PERIOD_MS };
        let delay = if end == count { period } else { end * period / count };
        let due = checkpoint.started.saturating_add(delay as u64);
        let ids = checkpoint.ids[start..end].to_vec();
        if let Err(error) = self.save_live_ordinary(&ids) {
            self.next_ordinary_checkpoint_ms = now.saturating_add(100);
            eprintln!("ordinary zombie checkpoint pending: {error}");
            return;
        }
        self.ordinary_checkpoint.cursor = end;
        self.next_ordinary_checkpoint_ms = due;
    }

    pub(super) fn retry_spawn_zombie_removals(&mut self, now: u64) {
        if self.pending_spawn_removals.is_empty() || now<self.next_spawn_removal_retry_ms { return; }
        self.pending_spawn_removals.retain(|&(id,generation)| self.zombies.incarnation(id)==Some(generation));
        let ids: Vec<_>=self.pending_spawn_removals.iter().map(|&(id,_)| id).filter(|id| !self.zombie_death_pending(*id)).collect();
        if self.retire_removed_ordinary_zombies(&ids).is_err() {
            self.next_spawn_removal_retry_ms=now.saturating_add(1000);
            return;
        }
        let connections=self.zombie_connections();
        let events=self.zombies.remove_many(&ids,&connections);
        for id in ids {
            self.zombie_appearances.remove(&id);
            self.zombie_keys.remove(&id);
            self.story_keys.remove(&id);
            self.pending_spawn_removals.retain(|&(pending,_)| pending!=id);
        }
        self.push_zombie_events(events);
    }

    pub(super) fn retire_removed_ordinary_zombies(&mut self, ids: &[i16]) -> Result<(),&'static str> {
        self.retire_ordinary_with_writes(ids, Vec::new())
    }

    pub(super) fn retire_ordinary_with_writes(&mut self, ids: &[i16], mut writes: Vec<StoreWrite>) -> Result<(), &'static str> {
        let mut raised = None;
        for &id in ids {
            if let Some(identity)=self.zombies.ordinary_identity(id) {
                SavedOrdinary::retire(identity, &mut writes);
                writes.extend(self.projectile_zombie_death_writes(id)?);
            } else if let Some(next) = raised.as_ref().unwrap_or(&self.reanimations).remove_raised(id) {
                raised = Some(next);
                writes.extend(self.projectile_zombie_death_writes(id)?);
            }
        }
        if let Some(next) = &raised { writes.extend(self.reanimation_write(next)); }
        if !writes.is_empty() { self.inventory.store_mut().commit(&writes).map_err(|_| "ordinary zombie removal save failed")?; }
        if let Some(next) = raised { self.reanimations = next; }
        Ok(())
    }

    pub(super) fn take_saved_zombie_health(&mut self, id: i16, loss: f32) -> Option<(f32,f32,i8,bool)> {
        if !loss.is_finite() || loss<0.0 { return None; }
        let health=self.zombies.health(id)?;
        if self.zombies.ordinary_identity(id).is_some() {
            if loss>=health {
                let packet=self.zombies.packet(id)?;
                let state=self.zombies.zombie(id)?;
                // Corpse creation commits live-record retirement before removal.
                return Some((state.x,state.y,packet.current_position().2,true));
            }
            let saved=self.ordinary_zombie_health_write(id,health-loss)
                .and_then(|write| self.inventory.store_mut().commit(&write.into_iter().collect::<Vec<_>>()).map_err(|_| "ordinary zombie damage save failed"));
            if let Err(error)=saved { eprintln!("zombie {id} damage pending: {error}"); return None; }
        }
        self.zombies.take_health(id,loss)
    }

    pub(super) fn ordinary_zombie_health_write(&self, id: i16, health: f32) -> Result<Option<StoreWrite>,&'static str> {
        let Some(identity)=self.zombies.ordinary_identity(id) else { return Ok(None); };
        let bytes=self.inventory.store().get(&Key::Meta(format!("zombie:ordinary:{identity}"))).ok_or("saved ordinary zombie missing")?;
        let mut record=SavedOrdinary::decode(&bytes)?;
        if record.identity != identity { return Err("ordinary zombie identity changed"); }
        let mut packet=self.zombies.packet(id).ok_or("zombie unavailable")?.clone();
        packet.health=((health * nec_proto::zombie::HEALTH_SCALE) as i16).max(1);
        record.packet=packet.encode();
        record.health=health;
        Ok(Some(record.write()?))
    }

    pub(super) fn save_ordinary_zombie(&mut self, id: i16) -> Result<u64,&'static str> {
        let packet=self.zombies.packet(id).ok_or("zombie missing")?.clone();
        if packet.reanimated_body.is_some() { return Err("not an ordinary zombie"); }
        let health=self.zombies.health(id).ok_or("zombie unavailable")?;
        self.ensure_zombie_appearance(id,packet.outfit_id);
        let appearance=save_appearance(&self.zombie_appearances.get(&id).ok_or("zombie appearance missing")?.1)?;
        let counter=Key::Meta("zombie:next-identity".into());
        let existing=self.zombies.ordinary_identity(id);
        let identity=match existing {
            Some(identity)=>identity,
            None=> {
                let previous: u64=match self.inventory.store().get(&counter) {
                    Some(bytes)=>serde_json::from_slice(&bytes).map_err(|_| "invalid zombie identity counter")?,
                    None=>0,
                };
                previous.checked_add(1).ok_or("zombie identities exhausted")?
            }
        };
        let record=SavedOrdinary { identity,packet:packet.encode(),health,appearance,
            story_key:self.story_keys.get(&id).and_then(|v| v.first()).map(|item| item.as_bytes().to_vec()),
            extra_story_keys:self.story_keys.get(&id).into_iter().flatten().skip(1).map(|item| item.as_bytes().to_vec()).collect(),
            building_key:self.zombie_keys.get(&id).map(|item| item.as_bytes().to_vec()) };
        let mut writes=Vec::from(record.split()?);
        if existing.is_none() { writes.push(StoreWrite::put(counter,serde_json::to_vec(&identity).map_err(|_| "invalid zombie identity")?)); }
        self.inventory.store_mut().commit(&writes).map_err(|_| "ordinary zombie save failed")?;
        self.zombies.bind_ordinary_identity(id,identity)?;
        Ok(identity)
    }

    pub(super) fn restore_ordinary_zombies(&mut self) -> Result<usize,&'static str> {
        if self.zombies.has_ordinary_zombies() { return Err("restore ordinary zombies before spawning"); }
        let entries=self.inventory.store().meta_entries("zombie:ordinary:").map_err(|_| "cannot read ordinary zombies")?;
        let counter: u64=match self.inventory.store().get(&Key::Meta("zombie:next-identity".into())) {
            Some(bytes)=>serde_json::from_slice(&bytes).map_err(|_| "invalid zombie identity counter")?,
            None=>0,
        };
        let mut staged=Vec::new();
        let mut world = self.zombies.clone();
        let mut available_ids = 0..=i16::MAX;
        for (key,bytes) in entries {
            let record=SavedOrdinary::decode(&bytes)?;
            if record.identity>counter { return Err("zombie identity counter behind saved records"); }
            if key != format!("zombie:ordinary:{}",record.identity) { return Err("ordinary zombie identity mismatch"); }
            let id = available_ids
                .find(|&id| !world.contains(id))
                .ok_or("too many saved zombies")?;
            let appearance = if record.appearance.is_empty() {
                let bytes = self.inventory.store().get(&SavedOrdinary::appearance_key(record.identity))
                    .ok_or("missing saved zombie appearance")?;
                load_appearance(&bytes)?
            } else {
                load_appearance(&record.appearance)?
            };
            let key=record.building_key.as_ref().map(|bytes| nec_proto::item::ItemRecord::from_bytes(bytes.clone()).map_err(|_| "invalid zombie key")).transpose()?;
            world.restore_ordinary(&record.snapshot(),id)?;
            let outfit=world.packet(id).ok_or("restored zombie missing")?.outfit_id & !0x8000;
            let story=record.story_key.into_iter().chain(record.extra_story_keys).map(nec_proto::item::ItemRecord::from_bytes).collect::<Result<Vec<_>,_>>().map_err(|_| "invalid story key")?;
            staged.push((id,outfit,appearance,key,story));
        }
        let marker_entries=self.inventory.store().meta_entries("zombie:spawned-chunk:").map_err(|_| "cannot read saved zombie chunks")?;
        let mut chunks=Vec::new();
        for (key,bytes) in marker_entries {
            let suffix=key.strip_prefix("zombie:spawned-chunk:").ok_or("invalid saved zombie chunk")?;
            let (x,y)=suffix.split_once(',').ok_or("invalid saved zombie chunk")?;
            let at=(x.parse::<i32>().map_err(|_| "invalid saved zombie chunk")?,y.parse::<i32>().map_err(|_| "invalid saved zombie chunk")?);
            if bytes != [1] { return Err("invalid saved zombie chunk marker"); }
            chunks.push(at);
        }
        let count=staged.len();
        self.zombies=world;
        self.spawned_chunks.extend(chunks);
        for (id,outfit,appearance,key,story) in staged {
            if !story.is_empty() { self.story_keys.insert(id,story); }
            self.zombie_appearances.insert(id,(outfit,appearance));
            if let Some(key)=key { self.zombie_keys.insert(id,key); }
        }
        Ok(count)
    }
}

#[cfg(test)]
mod persistence_tests {
    use super::*;
    const PERIOD: u64 = POSE_PERIOD_MS as u64;

    #[test]
    fn abrupt_exit_recovers_last_pose_damage_and_retirement_as_a_whole() {
        use nec_game::zombie_owner::Connection;
        use nec_proto::zombie::ZombiePacket;
        const CHILD: &str = "NEC_TEST_POSE_REOPEN_PARENT";
        let parent = std::env::var(CHILD).ok().map(|s| s.parse::<u32>().unwrap());
        let path = std::env::temp_dir().join(format!("pose-reopen-{}-{}.db",
            parent.unwrap_or_else(std::process::id), PERIOD));
        let data = nec_game::GameData::load(&nec_game::find_media_dir().unwrap(), "Muldraugh, KY").unwrap();
        let open = || crate::game::Game::new(data.inventory(
            Box::new(nec_persist::SqliteStore::open_server(&path).unwrap()), 29));
        let seconds = PERIOD / 1000;
        if parent.is_some() {
            let mut game = open();
            let packets = (0..3).map(|id| {
                let mut packet = ZombiePacket::new(id, 10.0, 20.0);
                packet.health = 1000;
                packet
            }).collect();
            game.commit_population_batch(packets, vec![]).unwrap();
            let conns = [Connection::at(1, 13, 30.0, 20.0)];
            game.zombies.tick(1000, &conns);
            game.checkpoint_ordinary_zombies(1000);
            for t in 1..2 * seconds {
                let updates = (0..3).map(|id| {
                    let mut packet = ZombiePacket::new(id, 10.0 + t as f32 * 0.125, 20.0);
                    packet.health = 1000;
                    packet
                }).collect();
                game.zombies.simulation(1, updates, false, &conns);
                game.checkpoint_ordinary_zombies(1000 + t * 1000);
            }
            game.take_saved_zombie_health(1, 0.25).unwrap();
            game.retire_removed_ordinary_zombies(&[2]).unwrap();
            game.zombies.remove(2, &[]);
            // Drain accepted transactions without staging a world save. The
            // last uncheckpointed movement must still be in simulation only.
            game.inventory.store_mut().flush().unwrap();
            assert_eq!(game.zombies.packet(0).unwrap().x, 10.0 + (2 * seconds - 1) as f32 * 0.125);
            std::process::exit(73);
        }
        assert!(!path.exists());
        let result = std::process::Command::new(std::env::current_exe().unwrap())
            .arg("abrupt_exit_recovers_last_pose_damage_and_retirement_as_a_whole")
            .env(CHILD, std::process::id().to_string()).status().unwrap();
        assert_eq!(result.code(), Some(73));
        let mut game = open();
        assert_eq!(game.restore_ordinary_zombies().unwrap(), 2);
        let id = game.zombies.ordinary_online_id(1).unwrap();
        let hit = game.zombies.ordinary_online_id(2).unwrap();
        let restored = game.zombies.packet(id).unwrap().x;
        let last = 10.0 + (2 * seconds - 1) as f32 * 0.125;
        assert_eq!(restored, 10.0 + seconds as f32 * 0.125);
        assert_eq!(game.zombies.packet(hit).unwrap().x, last);
        assert_eq!(game.zombies.health(hit), Some(0.75));
        assert_eq!(game.zombies.ordinary_online_id(3), None);
        assert_eq!(game.inventory.store().get(&SavedOrdinary::appearance_key(3)), None);
        println!("pose-recovery period_s={seconds} last_x={last} restored_x={restored} rollback_tiles={} rollback_s={}", last-restored,seconds-1);
        drop(game);
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn movement_coalesces_across_handoffs_but_damage_and_region_unload_bypass_the_timer() {
        use nec_game::zombie_owner::Connection;
        use nec_proto::zombie::ZombiePacket;
        let data = nec_game::GameData::load(&nec_game::find_media_dir().unwrap(), "Muldraugh, KY").unwrap();
        let (store, fail) = nec_game::fixtures::store_with_failure_injection(Box::new(nec_persist::MemoryStore::new()));
        let mut game = crate::game::Game::new(data.inventory(store, 29));
        let mut packet = ZombiePacket::new(7, 10.5, 20.5);
        packet.health = 1000;
        game.commit_population_batch(vec![packet.clone()], vec![]).unwrap();
        let conns = [Connection::at(1, 6, 11.0, 20.0)];
        let saved = |game: &crate::game::Game| {
            let bytes = game.inventory.store().meta("zombie:ordinary:1").unwrap();
            SavedOrdinary::decode(&bytes).unwrap()
        };
        game.zombies.tick(1000, &conns);
        game.checkpoint_ordinary_zombies(1000);
        let initial = saved(&game);
        for x in [11.5, 12.5, 13.5] {
            packet.x = x;
            game.zombies.simulation(1, vec![packet.clone()], false, &conns);
            assert_eq!(game.zombies.packet(7).unwrap().x, x);
        }
        game.checkpoint_ordinary_zombies(1000 + PERIOD - 1);
        assert_eq!(saved(&game).packet, initial.packet);
        game.checkpoint_ordinary_zombies(1000 + PERIOD);
        assert_eq!(saved(&game).packet, game.zombies.packet(7).unwrap().encode());
        game.take_saved_zombie_health(7, 0.125).unwrap();
        assert_eq!(saved(&game).health, 0.875);
        packet.x = 14.5;
        game.zombies.simulation(1, vec![packet.clone()], false, &conns);
        game.loaded_server_cells.insert((0, 0));
        game.zombies.connection_gone(1, 15000 + PERIOD);
        game.save_pending_ordinary();
        assert_eq!(game.zombies.pending_ordinary().count(), 0);
        let conns = [Connection::at(2, 6, 12.0, 20.0)];
        game.zombies.tick(16000 + PERIOD, &conns);
        packet.x = 15.5;
        game.zombies.simulation(2, vec![packet], false, &conns);
        game.save_pending_ordinary();
        assert_eq!(game.zombies.owner_of(7), Some(2));
        assert_ne!(saved(&game).packet, game.zombies.packet(7).unwrap().encode());
        fail();
        game.update_loaded_server_cells();
        assert_eq!(game.zombies.pending_ordinary().count(), 1);
        game.save_pending_ordinary();
        assert_eq!(game.zombies.pending_ordinary().count(), 0);
        assert_eq!(game.zombies.packet(7).unwrap().x, 15.5);
        assert_eq!(saved(&game).packet, game.zombies.packet(7).unwrap().encode());
        assert_eq!(game.next_ordinary_checkpoint_ms, 1000 + 2 * PERIOD);
        let mut reopened = crate::game::Game::new(game.inventory);
        assert_eq!(reopened.restore_ordinary_zombies().unwrap(), 1);
        let id = reopened.zombies.ordinary_online_id(1).unwrap();
        assert_eq!(reopened.zombies.packet(id).unwrap().x, 15.5);
        assert_eq!(reopened.zombies.health(id), Some(0.875));
    }

    #[test]
    fn large_checkpoint_slices_use_current_state_and_never_resurrect_retired_ids() {
        let data = nec_game::GameData::load(&nec_game::find_media_dir().unwrap(), "Muldraugh, KY").unwrap();
        let (store, fail) = nec_game::fixtures::store_with_failure_injection(Box::new(nec_persist::MemoryStore::new()));
        let mut game = crate::game::Game::new(data.inventory(store, 29));
        let packets = (0..512).map(|id| {
            let mut packet = nec_proto::zombie::ZombiePacket::new(id, 10.5, 20.5);
            packet.health = 1000;
            packet
        }).collect();
        game.commit_population_batch(packets, vec![]).unwrap();
        for id in 0..512 {
            game.zombies.take_health(id, 0.125);
        }
        let health = |game: &crate::game::Game, identity| {
            let bytes = game.inventory.store().meta(&format!("zombie:ordinary:{identity}"))?;
            Some(SavedOrdinary::decode(&bytes).unwrap().health)
        };
        game.checkpoint_ordinary_zombies(1000);
        assert_eq!(game.next_ordinary_checkpoint_ms, 1000 + PERIOD / 2);
        assert_eq!((1..=512).filter(|&i| health(&game, i)==Some(0.875)).count(), 256);
        let gone = game.ordinary_checkpoint.ids[256];
        let id = game.zombies.ordinary_online_id(gone).unwrap();
        let packet = game.zombies.packet(id).unwrap().clone();
        game.retire_removed_ordinary_zombies(&[id]).unwrap();
        game.zombies.remove(id, &[]);
        game.commit_population_batch(vec![packet], vec![]).unwrap();
        let replacement = game.zombies.ordinary_identity(id).unwrap();
        assert_ne!(replacement, gone);
        let changed = game.ordinary_checkpoint.ids[257];
        let live = game.zombies.ordinary_online_id(changed).unwrap();
        game.zombies.take_health(live, 0.25);
        let mut explicit = vec![];
        game.stage_ordinary_zombies(&mut explicit).unwrap();
        assert!(explicit.iter().any(|w| w.key == Key::Meta(format!("zombie:ordinary:{changed}"))));
        game.checkpoint_ordinary_zombies(1000 + PERIOD / 2);
        assert_eq!(health(&game, gone), None);
        assert_eq!(health(&game, changed), Some(0.625));
        assert_eq!(health(&game, replacement), game.zombies.health(id));
        assert_eq!(game.next_ordinary_checkpoint_ms, 1000 + PERIOD);
        for id in 0..512 { game.zombies.take_health(id, 0.125); }
        fail();
        game.checkpoint_ordinary_zombies(1000 + PERIOD);
        game.checkpoint_ordinary_zombies(1100 + PERIOD);
        game.checkpoint_ordinary_zombies(1000 + 2 * PERIOD);
        game.checkpoint_ordinary_zombies(1000 + 2 * PERIOD + PERIOD / 2);
        let mut staged = vec![];
        game.stage_ordinary_zombies(&mut staged).unwrap();
        assert!(staged.is_empty());
    }

    #[test]
    fn split_checkpoint_migrates_inline_and_reopens_without_rewriting_stationary_rows() {
        let path = std::env::temp_dir().join(format!("necrod-split-{}-{}.db",
            std::process::id(), std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()));
        let data = nec_game::GameData::load(&nec_game::find_media_dir().unwrap(), "Muldraugh, KY").unwrap();
        let open = || crate::game::Game::new(data.inventory(
            Box::new(nec_persist::SqliteStore::open_server(&path).unwrap()), 29));
        let mut game = open();
        let mut packet = nec_proto::zombie::ZombiePacket::new(0, 10.5, 20.5);
        packet.health = 1000;
        let appearance = save_appearance(&Default::default()).unwrap();
        let legacy = SavedOrdinary { identity: 1, packet: packet.encode(), health: 1.0,
            appearance: appearance.clone(), story_key: None, extra_story_keys: vec![], building_key: None };
        game.inventory.store_mut().commit(&[legacy.write().unwrap(),
            StoreWrite::put(Key::Meta("zombie:next-identity".into()), b"1".to_vec())]).unwrap();
        assert_eq!(game.restore_ordinary_zombies().unwrap(), 1);
        let skin = SavedOrdinary::appearance_key(1);
        let main = Key::Meta("zombie:ordinary:1".into());
        game.checkpoint_ordinary_zombies(1000);
        assert_eq!(game.inventory.store().get(&skin), Some(appearance));
        let mut staged = Vec::new();
        game.stage_ordinary_zombies(&mut staged).unwrap();
        assert!(staged.is_empty());
        game.zombie_appearances.get_mut(&0).unwrap().1.hair.model = Some("TestHair".into());
        game.stage_ordinary_zombies(&mut staged).unwrap();
        assert_eq!(staged.len(), 1);
        assert_eq!(staged[0].key, skin);
        game.checkpoint_ordinary_zombies(1000 + PERIOD);
        game.zombies.take_health(0, 0.125);
        staged.clear();
        game.stage_ordinary_zombies(&mut staged).unwrap();
        assert_eq!(staged.len(), 1);
        assert_eq!(staged[0].key, main);
        game.checkpoint_ordinary_zombies(1000 + 2 * PERIOD);
        game.inventory.store_mut().flush().unwrap();
        drop(game);
        let mut game = open();
        assert_eq!(game.restore_ordinary_zombies().unwrap(), 1);
        assert_eq!(game.zombies.health(0), Some(0.875));
        assert_eq!(game.zombie_appearances[&0].1.hair.model.as_deref(), Some("TestHair"));
        game.retire_removed_ordinary_zombies(&[0]).unwrap();
        drop(game);
        let game = open();
        assert_eq!(game.inventory.store().get(&skin), None);
        assert_eq!(game.inventory.store().get(&main), None);
        drop(game);
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn ordinary_restore_preserves_an_already_restored_reanimation() {
        use nec_proto::zombie::{BodyId, ZombiePacket};

        let mut game = crate::game::tests::game();
        let mut ordinary = ZombiePacket::new(7, 31.0, 32.0);
        ordinary.health = 1000;
        game.zombies.insert(ordinary);
        let identity = game.save_ordinary_zombie(7).unwrap();
        let mut game = crate::game::Game::new(game.inventory);
        let mut raised = ZombiePacket::new(0, 11.0, 12.0);
        raised.reanimated_body = Some(BodyId {
            id: 21,
            type_index: nec_proto::lifecycle::DEAD_BODY_TYPE,
        });
        game.zombies.insert(raised.clone());
        let mut awakened = raised.clone();
        awakened.id = 1;
        awakened.reanimated_body.as_mut().unwrap().id = 22;
        game.zombies.insert(awakened.clone());
        game.zombies.zombie_mut(1).unwrap().reanimated_player = false;
        assert_eq!(game.restore_ordinary_zombies(), Ok(1));
        assert_eq!(game.zombies.packet(0), Some(&raised));
        assert_eq!(game.zombies.packet(1), Some(&awakened));
        assert!(!game.zombies.zombie(1).unwrap().reanimated_player);
        assert_eq!(game.zombies.ordinary_identity(2), Some(identity));
        assert!(game.restore_ordinary_zombies().is_err());
    }

    #[test]
    fn trim_considers_owned_zombies_before_relayed_zombies() {
        use nec_game::zombie_owner::Connection;
        use nec_proto::zombie::ZombiePacket;

        let mut game = crate::game::tests::game();
        let connections = [Connection::at(1, 6, 0.0, 0.0), Connection::at(2, 6, 0.0, 0.0)];
        for (id, owner) in [(1, 2), (2, 1)] {
            game.zombies.insert(ZombiePacket::new(id, 31.0, 31.0));
            game.zombies.zombie_mut(id).unwrap().owner = Some(owner);
        }
        game.zombie_trim_relays.entry(1).or_default().extend([1, 2]);
        game.sandbox.population_timing.trim_threshold = 1;
        let now = (0u64..10_000)
            .find(|now| {
                let mut rng = nec_game::loot::Rng::new(game.zombie_seed ^ now.rotate_left(17));
                rng.below(3) == 0 && rng.below(3) == 0
            })
            .unwrap();
        game.trim_zombie_population(now, &connections);
        assert!(game.zombies.contains(1));
        assert!(!game.zombies.contains(2));

        // A previously relayed zombie has left the connection's range.
        game.zombies.insert(ZombiePacket::new(3, 41.0, 0.0));
        game.zombies.zombie_mut(3).unwrap().owner = Some(2);
        game.zombie_trim_relays.entry(1).or_default().extend([1, 3]);
        let next = (now + 100..).find(|tick| {
            nec_game::loot::Rng::new(game.zombie_seed ^ tick.rotate_left(17)).below(3) == 0
        }).unwrap();
        game.trim_zombie_population(next, &connections[..1]);
        assert!(game.zombies.contains(1));
        assert!(game.zombies.contains(3));
    }

    #[test]
    fn trim_can_charge_one_shared_zombie_to_both_connection_budgets() {
        use nec_game::zombie_owner::Connection;
        use nec_proto::zombie::ZombiePacket;

        let mut game = crate::game::tests::game();
        let connections = [1, 2, 3, 4].map(|id| Connection::at(id, 6, 0.0, 0.0));
        for (id, x, y) in [(1, 31.0, 31.0), (2, -31.0, -31.0)] {
            game.zombies.insert(ZombiePacket::new(id, x, y));
            game.zombies.zombie_mut(id).unwrap().owner = Some(id + 2);
        }
        for observer in [1, 2] {
            game.zombie_trim_relays.entry(observer).or_default().extend([1, 2]);
        }
        game.sandbox.population_timing.trim_threshold = 1;
        let now = (0u64..10_000)
            .find(|now| {
                let mut rng = nec_game::loot::Rng::new(game.zombie_seed ^ now.rotate_left(17));
                rng.below(3) == 0 && rng.below(3) == 0
            })
            .unwrap();
        game.trim_zombie_population(now, &connections);
        assert_eq!(game.zombie_cull_selections, 2);
        assert!(!game.zombies.contains(1));
        assert!(game.zombies.contains(2));
    }

    #[test]
    fn trim_respects_connection_budget_and_protects_nearby_targeted_and_reanimated_zombies() {
        use nec_game::zombie_owner::Connection;
        use nec_proto::zombie::ZombiePacket;

        let mut game = crate::game::tests::game();
        let connections = [Connection::at(1, 6, 0.0, 0.0), Connection::at(2, 6, 12.0, 31.0)];
        for (id, x, y) in [(1, 10.0, 0.0), (2, 31.0, 31.0), (3, -31.0, -31.0),
            (4, -31.0, -30.0), (5, -31.0, -29.0)]
        {
            let mut packet = ZombiePacket::new(id, x, y);
            packet.health = 1000;
            if id == 3 {
                packet.target = Some(nec_proto::zombie::TargetBlock {
                    target: 1,
                    time_since_seen_flesh: 0,
                    sm_param_target_angle: 0,
                });
            }
            game.zombies.insert(packet);
            game.zombies.zombie_mut(id).unwrap().owner = Some(1);
        }
        game.zombies.zombie_mut(4).unwrap().reanimated_player = true;
        let identity = game.save_ordinary_zombie(5).unwrap();
        let key = Key::Meta(format!("zombie:ordinary:{identity}"));
        game.sandbox.population_timing.trim_threshold = 0;
        game.trim_zombie_population(0, &connections);
        assert_eq!(game.zombies.len(), 5);
        game.sandbox.population_timing.trim_threshold = 5;
        game.trim_zombie_population(100, &connections);
        assert_eq!(game.zombies.len(), 5);

        game.sandbox.population_timing.trim_threshold = 1;
        for now in (200..10_000).step_by(100) {
            game.trim_zombie_population(now, &connections);
            if !game.zombies.contains(5) {
                break;
            }
        }
        for id in 1..=4 {
            assert!(game.zombies.contains(id), "protected zombie {id}");
        }
        assert!(!game.zombies.contains(5));
        assert!(game.inventory.store().get(&key).is_none());
        assert!(game.outbox.iter().any(|message| {
            message.target == crate::game::Target::Player(1)
                && message.kind == nec_proto::PacketType::ZombieDeleteOnClient
        }));
    }

    #[test]
    fn stale_spawn_removal_retry_cannot_remove_reused_online_id() {
        let mut game=crate::game::tests::game();
        let packet=nec_proto::zombie::ZombiePacket::new(7,10.0,20.0);
        game.zombies.insert(packet.clone());
        let generation=game.zombies.incarnation(7).unwrap();
        game.pending_spawn_removals.insert((7,generation));
        game.zombies.kill(7);
        game.zombies.insert(packet);
        game.retry_spawn_zombie_removals(0);
        assert!(game.zombies.contains(7));
        assert!(game.pending_spawn_removals.is_empty());
    }

    #[test]
    fn ordinary_save_failure_does_not_allocate_identity_and_retry_restores() {
        let media=nec_game::find_media_dir().unwrap();
        let data=nec_game::GameData::load(&media,"Muldraugh, KY").unwrap();
        let (store,fail)=nec_game::fixtures::store_with_failure_injection(Box::new(nec_persist::MemoryStore::new()));
        let mut game=crate::game::Game::new(data.inventory(store,29));
        let mut packet=nec_proto::zombie::ZombiePacket::new(7,10.5,20.5);
        packet.health=1000;
        game.zombies.insert(packet);
        game.zombies.take_health(7,0.123456);
        let health=game.zombies.health(7).unwrap();
        fail();
        assert!(game.save_ordinary_zombie(7).is_err());
        assert_eq!(game.zombies.ordinary_identity(7),None);
        assert!(game.inventory.store().get(&Key::Meta("zombie:next-identity".into())).is_none());
        assert_eq!(game.save_ordinary_zombie(7).unwrap(),1);
        fail();
        assert!(game.take_saved_zombie_health(7,0.1).is_none());
        assert_eq!(game.zombies.health(7),Some(health));
        game.take_saved_zombie_health(7,0.1).unwrap();
        let health=game.zombies.health(7).unwrap();
        assert!(game.take_saved_zombie_health(7,10.0).unwrap().3);
        assert_eq!(game.zombies.health(7),Some(health));
        game.zombie_appearances.get_mut(&7).unwrap().1.hair.model=Some("CheckpointHair".into());
        let record_key=Key::Meta("zombie:ordinary:1".into());
        let before=game.inventory.store().get(&record_key).unwrap();
        fail();
        game.checkpoint_ordinary_zombies(1000);
        assert_eq!(game.inventory.store().get(&record_key),Some(before));
        game.checkpoint_ordinary_zombies(1000 + PERIOD);
        let mut game=crate::game::Game::new(game.inventory);
        let counter=Key::Meta("zombie:next-identity".into());
        game.inventory.store_mut().commit(&[StoreWrite::put(counter.clone(),b"0".to_vec())]).unwrap();
        assert!(game.restore_ordinary_zombies().is_err());
        assert!(game.zombies.is_empty());
        game.inventory.store_mut().commit(&[StoreWrite::put(counter,b"1".to_vec())]).unwrap();
        assert_eq!(game.restore_ordinary_zombies().unwrap(),1);
        assert_eq!(game.zombies.ordinary_identity(0),Some(1));
        assert_eq!(game.zombies.health(0),Some(health));
        assert_eq!(game.zombie_appearances[&0].1.hair.model.as_deref(),Some("CheckpointHair"));
        let mut packet=game.zombies.packet(0).unwrap().clone();
        packet.id=5;
        fail();
        assert!(game.commit_ordinary_spawn_batch(vec![packet.clone()],(10,20),None).is_err());
        assert_eq!(game.zombies.len(),1);
        let chunk=Key::Meta("zombie:spawned-chunk:10,20".into());
        assert!(game.inventory.store().get(&chunk).is_none());
        assert_eq!(game.commit_ordinary_spawn_batch(vec![packet],(10,20),None).unwrap(),1);
        assert_eq!(game.zombies.len(),2);
        assert!(game.commit_ordinary_spawn_batch(Vec::new(),(10,20),None).is_err());
        assert!(game.inventory.store().get(&chunk).is_some());
        game.commit_ordinary_spawn_batch(Vec::new(),(11,20),None).unwrap();
        let mut game=crate::game::Game::new(game.inventory);
        assert_eq!(game.restore_ordinary_zombies().unwrap(),2);
        assert!(game.spawned_chunks.contains(&(10,20)));
        assert!(game.spawned_chunks.contains(&(11,20)));
        fail();
        assert_eq!(game.player_spawned_at(99,2,Some((10,20,11,21)), None),0);
        assert_eq!(game.zombies.len(),2);
        assert!(!game.pending_spawn_removals.is_empty());
        game.skew_ms+=1001;
        game.tick();
        assert!(game.zombies.is_empty());
        assert!(game.pending_spawn_removals.is_empty());
        let mut game=crate::game::Game::new(game.inventory);
        assert_eq!(game.restore_ordinary_zombies().unwrap(),0);
        assert!(game.spawned_chunks.contains(&(10,20)));
        game.inventory.store_mut().commit(&[StoreWrite::put(Key::Meta("zombie:spawned-chunk:broken".into()),vec![1])]).unwrap();
        let mut game=crate::game::Game::new(game.inventory);
        assert!(game.restore_ordinary_zombies().is_err());
        assert!(game.zombies.is_empty());
        assert!(game.spawned_chunks.is_empty());
    }
}
