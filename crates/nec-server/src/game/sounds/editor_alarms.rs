//! DebugContextMenu.onSetAlarm toggles only the client's BuildingDef on stock.
//! Keep the vanilla initial roll and consumption marker as separate facts.
//! Only expose buildings explicitly edited, never the map's hidden rolls.
use super::{At, Game, Key, PacketType, StoreWrite, Target};
use nec_proto::table::{Command, Value};
use nec_world::BuildingId;
use std::io;

const PREFIX: &str = "map:editor-alarm:";

fn name(id: BuildingId) -> String {
    format!("{PREFIX}{}:{}:{}", id.cell.0, id.cell.1, id.index)
}

fn state(at: At, armed: bool) -> Vec<u8> {
    Command {
        slot: 0,
        module: "NecrodWorldEdit".into(),
        verb: "AlarmStateV1".into(),
        args: vec![
            (Value::Text("version".into()), Value::Number(1.)),
            (Value::Text("x".into()), Value::Number(at.0.into())),
            (Value::Text("y".into()), Value::Number(at.1.into())),
            (Value::Text("z".into()), Value::Number(at.2.into())),
            (Value::Text("armed".into()), Value::Bool(armed)),
        ],
    }
    .encode_server()
}

impl Game {
    pub(super) fn load_editor_alarms(&mut self) -> io::Result<()> {
        self.sounds.edited_alarms.clear();
        let Some(map) = self.map.as_ref() else {
            return Ok(());
        };
        for (key, bytes) in self.inventory.store().meta_entries(PREFIX)? {
            let at: At = serde_json::from_slice(&bytes)?;
            // Never move an old edit to a different building on a changed map.
            let Some(id) = map.building_id_at(at.0, at.1, at.2) else {
                continue;
            };
            if name(id) != key {
                continue;
            }
            let armed = self
                .inventory
                .store()
                .get(&Self::building_alarm_key(id))
                .is_none();
            if armed {
                self.sounds.initial_alarms.entry(id).or_insert(super::DEFAULT_ALARM_DECAY);
            }
            self.sounds.edited_alarms.insert(id, (at, armed));
        }
        Ok(())
    }

    pub(in crate::game) fn editor_alarm_baseline(&mut self, actor: i16) {
        let states: Vec<_> = self.sounds.edited_alarms.values().copied().collect();
        for (at, armed) in states {
            self.push(
                Target::Player(actor),
                PacketType::ClientCommand,
                state(at, armed),
            );
        }
    }

    fn announce_editor_alarm(&mut self, id: BuildingId, at: At, armed: bool) {
        self.sounds.edited_alarms.insert(id, (at, armed));
        let packet = state(at, armed);
        let recipients: Vec<_> = self
            .positions
            .keys()
            .copied()
            .filter(|&p| self.world_editor_connected(p))
            .collect();
        for player in recipients {
            self.push(
                Target::Player(player),
                PacketType::ClientCommand,
                packet.clone(),
            );
        }
    }

    // Call after the ordinary linked transaction, including powerless
    // consumption where no AddAlarm sound is started.
    pub(in crate::game) fn editor_alarm_consumed(&mut self, at: At) {
        if self.sounds.edited_alarms.is_empty() {
            return;
        }
        let Some(id) = self
            .map
            .as_ref()
            .and_then(|map| map.building_id_at(at.0, at.1, at.2))
        else {
            return;
        };
        let Some(&(anchor, true)) = self.sounds.edited_alarms.get(&id) else {
            return;
        };
        if self
            .inventory
            .store()
            .get(&Self::building_alarm_key(id))
            .is_some()
        {
            self.announce_editor_alarm(id, anchor, false);
        }
    }

    pub(in crate::game) fn editor_set_alarm(&mut self, actor: i16, cmd: &Command) -> Option<()> {
        if !self.world_editor_connected(actor)
            || !self.has_capability(actor, "UseDebugContextMenu")
            || self.dead.contains(&actor)
            || self.pending_player_deaths.contains_key(&actor)
            || cmd.args.len() != 4
        {
            return None;
        }
        let at = (cmd.integer("x")?, cmd.integer("y")?, cmd.integer("z")?);
        let &Value::Bool(armed) = Value::get(&cmd.args, "armed")? else {
            return None;
        };
        if !self.near_site(actor, at, 24.) || !self.house_interaction_allowed(actor, at.0, at.1) {
            return None;
        }
        let map = self.map.as_ref()?;
        map.room_id_at(at.0, at.1, at.2)?;
        let id = map.building_id_at(at.0, at.1, at.2)?;
        let key = Self::building_alarm_key(id);
        let marker = if armed {
            StoreWrite::delete(key)
        } else {
            StoreWrite::put(key, vec![1])
        };
        let edit = StoreWrite::put(Key::Meta(name(id)), serde_json::to_vec(&at).ok()?);
        self.inventory.store_mut().commit(&[marker, edit]).ok()?;
        if armed {
            self.sounds.initial_alarms.entry(id).or_insert(super::DEFAULT_ALARM_DECAY);
        }
        self.announce_editor_alarm(id, at, armed);
        Some(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn editor_alarm_requires_permission_and_survives_until_consumed() {
        let media = nec_game::find_media_dir().unwrap();
        let data = nec_game::GameData::load(&media, "Muldraugh, KY").unwrap();
        let (store, fail) = nec_game::fixtures::store_with_failure_injection(Box::new(
            nec_persist::MemoryStore::new(),
        ));
        let mut game = Game::new(data.inventory(store, 19));
        game.set_world(data.world.clone());
        game.setup_m7_options("", None, None).unwrap();
        game.load_services().unwrap();
        game.set_sandbox(nec_game::population::Sandbox::parse(
            "Alarm = 1,\nElecShutModifier = 14,",
        ));
        game.load_building_alarms().unwrap();
        let login = nec_proto::Login {
            username: "alarmadmin".into(),
            password: crate::game::services::FIXTURE_VERIFIER.into(),
            client_version: "42.23.0".into(),
            auth_type: 1,
        };
        game.login_account(0, std::net::Ipv4Addr::LOCALHOST.into(), &login)
            .unwrap();
        game.prepare_character(0, "alarmadmin", 0, &[], &[], &[])
            .unwrap();
        game.mark_services_joined(0);
        game.positions.insert(0, (10779.5, 9409.5, 0.));
        let at = (10779, 9424, 0);
        let id = data.world.building_id_at(at.0, at.1, at.2).unwrap();
        let request = Command {
            slot: 0,
            module: "NecrodWorldEdit".into(),
            verb: "RequestPropertiesV1".into(),
            args: vec![],
        };
        let edit = |armed| Command {
            verb: "SetAlarmV1".into(),
            args: vec![
                (Value::Text("x".into()), Value::Number(10779.)),
                (Value::Text("y".into()), Value::Number(9424.)),
                (Value::Text("z".into()), Value::Number(0.)),
                (Value::Text("armed".into()), Value::Bool(armed)),
            ],
            slot: 0,
            module: "NecrodWorldEdit".into(),
        };
        game.console_command("setrole alarmadmin admin");
        assert!(game.editor_set_alarm(0, &edit(true)).is_none());
        game.negotiate_world_edit(0, &request);
        game.console_command("setrole alarmadmin user");
        assert!(game.editor_set_alarm(0, &edit(true)).is_none());
        game.console_command("setrole alarmadmin admin");
        game.positions.insert(0, (10779.5, 9300., 0.));
        assert!(game.editor_set_alarm(0, &edit(true)).is_none());
        game.positions.insert(0, (10779.5, 9409.5, 0.));
        game.outbox.clear();
        fail();
        assert!(game.editor_set_alarm(0, &edit(true)).is_none());
        assert!(game.outbox.is_empty() && game.sounds.edited_alarms.is_empty());
        game.editor_set_alarm(0, &edit(true)).unwrap();
        assert_eq!(game.outbox.last().unwrap().payload, state(at, true));
        game.editor_set_alarm(0, &edit(false)).unwrap();
        assert!(game.stage_window_alarm(at, true, &mut Vec::new()).is_none());
        game.editor_set_alarm(0, &edit(true)).unwrap();
        game.world_age = 75.0 * 24.0;
        assert!(game.stage_window_alarm(at, true, &mut Vec::new()).is_some());
        game.load_building_alarms().unwrap();
        assert_eq!(game.sounds.edited_alarms[&id], (at, true));
        let mut writes = Vec::new();
        assert!(game.stage_window_alarm(at, true, &mut writes).is_some());
        game.inventory.store_mut().commit(&writes).unwrap();
        game.editor_alarm_consumed(at);
        assert_eq!(game.outbox.last().unwrap().payload, state(at, false));
        game.load_building_alarms().unwrap();
        assert_eq!(game.sounds.edited_alarms[&id], (at, false));
        assert!(game.stage_window_alarm(at, true, &mut Vec::new()).is_none());
    }
}
