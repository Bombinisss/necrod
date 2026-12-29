use super::{Game, PacketType};
use nec_proto::{
    lifecycle::{HitTarget, PlayerHit},
    zombie::{decode_fall, IdList, PlayerPosition, ZombieSimulation},
};
use std::net::SocketAddr;

/// One visual transaction and its already admitted follow-ups. A second
/// hit, unrelated interaction or full queue forces the normal write fence.
pub(in crate::game) struct Contact {
    actor: i16,
    peer: SocketAddr,
    zombie: Option<i16>,
    packets: Vec<(i16, PacketType, Vec<u8>)>,
}

fn single_target(payload: &[u8]) -> Option<i16> {
    let hit = PlayerHit::decode(payload).ok()?;
    let [entry] = hit.entries.as_slice() else { return None };
    match entry.target {
        HitTarget::Zombie { id, .. } if !entry.standing_shove && !entry.stomp => Some(id),
        _ => None,
    }
}

impl Game {
    pub(super) fn begin_contact(&mut self, actor: i16, peer: SocketAddr) {
        debug_assert!(self.pending_contact.is_none());
        self.pending_contact = Some(Contact { actor, peer, zombie: None, packets: Vec::new() });
    }

    pub(crate) fn can_defer_contact(&self, player: i16, kind: PacketType, payload: &[u8]) -> bool {
        let Some(c) = &self.pending_contact else { return false };
        if player != c.actor || c.packets.len() >= 8 || payload.len() > 8192 {
            return false;
        }
        match kind {
            PacketType::PlayerHit => c.zombie.is_none() && single_target(payload).is_some(),
            PacketType::SyncClothing | PacketType::HumanVisual => payload.starts_with(&[0, 0]),
            PacketType::ZombieFall => decode_fall(payload).is_ok_and(|(id, _)| Some(id) == c.zombie),
            _ => false,
        }
    }

    /// Called only after authorization, rate checks and parser checks.
    pub(crate) fn defer_contact(&mut self, kind: PacketType, payload: &[u8]) {
        let Some(c) = &mut self.pending_contact else { return };
        if kind == PacketType::PlayerHit {
            c.zombie = single_target(payload);
        }
        c.packets.push((c.actor, kind, payload.to_vec()));
    }

    /// An owner often sends a batch containing the falling zombie and
    /// several unrelated ones. Preserve only that zombie behind its hit.
    /// Retain the actual reporting connection for ownership validation.
    pub(in crate::game) fn split_contact_motion(
        &mut self,
        from: i16,
        kind: PacketType,
        batch: &mut ZombieSimulation,
    ) {
        let Some(c) = &mut self.pending_contact else { return };
        let Some(id) = c.zombie else { return };
        if !batch.0.iter().any(|z| z.id == id) {
            return;
        }
        if c.packets.len() >= 8 || batch.0.iter().filter(|z| z.id == id).count() != 1 {
            self.resolve_world_writes(true);
            return;
        }
        let index = batch.0.iter().position(|z| z.id == id).unwrap();
        let payload = ZombieSimulation(vec![batch.0.remove(index)]).encode();
        c.packets.push((from, kind, payload));
    }

    pub(super) fn independent_of_contact(&self, player: i16, kind: PacketType, payload: &[u8]) -> bool {
        let Some(c) = &self.pending_contact else { return true };
        if c.zombie.is_none() {
            return true;
        }
        match kind {
            PacketType::ZombieSimulationReliable | PacketType::ZombieSimulationUnreliable => true,
            // A request copies only the listed zombies. Keep the whole
            // reply ordered if it could include the dying target.
            PacketType::ZombieRequest => IdList::decode(payload)
                .is_ok_and(|list| list.0.iter().all(|id| Some(*id) != c.zombie)),
            PacketType::PlayerUpdateReliable | PacketType::PlayerUpdateUnreliable => {
                self.connection_owner(c.actor) != self.connection_owner(player)
                    || PlayerPosition::decode_animation(payload).is_ok_and(|(pos, flags, _, _)| {
                        self.wire_player_is(c.actor, pos.player)
                            && self.seated_position(c.actor).is_none()
                            && self.positions.get(&c.actor) == Some(&(pos.x, pos.y, pos.z))
                            && self.latest_player_motion.get(&c.actor)
                                .and_then(|motion| PlayerPosition::movement_flags(motion).ok())
                                .is_some_and(|prev| (prev ^ flags) & PlayerPosition::RUNNING == 0)
                    })
            }
            PacketType::WorldSoundPacket | PacketType::SyncRadioData => true,
            _ => false,
        }
    }

    /// Once the clothing commit succeeds, let the network loop send it
    /// before an admitted hit can start a synchronous corpse transaction.
    pub(crate) fn contact_needs_flush(&self) -> bool {
        self.pending_contact.as_ref().is_some_and(|c| c.zombie.is_some())
            && self.pending_publication.is_none()
            && self.outbox.iter().any(|m| m.kind == PacketType::SyncVisuals)
    }

    pub(in crate::game) fn finish_contact(&mut self) {
        let Some(mut c) = self.pending_contact.take() else { return };
        self.finish_exertion();
        let mut packets = std::mem::take(&mut c.packets).into_iter();
        while let Some((from, kind, payload)) = packets.next() {
            if !self.has_login(from) {
                continue;
            }
            match kind {
                PacketType::PlayerHit => self.process_player_hit(c.actor, &payload, true),
                PacketType::ZombieFall => self.on_zombie_reaction(kind, c.actor, &payload),
                PacketType::ZombieSimulationReliable | PacketType::ZombieSimulationUnreliable => {
                    self.on_zombie_packet(kind, from, &payload);
                }
                PacketType::SyncClothing | PacketType::HumanVisual => {
                    self.on_local_action_packet(c.peer, c.actor, kind, &payload);
                }
                _ => unreachable!(),
            }
            if self.pending_publication.is_some() {
                // Preserve ownership and hold only this target while a
                // corpse or skin save completes. Never replay the hit.
                c.packets = packets.collect();
                self.pending_contact = Some(c);
                return;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use nec_proto::zombie::ZombiePacket;

    #[test]
    fn contact_request_for_another_zombie_does_not_wait_for_death() {
        let mut game = crate::game::tests::game();
        game.zombies.insert(ZombiePacket::new(1, 10.0, 10.5));
        game.zombies.insert(ZombiePacket::new(72, 10.0, 10.5));
        game.begin_contact(1, "127.0.0.1:1".parse().unwrap());
        game.pending_contact.as_mut().unwrap().zombie = Some(72);
        let (tx, rx) = std::sync::mpsc::channel();
        game.after_commit(rx, |game, saved| {
            saved.unwrap();
            game.zombies.kill(72);
        });
        tx.send(Ok(())).unwrap();
        let request = PacketType::ZombieRequest;
        // Contact40 frame 8900 requested zombie 1 during another death.
        let unrelated = [0, 1, 0, 1];
        game.before_game_packet(2, request, &unrelated);
        game.on_zombie_packet(request, 2, &unrelated);
        assert!(game.pending_publication.is_some());
        assert!(game.zombies.contains(72));
        assert!(!game.independent_of_contact(2, request, &[0, 1, 0]));
        let mixed = IdList(vec![1, 72]).encode();
        game.before_game_packet(2, request, &mixed);
        assert!(game.pending_publication.is_none());
        assert!(!game.zombies.contains(72));
        game.on_zombie_packet(request, 2, &mixed);
        assert_eq!(game.outbox.len(), 2);
        for reply in &game.outbox {
            assert_eq!(reply.kind, PacketType::ZombieSynchronizationReliable);
            let sync = nec_proto::zombie::ZombieSynchronization::decode(&reply.payload).unwrap();
            assert_eq!(sync.zombies.len(), 1);
            assert_eq!(sync.zombies[0].id, 1);
        }
    }

    #[test]
    fn contact_motion_holds_only_the_target_with_its_original_sender() {
        let mut game = crate::game::tests::game();
        game.begin_contact(1, "127.0.0.1:1".parse().unwrap());
        game.pending_contact.as_mut().unwrap().zombie = Some(7);
        let kind = PacketType::ZombieSimulationUnreliable;
        let target = ZombiePacket::new(7, 10.0, 10.5);
        let neighbor = ZombiePacket::new(8, 11.0, 10.5);
        let mut batch = ZombieSimulation(vec![target.clone(), neighbor.clone()]);
        game.split_contact_motion(2, kind, &mut batch);
        assert_eq!(batch.0, [neighbor]);
        let c = game.pending_contact.as_ref().unwrap();
        assert_eq!(c.packets.len(), 1);
        assert_eq!(c.packets[0].0, 2);
        assert_eq!(c.packets[0].1, kind);
        assert_eq!(ZombieSimulation::decode(&c.packets[0].2).unwrap().0, [target]);
        for _ in 1..8 {
            assert!(game.can_defer_contact(1, PacketType::HumanVisual, &[0, 0]));
            game.defer_contact(PacketType::HumanVisual, &[0, 0]);
        }
        assert!(!game.can_defer_contact(1, PacketType::HumanVisual, &[0, 0]));
    }
}
