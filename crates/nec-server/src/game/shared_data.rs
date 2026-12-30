use super::{Game, Target};
use nec_persist::StoreWrite;
use nec_proto::{
    table::{self, Value},
    PacketType, Reader,
};

// ISHotbar.savePosition, ISWidgetTitleHeader.onFavouritesClick and
// IsoPlayer.setUnwanted transmit the same player table. Only relay display
// preferences. Never apply the accompanying skill fields to server XP.
fn player_preferences(bytes: &[u8]) -> Option<table::Table> {
    let mut reader = Reader::new(bytes);
    let mut fields = table::read(&mut reader).ok()?;
    reader.finish().ok()?;
    let mut hotbar = false;
    let mut preferences = std::collections::HashSet::new();
    for (key, value) in &fields {
        let Value::Text(key) = key else { return None };
        match (key.as_str(), value) {
            ("hotbar", Value::Table(slots)) if !hotbar => {
                if !slots.iter().all(|(index, name)| {
                    index.as_i32().is_some_and(|i| i > 0) && matches!(name, Value::Text(_))
                }) {
                    return None;
                }
                hotbar = true;
            }
            (name, Value::Bool(_)) => {
                let Some(("recipeFavourite" | "itemUnwanted", suffix)) = name.split_once(':') else {
                    return None;
                };
                if suffix.is_empty() || !preferences.insert(key) {
                    return None;
                }
            }
            (
                "strengthUpTimer" | "strengthMod" | "fitnessUpTimer" | "fitnessMod",
                Value::Number(_),
            ) => {}
            _ => return None,
        }
    }
    // The four transient skill counters are the only numeric top-level
    // values admitted above. Never restore them from a client's update.
    fields.retain(|(_, value)| !matches!(value, Value::Number(_)));
    (!fields.is_empty()).then_some(fields)
}

impl Game {
    pub(super) fn saved_player_preferences(&self, id: i16) -> Option<table::Table> {
        let key = self.inventory.loaded_player_preferences_key(id)?;
        player_preferences(&self.inventory.store().get(&key)?)
    }

    pub(crate) fn on_player_object_data(&mut self, owner: i16, payload: &[u8]) {
        if payload.first() == Some(&1) {
            self.on_editor_door_data(owner, payload);
            return;
        }
        // MovingObject type 2 carries an online ID, not a local player index.
        let [2, hi, lo, 1, data @ ..] = payload else {
            return;
        };
        let id = i16::from_be_bytes([*hi, *lo]);
        let Some(&(x, y, _)) = self.positions.get(&id) else {
            return;
        };
        if self.connection_owner(id) != owner || self.dead.contains(&id) {
            return;
        }
        let Some(key) = self.inventory.loaded_player_preferences_key(id) else {
            return;
        };
        let Some(fields) = player_preferences(data) else {
            return;
        };
        let mut saved = Vec::new();
        table::write_save(&fields, &mut saved);
        if self.inventory.store().get(&key).as_ref() != Some(&saved) {
            if let Err(error) = self.inventory.store_mut().commit(&[StoreWrite::put(key, saved)]) {
                eprintln!("could not save display preferences for player {id}: {error}");
                return;
            }
        }
        let mut delivered = None;
        for observer in self.zombie_connections() {
            let recipient = self.connection_owner(observer.id);
            if recipient != owner
                && delivered != Some(recipient)
                && self.can_see_player(observer.id, id)
                && observer.relevant_to(x, y, f32::from(observer.relevant_range) * 8.0)
                && self.ensure_remote_player(observer.id, id)
            {
                self.push(
                    Target::Player(recipient),
                    PacketType::ObjectModData,
                    payload.to_vec(),
                );
                delivered = Some(recipient);
            }
        }
    }
}
