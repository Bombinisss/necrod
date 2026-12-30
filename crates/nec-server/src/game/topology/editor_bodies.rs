//! DebugContextMenu's three local IsoDeadBody operations. The two flags
//! are preconditions as well as the desired toggle's starting state.
use super::{Game, PacketType, Target};
use nec_persist::StoreWrite;
use nec_proto::{
    lifecycle::{DeadBody, DEAD_BODY_TYPE},
    table::{Command, Value},
};

impl Game {
    pub(super) fn editor_body(&mut self, actor: i16, command: &Command) -> Option<()> {
        if command.args.len() != 7
            || !self.topology.property_editors.contains(&actor)
            || !self.has_capability(actor, "UseDebugContextMenu")
            || self.dead.contains(&actor)
            || self.pending_player_deaths.contains_key(&actor)
        {
            return None;
        }
        let id = i16::try_from(command.integer("id")?).ok()?;
        let mut record = self.nearby_body(actor, (id, DEAD_BODY_TYPE), 24.)?;
        let square = record.square;
        let at = (square.x, square.y, square.z);
        if at
            != (
                command.integer("x")?,
                command.integer("y")?,
                command.integer("z")?,
            )
        {
            return None;
        }
        let &Value::Bool(crawl) = Value::get(&command.args, "crawling")? else {
            return None;
        };
        let &Value::Bool(fake) = Value::get(&command.args, "fake")? else {
            return None;
        };
        let field = command.text("field")?;
        let Some(body) = DeadBody::saved_human(&record.appearance).ok()? else {
            if field != "ReanimateCorpse" || !self.has_capability(actor, "AnimalCheats") {
                return None;
            }
            return self.raise_ground_animal(square, id);
        };
        let cap = if body.was_zombie {
            "ManipulateZombie"
        } else {
            "ConnectWithDebug"
        };
        if !self.has_capability(actor, cap) || (body.crawling, body.fake_dead) != (crawl, fake) {
            return None;
        }
        let (crawl, fake) = match field {
            "DeadBodyToggleCrawling" => (!crawl, fake),
            "DeadBodyToggleFakeDead" => {
                if !fake {
                    let tiles = self.map.as_ref()?.tiles();
                    if self.sandbox.disable_fake_dead == 3
                        || self.site(at)?.sprites.iter().any(|&s| tiles.is_stair(s))
                        || self
                            .object_rows(at)
                            .iter()
                            .any(|o| tiles.is_stair(o.sprite))
                    {
                        return None;
                    }
                }
                (crawl, !fake)
            }
            "ReanimateCorpse" => {
                // Stock branches on isFakeDead(), not on the original role.
                let raised = if fake {
                    self.wake_fake_dead(square, id, &body)
                } else {
                    self.raise_editor_body(id, &body)
                };
                if raised {
                    self.corpse_expiry.forget(id);
                }
                return raised.then_some(());
            }
            _ => return None,
        };
        DeadBody::set_saved_posture(&mut record.appearance, crawl, fake).ok()?;
        self.inventory
            .store_mut()
            .commit(&[StoreWrite::update_corpse(square, record.appearance)])
            .ok()?;
        // Never remove and re-add a body just to flip flags. That would move
        // stacked corpses between indices and invalidate active loot windows.
        let packet = Command {
            slot: 0,
            module: "NecrodWorldEdit".into(),
            verb: "BodyStateV1".into(),
            args: vec![
                (Value::Text("version".into()), Value::Number(1.)),
                (Value::Text("id".into()), Value::Number(id.into())),
                (Value::Text("x".into()), Value::Number(at.0.into())),
                (Value::Text("y".into()), Value::Number(at.1.into())),
                (Value::Text("z".into()), Value::Number(at.2.into())),
                (Value::Text("crawling".into()), Value::Bool(crawl)),
                (Value::Text("fake".into()), Value::Bool(fake)),
            ],
        }
        .encode_server();
        for viewer in self.m8_recipients(at, 88.) {
            if self.topology.property_editors.contains(&viewer) {
                self.push(
                    Target::Player(viewer),
                    PacketType::ClientCommand,
                    packet.clone(),
                );
            }
        }
        Some(())
    }
}
