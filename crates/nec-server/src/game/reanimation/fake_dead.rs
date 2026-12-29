use super::{
    BodyId, Entity, Entry, Game, Origin, PacketType, Phase, Target, ZombiePacket, DEAD_BODY_TYPE,
};
use nec_persist::CorpseSquare;
use nec_proto::lifecycle::SavedHumanCorpse;

impl Game {
    pub(in crate::game) fn fake_dead_player_nearby(&self, [x, y, z]: [f32; 3]) -> bool {
        let target = (x.floor() as i32, y.floor() as i32, z.floor() as i32);
        self.positions.iter().any(|(&id, &(px, py, pz))| {
            let distance = (x - px).powi(2) + (y - py).powi(2);
            (4.0..=16.0).contains(&distance)
                && !self.dead.contains(&id)
                && !self.delayed_exits.contains_key(&id)
                && !self.player_invisible(id)
                && self.seated_position(id).is_none()
                && self.zombie_sight_checker((
                    px.floor() as i32,
                    py.floor() as i32,
                    pz.floor() as i32,
                ))(target)
        })
    }

    pub(super) fn insert_raised(&mut self, packet: ZombiePacket, player: bool) {
        let id = packet.id;
        self.zombies.insert(packet);
        // Both types link to an old body. Only a player gets fallback ownership
        // and the exemption from /removezombies.
        if let Some(state) = self.zombies.zombie_mut(id) {
            state.reanimated_player = player;
        }
    }

    pub(in crate::game) fn wake_fake_dead(
        &mut self,
        square: CorpseSquare,
        source: i16,
        body: &SavedHumanCorpse<'_>,
    ) -> bool {
        if self.reanimations.entries.contains_key(&source)
            || self.zombies.len() >= nec_game::zombies::MAX_LIVE_ZOMBIES
        {
            return false;
        }
        let Some((stored, inventory, links)) =
            self.inventory
                .corpse_at(square.x, square.y, square.z, (source, DEAD_BODY_TYPE))
        else {
            return false;
        };
        if stored != square {
            return false;
        }
        let Some(id) = self.next_reanimated_zombie_id(None) else {
            return false;
        };
        let [x, y, z] = body.position;
        let mut packet = ZombiePacket::new(id, x, y);
        packet.z = (z.floor() != 0.).then_some(z.floor() as i8);
        packet.outfit_id = body.persistent_outfit_id;
        packet.skin_texture_index = i32::from(body.skin_texture_index);
        packet.dir_angle_rads = body.angle;
        packet.reanimated_body = Some(BodyId {
            id: source,
            type_index: DEAD_BODY_TYPE,
        });
        let base = match self.sandbox.toughness {
            1 => 3500,
            3 => 500,
            _ => 1800,
        };
        packet.health = base + self.appearance_rng.below(300) as i16;
        let locomotion = if body.crawling { 1 << 3 } else { 1 << 10 };
        packet.boolean_variables =
            Some((1 << 8) | locomotion | (i16::from(body.fall_on_front) << 12));
        let mut next = self.reanimations.clone();
        next.entries.insert(
            source,
            Entry {
                origin: Origin {
                    position: body.position,
                    angle: body.angle,
                    deadline: self.world_age as f32,
                    female: body.female,
                    visual: body.visual.to_vec(),
                },
                phase: Phase::Raised(Box::new(Entity {
                    // Player descriptor slots start at one. Zero retains the
                    // original zombie outfit instead of creating a player slot.
                    outfit_slot: 0,
                    packet: packet.clone(),
                    inventory,
                    links,
                })),
            },
        );
        next.live.insert(id, source);
        if let Err(error) = self
            .inventory
            .retire_corpse(square, self.reanimation_write(&next))
        {
            eprintln!("fake-dead body {source} wake pending: {error:?}");
            return false;
        }
        self.reanimations = next;
        for (owner, reply) in self.transactions.corpse_removed(square) {
            self.push(
                Target::Player(owner as i16),
                PacketType::ItemTransaction,
                reply.encode(),
            );
        }
        self.record_queue_reanimation();
        self.insert_raised(packet, false);
        true
    }
}
