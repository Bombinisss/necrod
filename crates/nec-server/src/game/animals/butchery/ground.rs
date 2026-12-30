//! Inventory context-menu continuations and harvesting a ground skeleton.
use super::*;
use crate::game::topology::position_square;

#[derive(Clone, Copy, PartialEq, Debug)]
pub(in crate::game::animals) enum FollowUp {
    Butcher,
    Bones,
}

impl Record {
    pub(in crate::game::animals) fn feathers<'a>(
        &self,
        species: &'a Species,
    ) -> Option<(&'a str, u16)> {
        let (kind, max) = species.breeds.get(self.breed(species))?.feathers.as_ref()?;
        // IsoAnimal.getFeatherNumber truncates the scaled breed maximum.
        Some((kind, (f32::from(*max) * self.size(species)) as u16))
    }
}

impl Game {
    fn has_butchery_knife(&self, contents: &ItemContainerData, depth: u8) -> bool {
        contents.items.iter().any(|item| {
            let Some(info) = self.inventory.catalog().info(item.registry_id()) else {
                return false;
            };
            (item.condition() != Some(0)
                && info.script.tags.iter().any(|t| t == "base:butcheranimal"))
                || (depth < 16
                    && info.script.kind == "container"
                    && item
                        .bag()
                        .is_some_and(|bag| self.has_butchery_knife(&bag.contents, depth + 1)))
        })
    }

    pub(in crate::game::animals) fn check_carcass_drop(
        &mut self,
        actor: i16,
        source: &ItemRef,
        next: FollowUp,
    ) -> Result<(i16, At), &'static str> {
        let &(x, y, z) = self.positions.get(&actor).ok_or("missing actor position")?;
        let at = position_square([x, y, z]).ok_or("invalid drop position")?;
        let floor = ContainerId::Floor {
            x: at.0,
            y: at.1,
            z: at.2 as i8,
            squares: Vec::new(),
        };
        if self.seated_position(actor).is_some()
            || self.pending_player_deaths.contains_key(&actor)
            || !self.services.house_container_allowed(actor, &floor)
        {
            return Err("unavailable drop square");
        }
        self.read_butchery_item(actor, source)?;
        if next == FollowUp::Butcher {
            let bag = self
                .inventory
                .player_inventory(actor)
                .ok_or("missing player inventory")?;
            if !self.has_butchery_knife(&bag, 0) {
                return Err("no usable butchering knife");
            }
        }
        let (id, record) = self.check_carcass_item_source(actor, source)?;
        let c = record.carcass.as_ref().ok_or("missing stored body")?;
        if !matches!(next, FollowUp::Butcher if c.meat)
            && !matches!(next, FollowUp::Bones if record.editor_skeleton || c.exhausted())
        {
            return Err("wrong carcass state");
        }
        Ok((id, at))
    }

    pub(in crate::game::animals) fn drop_carcass(
        &mut self,
        actor: i16,
        source: ItemRef,
        next: FollowUp,
    ) -> Result<(), &'static str> {
        let (id, at) = self.check_carcass_drop(actor, &source, next)?;
        let mut record = self.animals.records[&id].clone();
        record.position = [at.0 as f32 + 0.5, at.1 as f32 + 0.5, at.2 as f32];
        let current = self.hands.get(&actor).copied().unwrap_or((-1, -1));
        let clear = |v| if v == source.1 { -1 } else { v };
        let hands = (clear(current.0), clear(current.1));
        let mut writes = Vec::new();
        if hands != current {
            writes.push(
                self.hand_profile_write(actor, hands)
                    .map_err(|_| "missing hand profile")?,
            );
        }
        let edits = vec![ItemEdit {
            container: source.0,
            remove: Some(source.1),
            insert: None,
        }];
        let (id, packet) = self.restore_ground_body(id, at, record, writes, &edits)?;
        if hands != current {
            self.set_hotbar_aware_hands(actor, hands);
        }
        self.publish_item_edits(actor, edits);
        if hands != current {
            self.send_equip(actor, Target::Near);
        }
        self.announce_m8_square(at, PacketType::AddCorpseToMap, packet);
        // ServerCommands.lua resolves the object ID immediately, so give the
        // owning player the continuation only after publishing the body.
        let verb = match next {
            FollowUp::Butcher => "butcher",
            FollowUp::Bones => "getBones",
        };
        let cmd = table::Command {
            slot: 0,
            module: "animalCorpse".into(),
            verb: verb.into(),
            args: vec![
                (
                    Value::Text("corpse".into()),
                    Value::DeadBody(id, lifecycle::DEAD_BODY_TYPE),
                ),
                (Value::Text("onlineID".into()), Value::Number(actor.into())),
            ],
        };
        self.push(
            Target::Player(actor),
            PacketType::ClientCommand,
            cmd.encode_server(),
        );
        Ok(())
    }

    pub(in crate::game::animals) fn check_animal_bones(
        &self,
        actor: i16,
        identity: (i16, u8),
    ) -> Result<CorpseSquare, &'static str> {
        let square = self
            .find_butchery_body(actor, identity)
            .ok_or("animal skeleton out of reach")?;
        let (_, record) = self
            .ground_carcass(identity.0)
            .ok_or("missing animal skeleton")?;
        if !record.editor_skeleton && !record.carcass.as_ref().is_some_and(Carcass::exhausted) {
            return Err("not an animal skeleton");
        }
        Ok(square)
    }

    pub(in crate::game::animals) fn take_animal_bones(
        &mut self,
        actor: i16,
        identity: (i16, u8),
    ) -> Result<(), &'static str> {
        let square = self.check_animal_bones(actor, identity)?;
        let record = self
            .ground_carcass(identity.0)
            .ok_or("missing skeleton")?
            .1
            .clone();
        let species = self
            .animals
            .species
            .get(&record.kind)
            .ok_or("unknown skeleton species")?
            .clone();
        let mut body = self.bodies.get(&actor).cloned().ok_or("missing actor")?;
        let mut edits = self.harvest_parts(actor, &record, &species, &mut body.condition)?;
        if record
            .carcass
            .as_ref()
            .is_some_and(|c| c.skull_remaining || c.head)
        {
            if let Some(skull) = &record.parts(&species).skull {
                edits.push(self.animal_reward(actor, skull)?);
            }
        }
        let profile = self
            .profile_write(actor, &body)
            .ok_or("cannot save butchery XP")?;
        self.retire_ground_carcass_with(identity.0, |game, mut writes| {
            writes.push(profile);
            game.inventory
                .retire_corpse_with_edits(square, &edits, writes)
                .map_err(|_| "cannot commit bone harvest")
        })?;
        self.publish_butcher_xp(actor, body);
        self.publish_item_edits(actor, edits);
        self.tell_carcass_removed((square.x, square.y, square.z), identity);
        Ok(())
    }
}
