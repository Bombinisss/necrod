use super::{Game, Target};
use nec_proto::{inventory::SyncIsoObject, map_object::ObjectBody, PacketType};
use std::net::SocketAddr;

type Room = ((i32, i32), usize);
type Square = (i32, i32, i32);

fn room_key(((cell_x, cell_y), index): Room) -> String {
    format!("room:lights:{cell_x}:{cell_y}:{index}")
}

pub(super) fn fixture_key((x, y, z): Square, sprite: i32) -> String {
    format!("fixture:light:{x}:{y}:{z}:{sprite}")
}

fn room_wire_id(((cell_x, cell_y), index): Room) -> i64 {
    (i64::from(cell_y) << 48) | (i64::from(cell_x) << 32) | index as i64
}

// IsoMetaGrid rolls once per room. Keying the roll by room prevents
// client join order and chunk streaming order from affecting the result.
fn initially_lit(seed: u64, room: Room) -> bool {
    nec_game::loot::Rng::new(seed ^ room_wire_id(room) as u64 ^ 0x40b6_385b_24ab_a21f).below(4) == 0
}

impl Game {
    pub fn prepare_room_lights(
        &mut self,
        wx: i32,
        wy: i32,
        chunk: &nec_world::Chunk,
    ) -> std::io::Result<()> {
        use nec_persist::{Key, StoreWrite};
        let Some(map) = self.map.as_ref() else { return Ok(()) };
        let mut initial = std::collections::BTreeMap::new();
        for square in &chunk.squares {
            let at = (wx * 8 + i32::from(square.x), wy * 8 + i32::from(square.y), square.z);
            if !square.sprites.iter().enumerate().any(|(index, &sprite)| {
                map.tiles().is_room_light_switch(sprite) && self.fires.burnt_sprite(at, index).is_none()
            }) {
                continue;
            }
            let Some(room) = map.room_id_at(at.0, at.1, at.2) else { continue };
            if self.inventory.store().meta(&room_key(room)).is_some() {
                continue;
            }
            // IsoLightSwitch clears an unpowered room when the switch is created.
            let active = initially_lit(self.zombie_seed, room) && self.appliance_powered(at);
            initial.entry(room).and_modify(|on| *on &= active).or_insert(active);
        }
        if initial.is_empty() {
            return Ok(());
        }
        let writes: Vec<_> = initial.iter().map(|(&room, &on)| {
            StoreWrite::put(Key::Meta(room_key(room)), vec![u8::from(on)])
        }).collect();
        self.inventory.store_mut().commit(&writes)?;
        if initial.values().any(|&on| on) {
            self.generator_load_changes.extend(self.topology.generator_sites.iter().copied());
        }
        Ok(())
    }

    pub(super) fn room_lights_active(&self, room: Room) -> bool {
        self.inventory.store().meta(&room_key(room)).as_deref() == Some(&[1])
    }

    pub(super) fn room_light_chunk_body(&self, at: Square, sprite: i32) -> Option<ObjectBody> {
        let map = self.map.as_ref()?;
        let room = map.room_id_at(at.0, at.1, at.2);
        if let Some(fixture) = map.tiles().fixture_light(sprite) {
            let settings = fixture.bulb_color.map(|rgb| self.lamp_settings(at, sprite, rgb));
            return Some(nec_proto::map_object::light_switch_body(
                room.map_or(-1, room_wire_id),
                false,
                self.fixture_light_active(at, sprite),
                settings.as_ref(),
            ));
        }
        if !map.tiles().is_room_light_switch(sprite) {
            return None;
        }
        let room = room?;
        Some(nec_proto::map_object::room_light_switch(
            room_wire_id(room),
            self.room_lights_active(room),
        ))
    }

    pub(super) fn fixture_light_active(&self, at: Square, sprite: i32) -> bool {
        self.inventory.store().meta(&fixture_key(at, sprite)).as_deref() != Some(&[0])
    }

    fn light_state(&self, at: Square, index: i8) -> Option<(i32, bool)> {
        let map = self.map.as_ref()?;
        let sprite = *self.site(at)?.sprites.get(index as usize)?;
        let active = if map.tiles().fixture_light(sprite).is_some() {
            self.fixture_light_active(at, sprite)
        } else if map.tiles().is_room_light_switch(sprite) {
            self.room_lights_active(map.room_id_at(at.0, at.1, at.2)?)
        } else {
            return None;
        };
        Some((sprite, active))
    }

    pub(super) fn light_toggle_target(
        &self, actor: i16, object: super::ObjectRef,
    ) -> Result<(i32, bool), &'static str> {
        let at = (object.x, object.y, i32::from(object.z));
        if !self.near_site(actor, at, 2.5) || !self.house_interaction_allowed(actor, at.0, at.1) {
            return Err("cannot reach light switch");
        }
        let index = i8::try_from(object.index).map_err(|_| "invalid light switch index")?;
        self.light_state(at, index).ok_or("missing light switch")
    }

    // ISToggleLightAction.complete runs on the server. Resolve the current state at
    // completion so two consecutive toggles do not both write the same value.
    pub(super) fn finish_light_toggle(
        &mut self, actor: i16, object: super::ObjectRef, expected_sprite: i32,
    ) -> Result<(), &'static str> {
        let (sprite, previous) = self.light_toggle_target(actor, object)?;
        if sprite != expected_sprite {
            return Err("light switch changed");
        }
        let sync = SyncIsoObject {
            x: object.x, y: object.y, z: i32::from(object.z), index: object.index as i8,
            exist: 1, state: u8::from(!previous), class_id: nec_proto::map_object::CLASS_LIGHT_SWITCH,
            body: Vec::new(),
        };
        if !self.commit_light_state(&sync, sprite, Target::Near) {
            return Err("cannot switch light");
        }
        Ok(())
    }

    pub(super) fn on_room_light_sync(
        &mut self,
        peer: SocketAddr,
        actor: Option<i16>,
        sync: &SyncIsoObject,
    ) -> bool {
        let at = (sync.x, sync.y, sync.z);
        let Some((sprite, previous)) = self.light_state(at, sync.index) else { return false };
        if sync.state == u8::from(previous) {
            return true;
        }
        if sync.state > 1 || !sync.body.is_empty()
            || !actor.is_some_and(|id| self.near_site(id, at, 2.5))
            || !self.commit_light_state(sync, sprite, Target::Others(peer))
        {
            let correction = SyncIsoObject {
                state: u8::from(previous),
                body: Vec::new(),
                ..sync.clone()
            };
            self.push(Target::Peer(peer), PacketType::SyncIsoObject, correction.encode());
        }
        true
    }

    fn commit_light_state(&mut self, sync: &SyncIsoObject, sprite: i32, target: Target) -> bool {
        let at = (sync.x, sync.y, sync.z);
        let active = sync.state == 1;
        let Some(map) = self.map.as_ref() else { return false };
        let room = map.room_id_at(at.0, at.1, at.2);
        if let Some(fixture) = map.tiles().fixture_light(sprite) {
            if (room.is_none() && fixture.bulb_color.is_none())
                || !self.set_lamp_active(at, sprite, fixture.bulb_color, active)
            {
                return false;
            }
            if !fixture.street {
                self.generator_load_changes.insert(at);
            }
        } else {
            let Some(room @ ((cell_x, cell_y), index)) = room else { return false };
            if !self.appliance_powered(at)
                || self.inventory.store_mut().set_meta(&room_key(room), &[sync.state]).is_err()
            {
                return false;
            }
            self.generator_load_changes.extend(self.topology.generator_sites.iter().copied());
            // Room switches share one state, including switches outside the sender's loaded chunks.
            let mut payload = Vec::with_capacity(7);
            payload.extend((cell_x as i16).to_be_bytes());
            payload.extend((cell_y as i16).to_be_bytes());
            payload.extend((index as i16).to_be_bytes());
            payload.push(sync.state);
            self.push(Target::Near, PacketType::MetaGrid, payload);
        }
        self.push(target, PacketType::SyncIsoObject, sync.encode());
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn initial_room_lights_are_seeded_power_gated_and_never_rerolled() {
        let data = nec_game::GameData::load(&nec_game::find_media_dir().unwrap(), "Muldraugh, KY").unwrap();
        let at = (10748, 9414, 0);
        let room = data.world.room_id_at(at.0, at.1, at.2).unwrap();
        let count = (0..4096).filter(|&seed| initially_lit(seed, room)).count();
        assert!((900..1150).contains(&count));
        let seed = (0..100).find(|&seed| initially_lit(seed, room)).unwrap();
        let (wx, wy) = (at.0 / 8, at.1 / 8);
        let chunk = data.world.chunk(wx, wy).unwrap();
        for grid in [false, true] {
            let mut game = Game::new(data.inventory(Box::new(nec_persist::MemoryStore::new()), 417));
            game.set_world(data.world.clone());
            game.set_zombie_seed(seed);
            let power = |on| nec_game::population::Sandbox::parse(if on {
                "ElecShutModifier = 30,"
            } else {
                "ElecShutModifier = 0,"
            });
            game.set_sandbox(power(grid));
            game.prepare_room_lights(wx, wy, &chunk).unwrap();
            assert_eq!(game.room_lights_active(room), grid);
            game.set_sandbox(power(!grid));
            game.prepare_room_lights(wx, wy, &chunk).unwrap();
            assert_eq!(game.room_lights_active(room), grid);
            game.inventory.store_mut().set_meta(&room_key(room), &[u8::from(!grid)]).unwrap();
            game.prepare_room_lights(wx, wy, &chunk).unwrap();
            assert_eq!(game.room_lights_active(room), !grid);
        }
    }
}
