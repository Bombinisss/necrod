//! Negotiated recipient-scoped delivery of authoritative effect visuals.
use super::{Game, Target};
use nec_persist::{Key, StoreWrite};
use nec_proto::{
    table::{Command, Table, Value},
    world_item::{ExplosiveTrap, PlacedTrap},
    PacketType,
};
use std::collections::{HashMap, HashSet};

pub(super) type EffectRecipient = (String, i16);

#[derive(Default)]
pub(super) struct Delivery {
    epoch: Option<String>,
    offered: HashSet<i16>,
    pub(super) ready: HashSet<i16>,
    // Populated only for events actually offered to this recipient.
    pending: HashMap<(i16, String), Key>,
    next_retry: u64,
}
impl Delivery {
    pub(super) fn forget(&mut self, actor: i16) {
        self.offered.remove(&actor);
        self.ready.remove(&actor);
        self.pending.retain(|(recipient, _), _| *recipient != actor);
    }
}
#[derive(serde::Serialize, serde::Deserialize)]
struct Pending {
    #[serde(default)]
    placed: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    remote_order: Option<u64>,
    epoch: String,
    event: String,
    owner: String,
    slot: i16,
    payload: Vec<u8>,
    created: u64,
    expires: u64,
}
fn wall_ms() -> Result<u64, &'static str> {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_err(|_| "effect clock unavailable")?
        .as_millis()
        .try_into()
        .map_err(|_| "effect clock overflow")
}
fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn placed_event_identity(event: &str) -> Option<(i32, u64)> {
    let (placement, cycle) = event.strip_prefix("trap:placed:")?.split_once(':')?;
    let id: i32 = placement.parse().ok()?;
    let activation: u64 = cycle.parse().ok()?;
    (id > 0 && id.to_string() == placement && activation.to_string() == cycle)
        .then_some((id, activation))
}

impl Game {
    fn current_placed_effect(&self, payload: &[u8], placement: i32, cycle: u64) -> Option<PlacedTrap> {
        let packet = ExplosiveTrap::decode(payload).ok()?;
        let (_, item) = packet.item?;
        if self.projectile_cycle(item.id()) != Ok(cycle) {
            return None;
        }
        let at = (packet.position.0, packet.position.1, i32::from(packet.position.2));
        let row = self.object_rows(at).iter().find(|row| row.id == placement)?;
        let body = row.body(None);
        if body.class_id() != 19 {
            return None;
        }
        // The remote index is unused here. The client's live lookup uses the
        // loaded square, tag and item identity instead of a saved index.
        let trap = PlacedTrap::decode(&body.to_remote(row.sprite, at, 0)).ok()?;
        (trap.placement == Some(placement) && trap.item.as_ref().map(|weapon| weapon.id()) == Some(item.id()))
            .then_some(trap)
    }

    fn placed_offer_args(&self, saved: &Pending, args: &mut Table) {
        let Some((placement, cycle)) = placed_event_identity(&saved.event) else {
            return;
        };
        let active = self.current_placed_effect(&saved.payload, placement, cycle);
        args.extend([
            (Value::Text("placement".into()), Value::Number(f64::from(placement))),
            (Value::Text("present".into()), Value::Bool(active.is_some())),
        ]);
        if let Some(trap) = active {
            args.extend([
                (Value::Text("explosionStart".into()), Value::Number(f64::from(trap.explosion_start))),
                (Value::Text("noiseStart".into()), Value::Number(f64::from(trap.noise_start))),
            ]);
        }
    }

    pub(super) fn effect_recipient(&self, actor: i16) -> Option<(&str, i16)> {
        Some((self.names.get(&actor)?.as_str(), *self.slots.get(&actor)?))
    }

    pub(super) fn negotiated_effect_recipients(&self) -> Vec<EffectRecipient> {
        self.effect_delivery.ready.iter().filter_map(|actor| {
            if self.dead.contains(actor) || !self.positions.contains_key(actor) {
                return None;
            }
            self.effect_recipient(*actor).map(|(name, slot)| (name.to_owned(), slot))
        }).collect()
    }

    pub(super) fn instant_effect_delivery_writes(
        &mut self,
        event: &str,
        payload: &[u8],
        recipients: &[EffectRecipient],
    ) -> Result<Vec<StoreWrite>, &'static str> {
        self.effect_delivery_writes_at(event, payload, wall_ms()?, false, recipients, None)
    }
    pub(super) fn placed_effect_delivery_writes(
        &mut self,
        event: &str,
        payload: &[u8],
        remote: Option<(u64, &[EffectRecipient])>,
    ) -> Result<Vec<StoreWrite>, &'static str> {
        if let Some((order, recipients)) = remote {
            return self.effect_delivery_writes_at(event, payload, wall_ms()?, true, recipients, Some(order));
        }
        let recipients = self.negotiated_effect_recipients();
        self.effect_delivery_writes_at(event, payload, wall_ms()?, true, &recipients, None)
    }
    fn effect_delivery_writes_at(
        &mut self,
        event: &str,
        payload: &[u8],
        now: u64,
        placed: bool,
        recipients: &[EffectRecipient],
        remote_order: Option<u64>,
    ) -> Result<Vec<StoreWrite>, &'static str> {
        if event.is_empty() || event.len() > 128 || !event.is_ascii() || payload.len() > 32700 {
            return Err("invalid effect delivery");
        }
        let epoch = self.effect_epoch()?;
        let mut writes = Vec::new();
        for (owner, slot) in recipients {
            let identity = serde_json::to_vec(&(owner, slot, event))
                .map_err(|_| "invalid effect recipient")?;
            let key = Key::Meta(format!("effect:pending:{}", hex(&identity)));
            if self.inventory.store().get(&key).is_some() {
                continue;
            }
            let saved = Pending {
                placed,
                remote_order,
                epoch: epoch.clone(),
                event: event.into(),
                owner: owner.clone(),
                slot: *slot,
                payload: payload.to_vec(),
                created: now,
                expires: now.saturating_add(10_000),
            };
            writes.push(StoreWrite::put(
                key,
                serde_json::to_vec(&saved).map_err(|_| "invalid saved effect")?,
            ));
        }
        Ok(writes)
    }
    pub(super) fn tick_effect_deliveries(&mut self, now: u64) {
        if now < self.effect_delivery.next_retry {
            return;
        }
        self.effect_delivery.next_retry = now.saturating_add(250);
        let result = wall_ms().and_then(|wall| self.deliver_effects_at(wall));
        if let Err(error) = result {
            eprintln!("effect deliveries pending: {error}");
        }
    }
    pub(super) fn deliver_effects_at(&mut self, wall: u64) -> Result<(), &'static str> {
        let entries = self
            .inventory
            .store()
            .meta_entries("effect:pending:")
            .map_err(|_| "cannot load pending effects")?;
        if entries.is_empty() {
            return Ok(());
        }
        let epoch = self.effect_epoch()?;
        let mut pending = Vec::new();
        for (key, bytes) in entries {
            let saved: Pending =
                serde_json::from_slice(&bytes).map_err(|_| "invalid saved effect")?;
            if saved.epoch != epoch
                || saved.event.is_empty()
                || saved.event.len() > 128
                || saved.payload.len() > 32700
                || saved.expires < saved.created
                || saved.expires - saved.created > 10_000
            {
                return Err("invalid saved effect");
            }
            pending.push((Key::Meta(key), saved));
        }
        let expired: Vec<_> = pending
            .iter()
            .filter(|(_, saved)| wall >= saved.expires || wall < saved.created)
            .map(|(key, _)| StoreWrite::delete(key.clone()))
            .collect();
        if !expired.is_empty() {
            self.inventory
                .store_mut()
                .commit(&expired)
                .map_err(|_| "effect expiry save failed")?;
        }
        pending.sort_by_key(|(_, saved)| saved.remote_order);
        for (key, saved) in pending {
            if wall >= saved.expires || wall < saved.created {
                self.effect_delivery
                    .pending
                    .retain(|_, pending_key| pending_key != &key);
                continue;
            }
            let recipient = self.names.iter().find_map(|(&actor, name)| {
                (name == &saved.owner
                    && self.slots.get(&actor) == Some(&saved.slot)
                    && self.effect_delivery.ready.contains(&actor)
                    && self.positions.contains_key(&actor)
                    && !self.dead.contains(&actor))
                .then_some(actor)
            });
            let Some(actor) = recipient else {
                continue;
            };
            let mut args = vec![
                (Value::Text("epoch".into()), Value::Text(epoch.clone())),
                (Value::Text("event".into()), Value::Text(saved.event.clone())),
                (Value::Text("payload".into()), Value::Text(hex(&saved.payload))),
            ];
            if saved.placed {
                self.placed_offer_args(&saved, &mut args);
            }
            self.effect_delivery
                .pending
                .insert((actor, saved.event), key);
            self.push(
                Target::Player(actor),
                PacketType::ClientCommand,
                Command {
                    slot: 0,
                    module: "NecrodEffects".into(),
                    verb: if saved.placed {
                        "PlacedV1"
                    } else {
                        "InstantV1"
                    }
                    .into(),
                    args,
                }
                .encode_server(),
            );
        }
        Ok(())
    }
    pub(super) fn effect_epoch(&mut self) -> Result<String, &'static str> {
        if let Some(epoch) = &self.effect_delivery.epoch {
            return Ok(epoch.clone());
        }
        let key = Key::Meta("effect:world-epoch".into());
        let epoch = if let Some(bytes) = self.inventory.store().get(&key) {
            let epoch = String::from_utf8(bytes).map_err(|_| "invalid effect epoch")?;
            if epoch.is_empty() || epoch.len() > 128 || !epoch.is_ascii() {
                return Err("invalid effect epoch");
            }
            epoch
        } else {
            let now = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_err(|_| "effect epoch clock unavailable")?;
            let epoch = format!("{:x}-{:x}", now.as_nanos(), std::process::id());
            self.inventory
                .store_mut()
                .commit(&[StoreWrite::put(key, epoch.as_bytes().to_vec())])
                .map_err(|_| "effect epoch save failed")?;
            epoch
        };
        self.effect_delivery.epoch = Some(epoch.clone());
        Ok(epoch)
    }

    pub(super) fn on_effect_command(&mut self, actor: i16, command: &Command) {
        if command.verb == "RequestV1" {
            let epoch = match self.effect_epoch() {
                Ok(epoch) => epoch,
                Err(error) => {
                    eprintln!("effect negotiation pending: {error}");
                    return;
                }
            };
            self.effect_delivery.offered.insert(actor);
            self.push(
                Target::Player(actor),
                PacketType::ClientCommand,
                Command {
                    slot: 0,
                    module: "NecrodEffects".into(),
                    verb: "BeginV1".into(),
                    args: vec![(Value::Text("epoch".into()), Value::Text(epoch))],
                }
                .encode_server(),
            );
            return;
        }
        let Some(epoch) = Value::get(&command.args, "epoch").and_then(Value::as_text) else {
            return;
        };
        if self.effect_delivery.epoch.as_deref() != Some(epoch)
            || !self.effect_delivery.offered.contains(&actor)
        {
            return;
        }
        if command.verb == "ReadyV1" {
            self.effect_delivery.ready.insert(actor);
            return;
        }
        if command.verb != "AckV1" || !self.effect_delivery.ready.contains(&actor) {
            return;
        }
        let Some(event) = Value::get(&command.args, "event").and_then(Value::as_text) else {
            return;
        };
        let identity = (actor, event.to_owned());
        let Some(key) = self.effect_delivery.pending.get(&identity).cloned() else {
            return;
        };
        if self
            .inventory
            .store_mut()
            .commit(&[StoreWrite::delete(key)])
            .is_ok()
        {
            self.effect_delivery.pending.remove(&identity);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn command(verb: &str, epoch: &str, event: &str) -> Command {
        Command {
            slot: 0,
            module: "NecrodEffects".into(),
            verb: verb.into(),
            args: vec![
                (Value::Text("epoch".into()), Value::Text(epoch.into())),
                (Value::Text("event".into()), Value::Text(event.into())),
            ],
        }
    }
    fn wire(command: Command) -> Vec<u8> {
        let mut bytes = vec![command.slot];
        bytes.extend(command.encode_server());
        bytes
    }
    #[test]
    fn pending_effect_restores_only_its_original_recipient_and_expires() {
        let mut game = super::super::tests::game();
        game.positions.insert(1, (10.0, 10.0, 0.0));
        game.effect_delivery.ready.insert(1);
        let payload = nec_proto::world_item::ExplosiveTrap {
            position: (10, 10, 0),
            item: Some((1, nec_proto::item::ItemRecord::plain(1, 42))),
        }
        .encode();
        let writes = game
            .effect_delivery_writes_at("throw:42:0", &payload, 1000, false, &game.negotiated_effect_recipients(), None)
            .unwrap();
        assert_eq!(writes.len(), 1);
        game.inventory.store_mut().commit(&writes).unwrap();
        let epoch = game.effect_delivery.epoch.clone().unwrap();
        let mut game = Game::new(game.inventory);
        game.names.insert(9, "bob".into());
        game.slots.insert(9, 0);
        game.positions.insert(9, (10.0, 10.0, 0.0));
        game.names.insert(10, "late-observer".into());
        game.slots.insert(10, 0);
        game.positions.insert(10, (10.0, 10.0, 0.0));
        game.effect_delivery.ready.extend([9, 10]);
        game.deliver_effects_at(1250).unwrap();
        assert_eq!(game.outbox.len(), 1);
        assert_eq!(game.outbox[0].target, Target::Player(9));
        assert!(game
            .effect_delivery
            .pending
            .contains_key(&(9, "throw:42:0".into())));
        game.outbox.clear();
        game.deliver_effects_at(1500).unwrap();
        assert_eq!(game.outbox.len(), 1);
        game.effect_delivery.offered.insert(9);
        game.on_effect_command(9, &command("AckV1", &epoch, "throw:42:0"));
        game.outbox.clear();
        game.deliver_effects_at(1750).unwrap();
        assert!(game.outbox.is_empty());
        assert!(game
            .inventory
            .store()
            .meta_entries("effect:pending:")
            .unwrap()
            .is_empty());
        let writes = game
            .effect_delivery_writes_at("throw:42:1", &payload, 2000, true, &game.negotiated_effect_recipients(), None)
            .unwrap();
        game.inventory.store_mut().commit(&writes).unwrap();
        game.deliver_effects_at(2250).unwrap();
        assert_eq!(game.outbox.len(), 2);
        for outgoing in &game.outbox {
            let mut packet = vec![0];
            packet.extend_from_slice(&outgoing.payload);
            let command = Command::decode(&packet).unwrap();
            assert_eq!(command.verb, "PlacedV1");
            assert!(Value::get(&command.args, "placement").is_none());
            assert!(Value::get(&command.args, "present").is_none());
        }
        game.outbox.clear();
        game.deliver_effects_at(12_000).unwrap();
        assert!(game.outbox.is_empty());
        assert!(game
            .inventory
            .store()
            .meta_entries("effect:pending:")
            .unwrap()
            .is_empty());
        assert!(game.effect_delivery.pending.is_empty());
    }

    #[test]
    fn negotiation_requires_offer_and_acknowledgements_are_recipient_scoped() {
        let mut game = super::super::tests::game();
        game.positions.insert(1, (0.0, 0.0, 0.0));
        game.on_client_command(1, &wire(command("RequestV1", "", "")));
        let epoch = game.effect_delivery.epoch.clone().unwrap();
        assert!(!game.effect_delivery.ready.contains(&1));
        game.on_effect_command(2, &command("ReadyV1", &epoch, ""));
        assert!(!game.effect_delivery.ready.contains(&2));
        game.on_client_command(1, &wire(command("ReadyV1", "stale", "")));
        assert!(!game.effect_delivery.ready.contains(&1));
        game.on_client_command(1, &wire(command("ReadyV1", &epoch, "")));
        assert!(game.effect_delivery.ready.contains(&1));
        let key = Key::Meta("effect:pending:test".into());
        game.inventory
            .store_mut()
            .commit(&[StoreWrite::put(key.clone(), vec![1])])
            .unwrap();
        game.effect_delivery
            .pending
            .insert((1, "throw:42:0".into()), key.clone());
        game.on_effect_command(2, &command("RequestV1", "", ""));
        game.on_effect_command(2, &command("ReadyV1", &epoch, ""));
        game.on_effect_command(2, &command("AckV1", &epoch, "throw:42:0"));
        assert!(game.inventory.store().get(&key).is_some());
        game.on_client_command(1, &wire(command("AckV1", &epoch, "throw:42:0")));
        assert!(game.inventory.store().get(&key).is_none());
        game.effect_delivery.forget(1);
        assert!(!game.effect_delivery.ready.contains(&1));
        let mut game = Game::new(game.inventory);
        assert_eq!(game.effect_epoch().unwrap(), epoch);
    }
}
