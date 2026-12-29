//! A windup cue for nearby opted-in observers. PlayerHit remains the only
//! combat result. There is deliberately no target, impact or damage field.
use super::{Game, Target};
use nec_proto::{
    table::{Command, Value},
    PacketType,
};
use std::time::{Duration, Instant};

#[derive(Default)]
pub(super) struct Receiver {
    enabled: bool,
    miss_style: bool,
    last: Option<Instant>,
}

fn event(verb: &str, values: &[(&str, i32)]) -> Vec<u8> {
    Command {
        slot: 0,
        module: "NecrodMovement".into(),
        verb: verb.into(),
        args: values
            .iter()
            .map(|(k, v)| (Value::Text((*k).into()), Value::Number(f64::from(*v))))
            .collect(),
    }
    .encode_server()
}

impl Game {
    pub fn offer_swing_previews(&mut self, player: i16) {
        self.swing_previews.entry(player).or_default();
    }

    // on_client_command has already validated the session, slot and live actor.
    pub(super) fn on_swing_command(&mut self, actor: i16, command: &Command, now: Instant) {
        let Some(sender) = self.swing_previews.get_mut(&actor) else {
            return;
        };
        if !sender.enabled {
            if command.verb == "RequestSwingV1" && command.args.is_empty() {
                sender.enabled = true;
                self.push(
                    Target::Player(actor),
                    PacketType::ClientCommand,
                    event("EnableSwingV1", &[("version", 1), ("missStyle", 1)]),
                );
            }
            return;
        }
        // Older clients understand only the three original styles. Wait for
        // an explicit acknowledgement before sending or accepting style 3.
        if command.verb == "RequestMissV1" && command.args.is_empty() {
            sender.miss_style = true;
            return;
        }
        if command.verb != "WindupV1"
            || command.args.len() != 2
            || sender.last.is_some_and(|last| {
                now.saturating_duration_since(last) < Duration::from_millis(150)
            })
        {
            return;
        }
        let (Some(style @ 0..=3), Some(rate @ 200..=3000)) =
            (command.integer("style"), command.integer("rate"))
        else {
            return;
        };
        if style == 3 && !sender.miss_style {
            return;
        }
        let Some(&(x, y, z)) = self.positions.get(&actor) else {
            return;
        };
        sender.last = Some(now);
        let mut payload = None;
        for (&id, receiver) in &self.swing_previews {
            if !receiver.enabled
                || (style == 3 && !receiver.miss_style)
                || id == actor
                || !self.remote_players.contains(&(id, actor))
                || self.dead.contains(&id)
            {
                continue;
            }
            let Some(&(a, b, c)) = self.positions.get(&id) else {
                continue;
            };
            let distance_squared = (a - x).powi(2) + (b - y).powi(2);
            if c != z || !(0.0..=32.0 * 32.0).contains(&distance_squared) {
                continue;
            }
            let message = payload.get_or_insert_with(|| {
                event(
                    "WindupV1",
                    &[
                        ("actor", i32::from(actor)),
                        ("style", style),
                        ("rate", rate),
                    ],
                )
            });
            self.outbox.push(super::Outgoing {
                target: Target::Player(id),
                kind: PacketType::ClientCommand,
                payload: message.clone(),
                ordered_with_profile: false,
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn send(g: &mut Game, id: i16, slot: u8, name: &str, fields: &[(&str, i32)]) {
        let mut bytes = vec![slot];
        bytes.extend(event(name, fields));
        g.on_client_command(id, &bytes);
    }
    fn fixture() -> Game {
        let mut g = super::super::tests::game();
        for id in 1..=7 {
            g.slots.insert(id, 0);
            g.positions.insert(id, (12.0, 12.0, 0.0));
            if id != 3 {
                g.offer_swing_previews(id);
            }
            if id != 4 {
                g.remote_players.insert((id, 1));
            }
            if id != 7 {
                send(&mut g, id, 0, "RequestSwingV1", &[]);
            }
        }
        g.positions.insert(5, (45.0, 12.0, 0.0));
        g.positions.insert(6, (12.0, 12.0, 1.0));
        g.outbox.clear();
        g
    }
    const FIELDS: &[(&str, i32)] = &[("style", 1), ("rate", 1120)];
    #[test]
    fn miss_animation_requires_both_opt_ins_and_does_not_decide_a_hit() {
        let mut g = fixture();
        let miss = &[("style", 3), ("rate", 950)];
        send(&mut g, 7, 0, "RequestSwingV1", &[]);
        assert_eq!(
            g.outbox.pop().unwrap().payload,
            event("EnableSwingV1", &[("version", 1), ("missStyle", 1)])
        );
        send(&mut g, 2, 0, "RequestMissV1", &[]);
        send(&mut g, 1, 0, "WindupV1", miss);
        assert!(g.outbox.is_empty());
        send(&mut g, 1, 0, "RequestMissV1", &[]);
        send(&mut g, 1, 0, "WindupV1", &[("style", 4), ("rate", 950)]);
        send(&mut g, 1, 0, "WindupV1", miss);
        send(&mut g, 1, 0, "WindupV1", miss);
        assert_eq!(g.outbox.len(), 1);
        let message = &g.outbox[0];
        assert_eq!(message.target, Target::Player(2));
        assert_eq!(message.kind, PacketType::ClientCommand);
        assert_eq!(
            message.payload,
            event("WindupV1", &[("actor", 1), ("style", 3), ("rate", 950)])
        );
        assert!(g.dead.is_empty());
        g.session_gone(1);
        g.offer_swing_previews(1);
        assert!(!g.swing_previews[&1].miss_style);
    }
    #[test]
    fn only_nearby_discovered_opted_in_peers_see_authenticated_cue_once() {
        let mut g = fixture();
        let before = g.positions.clone();
        send(&mut g, 1, 0, "WindupV1", FIELDS);
        send(&mut g, 1, 0, "WindupV1", FIELDS);
        assert_eq!(g.outbox.len(), 1);
        let msg = &g.outbox[0];
        assert_eq!(msg.target, Target::Player(2));
        assert_eq!(msg.kind, PacketType::ClientCommand);
        assert_eq!(
            msg.payload,
            event("WindupV1", &[("actor", 1), ("style", 1), ("rate", 1120)])
        );
        assert_eq!(g.positions, before);
        assert!(g.dead.is_empty());
    }
    #[test]
    fn invalid_or_stale_previews_cannot_announce_a_swing() {
        let mut g = fixture();
        send(&mut g, 1, 1, "WindupV1", FIELDS);
        send(
            &mut g,
            1,
            0,
            "WindupV1",
            &[("actor", 3), ("style", 0), ("rate", 1000)],
        );
        send(&mut g, 1, 0, "WindupV1", &[("style", 6), ("rate", 1000)]);
        send(&mut g, 1, 0, "WindupV1", &[("style", 0), ("rate", 0)]);
        send(&mut g, 3, 0, "RequestSwingV1", &[]);
        send(&mut g, 7, 0, "WindupV1", FIELDS);
        g.dead.insert(1);
        send(&mut g, 1, 0, "WindupV1", FIELDS);
        assert!(g.outbox.is_empty());
        g.dead.remove(&1);
        g.session_gone(1);
        assert!(!g.swing_previews.contains_key(&1));
    }
}
