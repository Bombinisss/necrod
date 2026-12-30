//! DebugContextMenu mutates whichever local IsoZombie the caller picked.
//! Only the active simulation owner can publish AI and movement to its peers.
//! Do not accept a replacement ZombiePacket, change ownership or grant damage.
use super::{Game, PacketType, Target};
use nec_proto::table::{Command, Value};

impl Game {
    pub(super) fn editor_zombie(&mut self, actor: i16, cmd: &Command) -> Option<()> {
        if cmd.args.len() != 9
            || !self.topology.zombie_editors.contains(&actor)
            || !self.has_capability(actor, "UseDebugContextMenu")
            || !self.has_capability(actor, "ManipulateZombie")
            || self.dead.contains(&actor)
            || self.pending_player_deaths.contains_key(&actor)
        {
            return None;
        }
        let id = i16::try_from(cmd.integer("id")?).ok()?;
        let owner = self.zombies.owner_of(id)?;
        if !self.topology.zombie_editors.contains(&owner)
            || self.zombie_death_pending(id)
            || self.zombies.health(id)? <= 0.0
        {
            return None;
        }
        let zombie = self.zombies.packet(id)?;
        let (x, y, z) = zombie.current_position();
        let pos = super::position_square([x, y, f32::from(z)])?;
        if zombie.outfit_id != cmd.integer("outfit")?
            || z as i32 != cmd.integer("z")?
            || (x - cmd.integer("x")? as f32 - 0.5).hypot(y - cmd.integer("y")? as f32 - 0.5) > 3.0
            || !self.near_site(actor, pos, 24.0)
            || !self.house_interaction_allowed(actor, pos.0, pos.1)
        {
            return None;
        }
        let op = cmd.text("op")?;
        let Value::Bool(value) = Value::get(&cmd.args, "value")? else {
            return None;
        };
        let (tx, ty) = (cmd.integer("tx")?, cmd.integer("ty")?);
        // NetworkZombieVariables.Flag ordinals. ZombieOnGroundState.enter
        // calls die() on a fake-dead zombie. Never turn a pose toggle into
        // a client-only death. Existing corpse edits have a separate path.
        let flags = zombie.boolean_variables.unwrap_or_default();
        let fake_dead = flags & 1 != 0;
        let prone = flags & ((1 << 3) | (1 << 8)) != 0;
        if (op == "FakeDead" && *value && prone)
            || (fake_dead && (op == "KnockDown" || (op == "Crawling" && *value)))
        {
            return None;
        }
        match op {
            "Walk" => {
                let to = (tx, ty, pos.2);
                if !self.near_site(actor, to, 24.0)
                    || !self.house_interaction_allowed(actor, tx, ty)
                    || self.site(to).is_none()
                {
                    return None;
                }
            }
            "CanWalk"
            | "Crawling"
            | "CanCrawlUnderVehicle"
            | "Useless"
            | "FakeDead"
            | "KnockDown"
            | "Fire"
                if tx == 0 && ty == 0 =>
            {
                ()
            }
            _ => return None,
        }
        let n = |name: &str, num: i32| (Value::Text(name.into()), Value::Number(num.into()));
        let msg = Command {
            slot: 0,
            module: "NecrodWorldEdit".into(),
            verb: "ApplyZombieV1".into(),
            args: vec![
                n("version", 1),
                n("id", id.into()),
                n("outfit", zombie.outfit_id),
                n("x", pos.0),
                n("y", pos.1),
                n("z", pos.2),
                n("tx", tx),
                n("ty", ty),
                (Value::Text("op".into()), Value::Text(op.into())),
                (Value::Text("value".into()), Value::Bool(*value)),
            ],
        }
        .encode_server();
        // NetworkZombieVariables has no crawl-under bit. ZombieFall only
        // corrects corpse orientation, it cannot start a live knockdown.
        // Play these two local changes on negotiated replicas as well.
        if matches!(op, "CanCrawlUnderVehicle" | "KnockDown") {
            for peer in self.m8_recipients(pos, 88.0) {
                if peer != owner && self.topology.zombie_editors.contains(&peer) {
                    self.push(Target::Player(peer), PacketType::ClientCommand, msg.clone());
                }
            }
        }
        self.push(Target::Player(owner), PacketType::ClientCommand, msg);
        Some(())
    }
}
