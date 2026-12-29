use super::{Game, PacketType, Target};
use nec_proto::services::{put_utf, Reader};
use std::collections::HashSet;

// Stock forwards the original typed value but replays getVariableString on entry.
fn parse(payload: &[u8]) -> Option<(u8, String, String)> {
    let mut r = Reader::new(payload);
    let slot = u8::try_from(r.i16().ok()?).ok()?;
    let key = r.utf().ok()?;
    if key.is_empty() {
        return None;
    }
    let value = match r.u8().ok()? {
        0 => r.utf().ok()?,
        1 => r.bool().ok()?.to_string(),
        2 => {
            let number = r.f32().ok()?;
            if !number.is_finite() {
                return None;
            }
            format!("{number:?}")
        }
        _ => return None,
    };
    r.finish().ok()?;
    Some((slot, key, value))
}

impl Game {
    pub(crate) fn on_text_color(&mut self, owner: i16, payload: &[u8]) {
        let mut r = Reader::new(payload);
        let (Ok(slot), Ok(red), Ok(green), Ok(blue), Ok(())) =
            (r.i16(), r.f32(), r.f32(), r.f32(), r.finish())
        else {
            return;
        };
        let colour = [red, green, blue];
        if !colour.iter().all(|v| (0.0..=1.0).contains(v)) {
            return;
        }
        let Ok(slot) = u8::try_from(slot) else { return };
        let Some(from) = self.local_player(owner, slot) else {
            return;
        };
        self.speak_colours.insert(from, colour);
        let mut relay = payload.to_vec();
        relay[..2].copy_from_slice(&from.to_be_bytes());
        self.push(
            Target::OthersOfPlayer(owner),
            PacketType::ChangeTextColor,
            relay,
        );
    }

    pub(crate) fn on_empty_shot(&mut self, owner: i16, payload: &[u8]) {
        let [0, slot] = *payload else { return };
        let Some(from) = self.local_player(owner, slot) else {
            return;
        };
        let Some(&(x, y, _)) = self.positions.get(&from) else {
            return;
        };
        if !self.dead.contains(&from) {
            self.relay_player_event(
                owner,
                from,
                x,
                y,
                PacketType::PlayerEmptyShot,
                from.to_be_bytes().to_vec(),
            );
        }
    }

    pub(crate) fn on_variable_sync(&mut self, owner: i16, payload: &[u8]) {
        let Some((slot, key, value)) = parse(payload) else {
            return;
        };
        let Some(from) = self.local_player(owner, slot) else {
            return;
        };
        let Some(&(x, y, _)) = self.positions.get(&from) else {
            return;
        };
        if self.dead.contains(&from) {
            return;
        }
        // Keep per-character replay storage bounded even for arbitrary custom names.
        if self.synced_variables.get(&from).is_some_and(|vars| {
            vars.iter()
                .filter(|(k, _)| **k != key)
                .map(|(k, v)| k.len() + v.len() + 5)
                .sum::<usize>()
                + key.len()
                + value.len()
                + 5
                > 256 * 1024
        }) {
            return;
        }
        let mut relay = payload.to_vec();
        relay[..2].copy_from_slice(&from.to_be_bytes());
        self.relay_player_event(owner, from, x, y, PacketType::VariableSync, relay);
        self.synced_variables
            .entry(from)
            .or_default()
            .insert(key, value);
    }

    fn relay_player_event(
        &mut self,
        owner: i16,
        from: i16,
        x: f32,
        y: f32,
        kind: PacketType,
        relay: Vec<u8>,
    ) {
        let mut sent = HashSet::from([owner]);
        for observer in self.zombie_connections() {
            let recipient = self.connection_owner(observer.id);
            if observer.relevant_to(x, y, f32::from(observer.relevant_range) * 8.0)
                && !sent.contains(&recipient)
                && self.ensure_remote_player(observer.id, from)
            {
                sent.insert(recipient);
                self.push(Target::Player(recipient), kind, relay.clone());
            }
        }
    }

    pub(super) fn replay_variables(&mut self, target: Target, player: i16) {
        let Some(vars) = self.synced_variables.get(&player) else {
            return;
        };
        let packets: Vec<_> = vars
            .iter()
            .map(|(key, value)| {
                let mut out = player.to_be_bytes().to_vec();
                put_utf(&mut out, key);
                out.push(0);
                put_utf(&mut out, value);
                out
            })
            .collect();
        for packet in packets {
            self.push(target, PacketType::VariableSync, packet);
        }
    }
}
