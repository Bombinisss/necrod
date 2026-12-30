use super::{Game, Target};
use nec_game::{condition::random_unit, inventory::Inventory};
use nec_persist::{Key, StoreWrite};
use nec_proto::{
    health::ZOMBIE_INFECTION,
    item::{saved_order, ItemContainerData},
    lifecycle::{DeadBody, DEAD_BODY_TYPE},
    reanimation::{self, Entity, Entry, Origin, Phase},
    zombie::{BodyId, ZombiePacket},
    PacketType,
};
use std::collections::{BTreeMap, HashMap};

mod fake_dead;

// IsoDeadBody.isDead filters zombie packets by numeric character ID for this long,
// including when the corpse belonged to a player.
const RECENT_CORPSE_HOURS: f64 = 0.1;
const SAVE_KEY: &str = "m6:reanimated_players";
// Stock 42.22.2 index for worlds without the outfit assets loaded.
const STOCK_REANIMATED_OUTFIT: u32 = 0x261;

#[derive(Clone, Default)]
pub(super) struct Reanimations {
    entries: BTreeMap<i16, Entry>,
    live: HashMap<i16, i16>,
    dead_players: HashMap<i16, (i16, [f32; 3])>,
    recent_player_deaths: HashMap<i16, f64>,
}

impl Reanimations {
    pub(super) fn cancel_waiting(&self, source: i16) -> Option<Self> {
        if !matches!(self.entries.get(&source)?.phase, Phase::Waiting) {
            return None;
        }
        let mut next = self.clone();
        next.entries.remove(&source);
        Some(next)
    }

    pub(super) fn load(inventory: &Inventory) -> Self {
        let Some(bytes) = inventory.store().meta(SAVE_KEY) else {
            return Self::default();
        };
        reanimation::decode(&bytes)
            .map(|entries| Self {
                entries,
                ..Self::default()
            })
            .unwrap_or_else(|error| {
                eprintln!("could not restore reanimated players: {error}");
                Self::default()
            })
    }

    pub(super) fn dead_position(&self, player: i16) -> Option<([f32; 3], Option<i16>)> {
        let (corpse, at) = self.dead_players.get(&player)?;
        let zombie = self
            .live
            .iter()
            .find_map(|(id, source)| (*corpse == *source).then_some(*id));
        Some((*at, zombie))
    }

    pub(super) fn leave(&mut self, player: i16) {
        self.dead_players.remove(&player);
    }

    pub(super) fn has_dead_players(&self) -> bool {
        !self.dead_players.is_empty()
    }

    pub(super) fn dead_ids(&self) -> impl Iterator<Item = i16> + '_ {
        self.dead_players.keys().copied()
    }

    pub(super) fn next_slot(&self, occupied: impl Iterator<Item = u16>) -> Option<u16> {
        let mut used: std::collections::HashSet<_> = occupied.collect();
        for entry in self.entries.values() {
            if let Phase::Raised(entity) = &entry.phase {
                used.insert(entity.outfit_slot);
            }
        }
        (1..=32767).find(|slot| !used.contains(slot))
    }

    pub(super) fn write(&self) -> StoreWrite {
        StoreWrite::put(
            Key::Meta(SAVE_KEY.into()),
            reanimation::encode(&self.entries),
        )
    }

    pub(super) fn death_item_set(
        &self,
        zombie: i16,
    ) -> Option<(
        ItemContainerData,
        nec_proto::lifecycle::CorpseLinks<i16>,
        Vec<u8>,
    )> {
        let entry = self.entries.get(self.live.get(&zombie)?)?;
        let Phase::Raised(entity) = &entry.phase else {
            return None;
        };
        let saved = saved_order(&entity.inventory.items);
        let links = std::array::from_fn(|index| {
            entity.links[index]
                .iter()
                .filter_map(|(location, id)| {
                    let position = saved.iter().position(|item| item.id() == *id)?;
                    Some((location.clone(), i16::try_from(position).ok()?))
                })
                .collect()
        });
        Some((entity.inventory.clone(), links, entry.origin.visual.clone()))
    }

    pub(super) fn remove_raised(&self, zombie: i16) -> Option<Self> {
        let id = *self.live.get(&zombie)?;
        let mut next = self.clone();
        next.live.remove(&zombie);
        next.entries.remove(&id);
        Some(next)
    }

    /// A corpse ID remains stable when the raised zombie receives a new
    /// runtime ID on restart.
    pub(super) fn source_of(&self, zombie: i16) -> Option<i16> {
        self.live.get(&zombie).copied()
    }

    pub(super) fn raised_for_source(&self, source: i16) -> Option<i16> {
        self.live.iter().find_map(|(&id, &body)| (body == source).then_some(id))
    }

    /// Stage a raised zombie's latest packet with an impact marker in the
    /// same store transaction; do not change the live record until it commits.
    pub(super) fn with_packet(&self, zombie: i16, packet: ZombiePacket) -> Option<Self> {
        let mut next = self.clone();
        let source = *next.live.get(&zombie)?;
        let Phase::Raised(entity) = &mut next.entries.get_mut(&source)?.phase else { return None; };
        entity.packet = packet;
        Some(next)
    }
}

impl Game {
    pub(super) fn reanimation_deadline(&mut self, target: i16) -> f32 {
        if !self.health_sync.contains_key(&target) {
            return -1.0;
        }
        let eligible = match self.sandbox.transmission {
            3 => true,
            4 => false,
            _ => self.bodies.get(&target).is_some_and(|body| {
                body.condition.stats[ZOMBIE_INFECTION] >= 0.001
                    && body.condition.body.parts.iter().any(|part| part.infected)
            }),
        };
        if !eligible {
            return -1.0;
        }
        let pick = f64::from(random_unit(&mut self.bite_rng));
        (self.world_age
            + match self.sandbox.reanimate {
                2 => pick / 120.0,
                3 => pick / 60.0,
                4 => pick * 12.0,
                5 => 48.0 + pick * 24.0,
                6 => 168.0 + pick * 168.0,
                _ => 0.0,
            }) as f32
    }

    pub(super) fn reanimation_for_death(
        &self,
        target: i16,
        body: &DeadBody<'_>,
    ) -> Option<Reanimations> {
        // Keep a connected victim eligible for relevance and its own reanimated
        // zombie. Never persist a session's ID across a restart.
        if body.reanimate_time <= 0.0 && !self.health_sync.contains_key(&target) {
            return None;
        }
        let mut next = self.reanimations.clone();
        next.dead_players
            .insert(target, (body.object_id.0, body.position));
        next.recent_player_deaths
            .insert(target, self.world_age + RECENT_CORPSE_HOURS);
        if body.reanimate_time > 0.0 {
            next.entries.insert(
                body.object_id.0,
                Entry {
                    origin: Origin {
                        position: body.position,
                        angle: body.angle,
                        deadline: body.reanimate_time,
                        female: body.female,
                        visual: body.visual.to_vec(),
                    },
                    phase: Phase::Waiting,
                },
            );
        }
        Some(next)
    }

    pub(super) fn reanimation_write(&self, reanimations: &Reanimations) -> Vec<StoreWrite> {
        vec![reanimations.write(), self.world_age_write()]
    }

    pub(crate) fn player_zombie_descriptors(&self) -> Vec<u8> {
        let mut descriptors: Vec<_> = self
            .reanimations
            .entries
            .values()
            .filter_map(|entry| {
                let Phase::Raised(entity) = &entry.phase else {
                    return None;
                };
                (entity.outfit_slot != 0).then(|| self.reanimated_descriptor(entry, entity))
            })
            .collect();
        descriptors.extend(self.corpse_drags.values().map(|drag| drag.descriptor.clone()));
        let mut out = (descriptors.len() as i16).to_be_bytes().to_vec();
        for descriptor in descriptors {
            out.extend(descriptor);
        }
        out
    }

    pub(super) fn reanimated_descriptor(&self, entry: &Entry, entity: &Entity) -> Vec<u8> {
        reanimation::descriptor(entry, entity, |item| {
            let mut visual = item.visual().or_else(|| {
                let info = self.inventory.catalog().info(item.registry_id())?;
                super::health::wear_visual(item, info)
            })?;
            visual.tint.get_or_insert([255; 3]);
            Some(visual)
        })
    }

    pub(super) fn next_reanimated_zombie_id(&mut self, previous: Option<i16>) -> Option<i16> {
        for _ in 0..=i16::MAX {
            self.next_zombie_id = if self.next_zombie_id == i16::MAX {
                0
            } else {
                self.next_zombie_id + 1
            };
            let candidate = self.next_zombie_id;
            if Some(candidate) != previous
                && !self.zombies.contains(candidate)
                && !self.names.contains_key(&candidate)
                && !self
                    .reanimations
                    .recent_player_deaths
                    .contains_key(&candidate)
            {
                return Some(candidate);
            }
        }
        None
    }

    pub(super) fn update_reanimations(&mut self) {
        self.advance_reanimations(None);
    }

    // A native debug request targets exactly one existing body. Stage the
    // descriptor in the same commit that retires it, never a separate timer.
    pub(super) fn raise_editor_body(
        &mut self,
        id: i16,
        body: &nec_proto::lifecycle::SavedHumanCorpse<'_>,
    ) -> bool {
        if self.zombies.len() >= nec_game::zombies::MAX_LIVE_ZOMBIES
            || self.reanimations.raised_for_source(id).is_some()
        {
            return false;
        }
        let origin = Origin {
            position: body.position,
            angle: body.angle,
            deadline: self.world_age as f32,
            female: body.female,
            visual: body.visual.to_vec(),
        };
        self.advance_reanimations(Some((id, origin, body.crawling, body.fall_on_front)));
        self.reanimations.raised_for_source(id).is_some()
    }

    fn advance_reanimations(&mut self, forced: Option<(i16, Origin, bool, bool)>) {
        self.reanimations
            .recent_player_deaths
            .retain(|_, until| *until > self.world_age);
        let forced_pose = forced.as_ref().map(|(_, _, crawl, front)| (*crawl, *front));
        let pending: Vec<_> = if let Some((id, origin, _, _)) = forced {
            vec![(id, origin)]
        } else {
            self.reanimations
                .entries
                .iter()
                .filter_map(|(&id, entry)| {
                    matches!(entry.phase, Phase::Waiting)
                        .then_some((id, &entry.origin))
                        .filter(|(_, origin)| f64::from(origin.deadline) <= self.world_age)
                        .map(|(id, origin)| (id, origin.clone()))
                })
                .collect()
        };
        for (body_id, origin) in pending {
            let Some(id) = self.next_reanimated_zombie_id(None) else {
                break;
            };
            let Some(slot) = self.reanimations.next_slot(self.corpse_drags.values().map(|drag| drag.slot)) else {
                break;
            };
            let [x, y, z] = origin.position;
            let at = [x, y, z].map(|coordinate| coordinate.floor() as i32);
            let Some((square, inventory, links)) =
                self.inventory
                    .corpse_at(at[0], at[1], at[2], (body_id, DEAD_BODY_TYPE))
            else {
                eprintln!("could not read scheduled corpse {body_id} at {at:?}");
                continue;
            };
            let mut packet = ZombiePacket::new(id, x, y);
            let outfit = self
                .outfits
                .as_ref()
                .and_then(|(_, table)| table.reanimated_player_id(origin.female, slot))
                .unwrap_or_else(|| {
                    nec_game::outfit_table::pack(STOCK_REANIMATED_OUTFIT, origin.female, slot)
                });
            packet.outfit_id = outfit;
            packet.dir_angle_rads = origin.angle;
            packet.z = (z.floor() != 0.0).then_some(z.floor() as i8);
            packet.health = (nec_proto::zombie::HEALTH_SCALE * 1.8) as i16;
            packet.reanimated_body = Some(BodyId {
                id: body_id,
                type_index: DEAD_BODY_TYPE,
            });
            // Stock's first reanimation snapshot has Lunger, ReanimatedPlayer,
            // OnFloor and CanWalk set. The owner then simulates the get-up.
            packet.boolean_variables = Some(match forced_pose {
                Some((crawl, front)) => 0x0122 | (if crawl { 8 } else { 0x400 }) | (i16::from(front) << 12),
                None => 0x0522,
            });
            packet.walk_type = 1;
            packet.skin_texture_index = 1;
            let entity = Box::new(Entity {
                outfit_slot: slot,
                packet: packet.clone(),
                inventory,
                links,
            });
            let mut next = self.reanimations.clone();
            let entry = next.entries.entry(body_id).or_insert(Entry { origin, phase: Phase::Waiting });
            let descriptor = self.reanimated_descriptor(entry, &entity);
            entry.phase = Phase::Raised(entity);
            next.live.insert(id, body_id);
            if let Err(error) = self
                .inventory
                .retire_corpse(square, self.reanimation_write(&next))
            {
                eprintln!("could not convert corpse {body_id} to a zombie: {error:?}");
                continue;
            }
            self.reanimations = next;
            self.push(Target::Near, PacketType::ZombieDescriptors, descriptor);
            let old_player = self
                .reanimations
                .dead_players
                .iter()
                .find_map(|(&player, (source, _))| (*source == body_id).then_some(player));
            if let Some(player) = old_player {
                let mut message = vec![1]; // ObjectChange OBJECT_TYPE_PLAYER.
                message.extend(player.to_be_bytes());
                message.push(29); // REANIMATED_ID
                message.extend(i32::from(id).to_be_bytes());
                self.push(Target::Player(player), PacketType::ObjectChange, message);
            }
            for (owner, reply) in self.transactions.corpse_removed(square) {
                self.push(
                    Target::Player(owner as i16),
                    PacketType::ItemTransaction,
                    reply.encode(),
                );
            }
            self.record_queue_reanimation();
            self.zombies.insert(packet);
        }
    }

    pub(super) fn restore_raised_zombies(&mut self) {
        let entities: Vec<_> = self
            .reanimations
            .entries
            .iter()
            .filter_map(|(&source, entry)| {
                let Phase::Raised(entity) = &entry.phase else {
                    return None;
                };
                Some((source, entity.as_ref().clone()))
            })
            .collect();
        for (source, mut entity) in entities {
            let Some(id) = self.next_reanimated_zombie_id(Some(entity.packet.id)) else {
                break;
            };
            entity.packet.id = id;
            self.inventory.reserve_item_ids(&entity.inventory);
            self.insert_raised(entity.packet, entity.outfit_slot != 0);
            self.reanimations.live.insert(id, source);
        }
    }

    pub(super) fn staged_reanimated_movement(&self) -> Option<Reanimations> {
        let mut changed = None;
        for (&zombie, source) in &self.reanimations.live {
            let Some(packet) = self.zombies.packet(zombie) else {
                continue;
            };
            let Some(Entry {
                phase: Phase::Raised(entity),
                ..
            }) = self.reanimations.entries.get(source)
            else {
                continue;
            };
            if entity.packet != *packet && packet.health > 0 {
                let next = changed.get_or_insert_with(|| self.reanimations.clone());
                if let Some(Entry { phase: Phase::Raised(updated), .. }) = next.entries.get_mut(source) {
                    updated.packet = packet.clone();
                }
            }
        }
        changed
    }

    pub(super) fn checkpoint_reanimated(&mut self) {
        if let Some(next) = self.staged_reanimated_movement() {
            if let Err(error) = self.inventory.store_mut().commit(&[next.write()]) {
                eprintln!("could not checkpoint reanimated player movement: {error}");
            } else {
                self.reanimations = next;
            }
        }
    }
}
