use super::*;
use crate::game::Target;
use nec_proto::inventory::ContainerId;
impl Game {
    /// Stock clients apply the receiver's channel and distance filters locally.
    /// A speech transmission never carries server-authored effects or a line ID.
    pub(crate) fn on_wave_signal(&mut self, actor: i16, bytes: &[u8]) {
        let mut r = Reader::new(bytes);
        let (Ok(x), Ok(y), Ok(channel), Ok(true), Ok(msg), Ok(false), Ok(false)) = (
            r.i32(),
            r.i32(),
            r.i32(),
            r.bool(),
            r.utf(),
            r.bool(),
            r.bool(),
        ) else {
            return;
        };
        if msg.is_empty() || msg.len() > 4096 || self.dead.contains(&actor) {
            return;
        }
        for _ in 0..3 {
            if !r.f32().is_ok_and(|v| (0.0..=1.0).contains(&v)) {
                return;
            }
        }
        let (Ok(range), Ok(false)) = (r.i32(), r.bool()) else {
            return;
        };
        if range <= 0 || r.finish().is_err() {
            return;
        }
        let Some(&(px, py, pz)) = self.positions.get(&actor) else {
            return;
        };
        let at = (x, y, pz.floor() as i32);
        let compatible = |d: &DeviceData| {
            d.is_turned_on
                && d.two_way
                && !d.is_television
                && !d.mic_is_muted
                && !d.no_transmit
                && d.channel == channel
                && d.transmit_range == range
        };
        let mut allowed = false;
        if (px.floor() - x as f32).abs() <= 1.0 && (py.floor() - y as f32).abs() <= 1.0 {
            let (a, b) = self.hands.get(&actor).copied().unwrap_or((-1, -1));
            // 42.23 also selects active radios directly attached to the hotbar.
            let inventory = ContainerId::PlayerInventory { player: actor };
            allowed = self.inventory.items_in(&inventory).is_ok_and(|items| {
                items.into_iter().any(|item| {
                    let Some(device) = item.radio().and_then(|radio| radio.device) else {
                        return false;
                    };
                    compatible(&device)
                        && (item.id() == a
                            || item.id() == b
                            || (device.is_portable
                                && item.attachment().is_some_and(|slot| slot.slot >= 0)))
                })
            });
        }
        if !allowed && self.near_site(actor, at, 20.0) {
            if let Some(site) = self.site(at) {
                allowed = site.sprites.iter().enumerate().any(|(i, &sprite)| {
                    self.placed_device(at, i, sprite).is_some_and(|d| {
                        compatible(&d) && self.near_site(actor, at, d.mic_range as f32)
                    })
                });
            }
        }
        if allowed {
            let mut out = bytes.to_vec();
            if self.radio_noise() >= 0.01 {
                let mut line = nec_game::radio::Line::new(msg.to_owned(), String::new(), [0.5; 3]);
                self.radio_interference(&mut line, self.now_ms(), channel);
                out.truncate(13);
                nec_proto::services::put_utf(&mut out, &line.text);
                out.extend([0, 1, 0, 0]);
                for value in line.color {
                    out.extend(value.to_be_bytes());
                }
                out.extend(range.to_be_bytes());
                out.push(0);
            }
            self.push(Target::OthersOfPlayer(actor), PacketType::WaveSignal, out);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn native_radio_speech_relays_only_from_matching_device_without_effect_codes() {
        let assets = nec_game::find_media_dir().unwrap();
        let data = nec_game::GameData::load(&assets, "Muldraugh, KY").unwrap();
        let mut game = Game::new(data.inventory(Box::new(nec_persist::MemoryStore::new()), 42));
        game.inventory.player_joined(0, "viewer", 0);
        game.positions.insert(0, (10648.0, 10270.0, 0.0));
        let registry = data.items.lookup("Base.WalkieTalkie2").unwrap();
        let item = game.inventory.build_item(registry, 135).unwrap();
        game.inventory
            .insert_item(&ContainerId::PlayerInventory { player: 0 }, item)
            .unwrap();
        let mut payload = vec![];
        for n in [10648i32, 10270, 100400] {
            payload.extend(n.to_be_bytes())
        }
        payload.push(1);
        nec_proto::services::put_utf(&mut payload, "P34 near");
        payload.extend([0, 0]);
        for n in [0.8f32, 0.9, 1.0] {
            payload.extend(n.to_be_bytes())
        }
        payload.extend(2000i32.to_be_bytes());
        payload.push(0);
        game.on_wave_signal(0, &payload);
        assert!(game.outbox.is_empty());
        game.hands.insert(0, (135, -1));
        game.on_television_state(0, &[0, 0, 1, 0, 0, 1]);
        game.on_television_state(0, &[0, 0, 1, 0, 1, 0, 1, 136, 48]);
        game.outbox.clear();
        game.on_wave_signal(0, &payload);
        assert_eq!(game.outbox.len(), 1);
        let sent = game.outbox.pop().unwrap();
        assert_eq!(sent.target, Target::OthersOfPlayer(0));
        assert_eq!(sent.payload, payload);
        for at in [0, 11, 23, 24, payload.len() - 2, payload.len() - 1] {
            let mut changed = payload.clone();
            changed[at] ^= 1;
            game.on_wave_signal(0, &changed);
        }
        assert!(game.outbox.is_empty());
        // A belt receiver is addressed by item ID, even with both hands empty.
        game.hands.remove(&0);
        let bag = ContainerId::PlayerInventory { player: 0 };
        let state = |id: i32, change: &[u8]| {
            let mut packet = vec![0, 0, 0];
            packet.extend(id.to_be_bytes());
            packet.extend(change);
            packet
        };
        game.on_television_state(0, &state(135, &[0, 0, 0]));
        game.on_wave_signal(0, &payload);
        assert!(game.outbox.is_empty());
        let attached = game
            .own_inventory_item(0, &bag, 135)
            .unwrap()
            .with_attachment(&nec_proto::item::ItemAttachment {
                slot: 2,
                slot_type: "SmallBeltLeft".into(),
                model: "Walkie Belt Left".into(),
            })
            .unwrap();
        game.inventory
            .apply_item_edits(
                &[nec_game::inventory::ItemEdit {
                    container: bag.clone(),
                    remove: Some(135),
                    insert: Some(attached),
                }],
                vec![],
            )
            .unwrap();
        game.on_wave_signal(0, &payload);
        assert_eq!(game.outbox.pop().unwrap().payload, payload);
        game.on_television_state(0, &state(136, &[0, 0, 0]));
        game.on_television_state(0, &state(135, &[0, 1, 0, 1, 140, 224]));
        game.on_television_state(0, &state(135, &[0, 3, 63, 0, 0, 0]));
        game.on_television_state(0, &state(135, &[0, 3, 63, 128, 0, 0]));
        let item = game.own_inventory_item(0, &bag, 135).unwrap();
        let radio = item.radio().unwrap().device.unwrap();
        assert_eq!(radio.power_delta, 0.5);
        assert_eq!(radio.channel, 101600);
        assert!(radio.is_turned_on);
        assert_eq!(item.attachment().unwrap().slot, 2);
        game.on_wave_signal(0, &payload);
        assert!(game.outbox.is_empty());
        payload[8..12].copy_from_slice(&101600i32.to_be_bytes());
        game.on_wave_signal(0, &payload);
        assert_eq!(game.outbox.pop().unwrap().payload, payload);
        game.on_television_state(0, &state(135, &[0, 0, 0]));
        game.on_wave_signal(0, &payload);
        assert!(game.outbox.is_empty());
    }
}
