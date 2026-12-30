use super::Game;
mod media;
mod effects;
mod waves;
mod broadcast;
pub(super) use media::Job;
use nec_persist::{Key, StoreWrite};
use nec_proto::{
    PacketType, Reader,
    map_object::{ObjectBody, wave_signal_body},
    tails::DeviceData,
};

type Square = (i32, i32, i32);

#[derive(Default)]
pub(super) struct RadioClock {
    broadcasts: broadcast::Broadcasts,
    cooldown: std::collections::HashMap<(i16, String), u64>,
    playing: std::collections::HashMap<media::Endpoint, media::Playback>,
    mains: std::collections::HashSet<(Square, usize, i32)>,
    minute: i64,
    active: std::collections::HashMap<(Square, usize, i32), (i64, f32)>,
}

fn state_key((x, y, z): Square, index: usize, sprite: i32) -> Key {
    Key::Meta(format!("television:{x}:{y}:{z}:{index}:{sprite}"))
}

impl Game {
    pub(super) fn television_generator_draw(&self, at: Square, index: usize, sprite: i32) -> f32 {
        match self.placed_device(at, index, sprite) {
            Some(d) if d.is_turned_on && !d.is_battery_powered => {
                if d.is_television { 0.03 } else { 0.01 }
            }
            _ => 0.0,
        }
    }

    fn device_powered(&self, at: Square, device: &DeviceData) -> bool {
        if device.is_battery_powered {
            device.has_battery && device.power_delta > 0.0
        } else {
            self.appliance_powered(at)
        }
    }

    fn device_sprite(&self, at: Square, index: usize) -> Option<i32> {
        let square = self.site(at)?;
        if let Some(local) = square.dynamic_slot(index) {
            let row = self.object_rows(at).get(local)?;
            return (row.name == "Trash").then_some(row.sprite);
        }
        square.sprites.get(index).copied()
    }

    fn placed_device(&self, at: Square, index: usize, sprite: i32) -> Option<DeviceData> {
        let tile = self.map.as_ref()?.tiles().moveable_by_id(sprite)?;
        let tv = match tile.get("signal")? {
            "tv" => true,
            "radio" => false,
            _ => return None,
        };
        let registry = self.inventory.catalog().lookup(tile.custom_item()?)?;
        // A stable seed keeps the device and its presets consistent across chunk loads.
        let item_seed = at.0.wrapping_mul(73_856_093)
            ^ at.1.wrapping_mul(19_349_663)
            ^ at.2.wrapping_mul(83_492_791)
            ^ index as i32;
        let mut device = self
            .inventory
            .build_item(registry, item_seed)?
            .radio()?
            .device?;
        if device.is_television != tv {
            return None;
        }
        if device.device_name == "WaveSignalDevice" {
            if let Some(name) = self.inventory.catalog().display_name(tile.custom_item()?) {
                device.device_name = name.to_owned();
            }
        }
        let minute = (self.world_age * 60.0).floor() as i64;
        let mut last_minute = 0;
        if !tv {
            let mut rng = nec_game::loot::Rng::new(item_seed as u64);
            device.device_volume = 0.1 + rng.below(900) as f32 / 1000.0;
            device.is_turned_on = rng.below(100) <= 35 && !self.site(at)?.room.as_deref()
                .is_some_and(|room| room.to_ascii_lowercase().contains("radiofactory"));
        }
        if let Some(saved) = self.inventory.store().get(&state_key(at, index, sprite)) {
            let mut reader = Reader::new(&saved);
            if let (Ok(on), Ok(channel), Ok(volume)) =
                (reader.bool(), reader.i32(), reader.f32())
            {
                if device.is_battery_powered {
                    device.power_delta = reader.f32().ok()?.clamp(0.0, 1.0);
                    last_minute = reader.i64().ok()?;
                    // Earlier saves always had an installed battery, even when flat.
                    if reader.remaining() != 0 {
                        device.has_battery = reader.bool().ok()?;
                    }
                }
                reader.finish().ok()?;
                device.is_turned_on = on;
                device.channel = channel;
                device.device_volume = volume;
            }
        }
        if device.is_turned_on && device.is_battery_powered {
            let elapsed = minute.saturating_sub(last_minute).max(0);
            device.power_delta = (device.power_delta - device.use_delta * elapsed as f32).max(0.0);
        }
        device.is_turned_on = device.is_turned_on && self.device_powered(at, &device);
        self.restore_slot(at, index, sprite, &mut device);
        Some(device)
    }

    pub(super) fn television_chunk_body(
        &mut self,
        at: Square,
        index: usize,
        sprite: i32,
    ) -> Option<ObjectBody> {
        let device = self.placed_device(at, index, sprite)?;
        self.track_radio(at, index, sprite, &device);
        Some(wave_signal_body(&device))
    }

    fn device_write(&self, at: Square, index: usize, sprite: i32, device: &DeviceData) -> StoreWrite {
        let mut saved = vec![u8::from(device.is_turned_on)];
        saved.extend(device.channel.to_be_bytes());
        saved.extend(device.device_volume.to_be_bytes());
        if device.is_battery_powered {
            saved.extend(device.power_delta.to_be_bytes());
            saved.extend(((self.world_age * 60.0).floor() as i64).to_be_bytes());
            saved.push(u8::from(device.has_battery));
        }
        StoreWrite::put(state_key(at, index, sprite), saved)
    }

    fn track_radio(&mut self, at: Square, index: usize, sprite: i32, device: &DeviceData) {
        let key = (at, index, sprite);
        if !device.is_battery_powered {
            if device.is_turned_on {
                self.radios.mains.insert(key);
            } else {
                self.radios.mains.remove(&key);
            }
            return;
        }
        if device.is_turned_on {
            self.radios.active.entry(key).or_insert(((self.world_age * 60.0).floor() as i64, device.power_delta));
        } else {
            self.radios.active.remove(&key);
        }
    }

    // Mains devices persist the switch, channel and volume. Battery radios
    // have a longer record with their own discharge clock.
    pub(super) fn load_mains_devices(&mut self) -> std::io::Result<()> {
        self.radios.mains.clear();
        for (key, saved) in self.inventory.store().meta_entries("television:")? {
            if saved.len() != 9 || saved[0] != 1 {
                continue;
            }
            let mut fields = key.split(':').skip(1);
            let parse = |s: Option<&str>| s?.parse::<i32>().ok();
            if let (Some(x), Some(y), Some(z), Some(index), Some(sprite), None) = (
                parse(fields.next()), parse(fields.next()), parse(fields.next()),
                parse(fields.next()), parse(fields.next()), fields.next(),
            ) {
                if let Ok(index) = usize::try_from(index) {
                    self.radios.mains.insert(((x, y, z), index, sprite));
                }
            }
        }
        Ok(())
    }

    pub(super) fn check_mains_devices(&mut self) {
        let mut active = std::mem::take(&mut self.radios.mains);
        active.retain(|&(at, index, sprite)| {
            if self.appliance_powered(at) {
                return true;
            }
            let key = state_key(at, index, sprite);
            let Some(mut saved) = self.inventory.store().get(&key) else { return false };
            if saved.len() != 9 || saved[0] != 1 {
                return false;
            }
            saved[0] = 0;
            if self.inventory.store_mut().commit(&[StoreWrite::put(key, saved)]).is_err() {
                return true;
            }
            if self.device_sprite(at, index) == Some(sprite)
                && self.fires.burnt_sprite(at, index).is_none()
            {
                let mut payload = vec![1];
                for value in [at.0, at.1, at.2, index as i32] {
                    payload.extend(value.to_be_bytes());
                }
                payload.extend([0, 0, 0]);
                self.announce_m8_square(at, PacketType::RadioDeviceDataState, payload);
            }
            false
        });
        self.radios.mains = active;
    }

    pub(super) fn tick_radios(&mut self) {
        let minute = (self.world_age * 60.0).floor() as i64;
        if self.radios.minute == minute {
            return;
        }
        self.radios.minute = minute;
        self.check_mains_devices();
        let mut active = std::mem::take(&mut self.radios.active);
        active.retain(|&(at, index, sprite), (last, previous)| {
            if self.m8_recipients(at, 88.0).is_empty()
                || self.device_sprite(at, index) != Some(sprite)
                || self.fires.burnt_sprite(at, index).is_some()
            {
                return false;
            }
            let Some(device) = self.placed_device(at, index, sprite) else { return false };
            let power = device.power_delta;
            // DeviceData.update publishes at hundredth boundaries and at least every ten minutes.
            if minute - *last >= 10 || power == 0.0 || power < *previous - *previous % 0.01 {
                let mut payload = vec![1];
                for value in [at.0, at.1, at.2, index as i32] {
                    payload.extend(value.to_be_bytes());
                }
                payload.extend(3_i16.to_be_bytes());
                payload.extend(power.to_be_bytes());
                self.announce_m8_square(at, PacketType::RadioDeviceDataState, payload.clone());
                if !device.is_turned_on {
                    payload.truncate(17);
                    payload.extend([0, 0, 0]);
                    self.announce_m8_square(at, PacketType::RadioDeviceDataState, payload);
                }
                if minute - *last >= 10 {
                    *last = minute;
                }
            }
            *previous = power;
            device.is_turned_on
        });
        self.radios.active = active;
    }

    /// DeviceData state sent by the stock placed-device panel.
    pub(crate) fn on_television_state(&mut self, actor: i16, payload: &[u8]) {
        let mut reader = Reader::new(payload);
        if payload.first() == Some(&0) {
            let _ = reader.u8();
            return self.portable_state(actor, reader);
        }
        let (Ok(1), Ok(x), Ok(y), Ok(z), Ok(index), Ok(kind)) = (
            reader.u8(),
            reader.i32(),
            reader.i32(),
            reader.i32(),
            reader.i32(),
            reader.i16(),
        ) else {
            return;
        };
        let Ok(index) = usize::try_from(index) else {
            return;
        };
        let at = (x, y, z);
        if self.dead.contains(&actor) || !self.near_site(actor, at, 4.0) {
            return;
        }
        let Some(sprite) = self.device_sprite(at, index)
        else {
            return;
        };
        let Some(mut device) = self.placed_device(at, index, sprite) else {
            return;
        };
        if matches!(kind, 8 | 9) {
            if reader.finish().is_ok() {
                self.playback_command(media::Endpoint::Placed(at,index,sprite),kind,&device);
            }
            return;
        }
        let was_on = device.is_turned_on;
        let value = match kind {
            0 => {
                let Ok(on) = reader.bool() else { return };
                device.is_turned_on = on && self.device_powered(at, &device);
                vec![u8::from(device.is_turned_on)]
            }
            1 => {
                let Ok(channel) = reader.i32() else { return };
                if (device.min_channel_range..=device.max_channel_range).contains(&channel) {
                    device.channel = channel;
                }
                device.channel.to_be_bytes().to_vec()
            }
            4 => {
                let Ok(volume) = reader.f32() else { return };
                if !volume.is_finite() {
                    return;
                }
                device.device_volume = volume.clamp(0.0, 1.0);
                device.device_volume.to_be_bytes().to_vec()
            }
            _ => return,
        };
        if reader.finish().is_err() {
            return;
        }
        let write = self.device_write(at, index, sprite, &device);
        if self.inventory.store_mut().commit(&[write]).is_ok() {
            self.track_radio(at, index, sprite, &device);
            if !device.is_battery_powered && was_on != device.is_turned_on {
                self.generator_load_changes.insert(at);
            }
            let mut response = payload[..17].to_vec(); // type, coordinates, object index
            response.extend(kind.to_be_bytes());
            response.extend(value);
            self.announce_m8_square(at, PacketType::RadioDeviceDataState, response);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use nec_persist::MemoryStore;
    use nec_proto::map_object::CLASS_TELEVISION;
    use std::path::Path;

    #[test]
    fn authored_radio_streams_device_data_and_draws_from_its_battery() {
        let assets = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
        let data = nec_game::GameData::load(&assets, "Muldraugh, KY").unwrap();
        let mut game = Game::new(data.inventory(Box::new(MemoryStore::new()), 19));
        game.set_world(data.world.clone());
        let at = (10639, 10271, 0);
        let index = 3;
        let sprite = game.site(at).unwrap().sprites[index];
        assert_eq!(Some(sprite), data.world.tiles().sprite_id("appliances_radio_01_11"));
        let body = game.television_chunk_body(at, index, sprite).unwrap();
        assert_eq!(body.class_id(), nec_proto::map_object::CLASS_RADIO);
        let device = game.placed_device(at, index, sprite).unwrap();
        assert!(device.is_battery_powered && device.has_battery && !device.is_television);
        game.positions.insert(0, (10639.5, 10271.5, 0.0));
        let mut request = vec![1];
        for value in [at.0, at.1, at.2, index as i32] {
            request.extend(value.to_be_bytes());
        }
        request.extend([0, 0, 1]);
        game.on_television_state(0, &request);
        let on = game.placed_device(at, index, sprite).unwrap();
        assert!(on.is_turned_on);
        assert_eq!(on.device_name, "Premium Technologies Radio");
        assert!((on.use_delta - 0.00015).abs() < 1e-8);
        game.outbox.clear();
        game.world_age += 0.02;
        game.tick_radios();
        game.tick_radios();
        assert_eq!(game.outbox.len(), 1);
        assert_eq!(&game.outbox[0].payload[17..19], &[0, 3]);
        game.world_age -= 0.02;
        assert_eq!(game.television_generator_draw(at, index, sprite), 0.0);
        game.world_age += 1.0;
        let later = game.placed_device(at, index, sprite).unwrap();
        assert!((later.power_delta - (on.power_delta - 60.0 * on.use_delta)).abs() < 0.0001);
        game.world_age += 24.0 * 365.0;
        game.outbox.clear();
        game.tick_radios();
        assert_eq!(game.outbox.len(), 2);
        assert_eq!(&game.outbox[1].payload[17..], &[0, 0, 0]);
        assert!(game.radios.active.is_empty());
        assert!(!game.placed_device(at, index, sprite).unwrap().is_turned_on);
    }

    #[test]
    fn adjacent_player_can_switch_off_a_saved_television_without_losing_its_tuning() {
        let assets = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
        let data = nec_game::GameData::load(&assets, "Muldraugh, KY").unwrap();
        let mut game = Game::new(data.inventory(Box::new(MemoryStore::new()), 19));
        game.set_world(data.world.clone());
        // Stock map TV on a stand. Replay the saved on/channel/volume state
        // and the owner's normal type-0 switch request at the same distance.
        let at = (10721, 10629, 0);
        let index = 5;
        let sprite = game.device_sprite(at, index).unwrap();
        let mut saved = vec![1];
        saved.extend(200_i32.to_be_bytes());
        saved.extend(0.6_f32.to_be_bytes());
        game.inventory.store_mut().commit(&[StoreWrite::put(state_key(at, index, sprite), saved)]).unwrap();
        let tv = game.placed_device(at, index, sprite).unwrap();
        assert!(tv.is_television && tv.is_turned_on);
        game.positions.insert(0, (10720.388, 10630.5, 0.0));
        let mut off = vec![1];
        for field in [at.0, at.1, at.2, index as i32] {
            off.extend(field.to_be_bytes());
        }
        off.extend([0, 0, 0]);
        game.on_television_state(0, &off);
        let tv = game.placed_device(at, index, sprite).unwrap();
        assert!(!tv.is_turned_on);
        assert_eq!((tv.channel, tv.device_volume), (200, 0.6));
        assert!(game.outbox.iter().any(|e| e.kind == PacketType::RadioDeviceDataState && e.payload == off));
    }

    #[test]
    fn authored_television_streams_its_device_and_saves_nearby_controls() {
        let assets = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
        let data = nec_game::GameData::load(&assets, "Muldraugh, KY").unwrap();
        let at = (10639, 10270, 0);
        let sprite = data
            .world
            .tiles()
            .sprite_id("appliances_television_01_7")
            .unwrap();
        let mut game = Game::new(data.inventory(Box::new(MemoryStore::new()), 19));
        game.set_world(data.world.clone());
        let index = game
            .site(at)
            .unwrap()
            .sprites
            .iter()
            .position(|&id| id == sprite)
            .unwrap();
        let device = game.placed_device(at, index, sprite).unwrap();
        assert!(device.is_television);
        assert!(!device.presets.unwrap().entries.is_empty());
        let chunk = data
            .world
            .chunk(at.0.div_euclid(8), at.1.div_euclid(8))
            .unwrap();
        assert!(game.dynamic_chunk_objects(at.0.div_euclid(8), at.1.div_euclid(8), &chunk)
            .iter().any(|(pos, id, body)| pos.index == index && *id == sprite
                && matches!(body, ObjectBody::Custom { class: CLASS_TELEVISION, body, .. } if body[0] == 1)));

        assert!(game.appliance_powered(at));
        let request = |kind: i16, bytes: &[u8]| {
            let mut payload = vec![1];
            for value in [at.0, at.1, at.2, index as i32] {
                payload.extend(value.to_be_bytes());
            }
            payload.extend(kind.to_be_bytes());
            payload.extend(bytes);
            payload
        };
        let key = state_key(at, index, sprite);
        game.on_television_state(0, &request(0, &[1]));
        assert!(game.inventory.store().get(&key).is_none());
        game.positions.insert(0, (10638.5, 10267.5, 0.0));
        game.positions.insert(1, (10640.5, 10267.5, 0.0));
        for (kind, bytes) in [
            (0, vec![1]),
            (1, 205_i32.to_be_bytes().to_vec()),
            (4, 0.4_f32.to_be_bytes().to_vec()),
        ] {
            let payload = request(kind, &bytes);
            game.outbox.clear();
            game.on_television_state(0, &payload);
            assert_eq!(
                game.outbox
                    .iter()
                    .filter(|event| event.kind == PacketType::RadioDeviceDataState
                        && event.payload == payload)
                    .count(),
                2
            );
        }
        let saved = game.placed_device(at, index, sprite).unwrap();
        assert!(saved.is_turned_on);
        assert_eq!((saved.channel, saved.device_volume), (205, 0.4));
        game.world_age = 24.0 * 365.0;
        game.on_television_state(0, &request(0, &[1]));
        assert!(
            !game
                .placed_device(at, index, sprite)
                .unwrap()
                .is_turned_on
        );
    }
}
