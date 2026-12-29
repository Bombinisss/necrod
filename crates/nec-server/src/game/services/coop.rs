use super::{canonical, Game};
use nec_game::inventory::Inventory;
use nec_persist::{Key, StoreWrite};

type Position = (f32, f32, f32);

/// The authenticated account owns the save slot. The co-op name arrives
/// later in ConnectCoop and must never select an account or a role.
pub(in crate::game) struct LocalPlayer {
    owner: i16,
    slot: u8,
    spawn: Position,
    alias: Option<String>,
    entered: bool,
}

// network.fields.character.Player.isInvalidOnlineId rejects IDs >= 1024
// even though the wire representation is a signed short.
const ONLINE_LIMIT: i16 = 1024;

impl Game {
    fn free_player_id(&self, id: i16) -> bool {
        (0..ONLINE_LIMIT).contains(&id)
            && !self.transport_ids.contains(&id)
            && !self.services.online.contains_key(&id)
            && !self.slots.contains_key(&id)
            && !self.locals.contains_key(&id)
            && !self.delayed_exits.contains_key(&id)
    }

    pub(crate) fn claim_transport_id(&mut self) -> Option<i16> {
        // Preserve the usual primary/three guest layout on stock-sized
        // servers. Larger worlds allocate guest IDs only on demand.
        let stride = if self.max_players() > 254 { 1 } else { 4 };
        for _ in 0..ONLINE_LIMIT / stride {
            let id = self.next_online_id;
            self.next_online_id = (id + stride) % ONLINE_LIMIT;
            if self.free_player_id(id) {
                self.transport_ids.insert(id);
                return Some(id);
            }
        }
        // A live capacity change or guest may occupy a preferred primary.
        let id = (0..ONLINE_LIMIT).find(|&id| self.free_player_id(id))?;
        self.transport_ids.insert(id);
        Some(id)
    }

    pub(crate) fn release_transport_id(&mut self, id: i16) {
        self.transport_ids.remove(&id);
    }

    fn local_id(&self, owner: i16, slot: u8) -> Option<i16> {
        self.locals.iter().find_map(|(&id, p)| (p.owner == owner && p.slot == slot).then_some(id))
    }

    pub(crate) fn connection_owner(&self, id: i16) -> i16 {
        self.locals.get(&id).map_or(id, |p| p.owner)
    }

    pub(in crate::game) fn release_locals(&mut self, owner: i16) {
        self.locals.remove(&owner);
        if self.locals.is_empty() {
            return;
        }
        let children: Vec<_> = self
            .locals
            .iter()
            .filter_map(|(&id, p)| (p.owner == owner).then_some(id))
            .collect();
        for id in children {
            self.session_gone(id);
        }
    }

    pub(super) fn coop_count(&self) -> usize {
        self.locals.values().filter(|p| p.alias.is_some()).count()
    }

    // ConnectCoop stage one fills UdpConnection.usernames before the
    // character enters. Both PlayersCommand and ScoreboardUpdate use it.
    pub(super) fn roster_names<'a>(&'a self, owner: i16, primary: &'a str) -> impl Iterator<Item = &'a str> {
        std::iter::once(primary).chain((1..4u8).filter_map(move |slot| {
            let local = self.locals.get(&self.local_id(owner, slot)?)?;
            local.alias.as_deref()
        }))
    }

    pub(super) fn coop_name_used(&self, key: &str) -> bool {
        self.locals
            .values()
            .any(|p| p.alias.as_ref().is_some_and(|s| canonical(s) == key))
    }

    // GameServer.getPlayerByUserNameForCommand scans entered characters,
    // including the non-primary slots. Keep aliases out of account lookup.
    pub(super) fn local_command_target(&self, name: &str) -> Option<(i16, &str)> {
        let key = canonical(name);
        self.locals.iter().find_map(|(&id, local)| {
            let alias = local.alias.as_deref()?;
            (local.entered && !self.delayed_exits.contains_key(&local.owner)
                && canonical(alias) == key).then_some((id, alias))
        })
    }

    pub(crate) fn local_player(&self, owner: i16, slot: u8) -> Option<i16> {
        if self.slots.get(&owner) == Some(&i16::from(slot)) {
            return Some(owner);
        }
        self.locals
            .iter()
            .find_map(|(&id, p)| (p.owner == owner && p.slot == slot && p.entered).then_some(id))
    }

    pub(crate) fn secondary_slot(&self, owner: i16, slot: u8) -> bool {
        (1..4).contains(&slot) && self.slots.get(&owner) == Some(&0)
    }

    pub(crate) fn available_local(
        &self,
        owner: i16,
        slot: u8,
        account: &str,
        restoring: bool,
    ) -> Option<i16> {
        if !self.secondary_slot(owner, slot) {
            return None;
        }
        let id = if let Some(id) = self.local_id(owner, slot) {
            if !self.locals[&id].entered || !self.can_respawn(id, slot) {
                return None;
            }
            id
        } else {
            owner.checked_add(i16::from(slot))
                .filter(|&id| self.free_player_id(id))
                .or_else(|| (0..ONLINE_LIMIT).rev().find(|&id| self.free_player_id(id)))?
        };
        if !restoring
            && self
                .inventory
                .store()
                .get(&Inventory::player_profile_key(account, slot))
                .is_some()
        {
            return None;
        }
        Some(id)
    }

    // Stock networkPlayers.splitUsername is a display alias. Only the
    // authenticated account and slot select the saved character.
    fn local_alias_key(&self, id: i16) -> Option<Key> {
        let Key::Meta(profile) = self.inventory.loaded_player_profile_key(id)? else {
            return None;
        };
        Some(Key::Meta(format!("coop-name:{profile}")))
    }

    pub(in crate::game) fn local_alias_write(&self, id: i16) -> Option<StoreWrite> {
        let name = self.locals.get(&id)?.alias.as_ref()?;
        Some(StoreWrite::put(self.local_alias_key(id)?, name.as_bytes().to_vec()))
    }

    pub(crate) fn saved_local_alias(&self, id: i16, slot: u8) -> String {
        self.local_alias_key(id)
            .and_then(|key| self.inventory.store().get(&key))
            .and_then(|bytes| String::from_utf8(bytes).ok())
            .filter(|name| !name.is_empty())
            .unwrap_or_else(|| format!("Player{}", u16::from(slot) + 1))
    }

    pub(crate) fn stage_local(&mut self, owner: i16, id: i16, slot: u8, spawn: Position) {
        self.locals.insert(
            id,
            LocalPlayer {
                owner,
                slot,
                spawn,
                alias: None,
                entered: false,
            },
        );
    }

    pub(crate) fn cancel_pending_local(&mut self, owner: i16, slot: u8) {
        if let Some(id) = self.local_id(owner, slot) {
            if self
                .locals
                .get(&id)
                .is_some_and(|p| p.owner == owner && !p.entered)
            {
                self.session_gone(id);
            }
        }
    }

    fn pending_local(&self, owner: i16, slot: u8) -> Result<i16, String> {
        if !self.services.options.flag("AllowCoop") {
            return Err("Coop players not allowed".into());
        }
        if !self.secondary_slot(owner, slot) {
            return Err("Invalid coop player index".into());
        }
        let id = self.local_id(owner, slot).ok_or("Coop player login wasn't received")?;
        let p = &self.locals[&id];
        if p.entered {
            return Err(format!("Coop player {}/4 already exists", slot + 1));
        }
        Ok(id)
    }

    pub(crate) fn reserve_local(
        &mut self,
        owner: i16,
        slot: u8,
        name: String,
        position: (f32, f32),
        width: u8,
    ) -> Result<(), String> {
        let id = self.pending_local(owner, slot)?;
        let p = &self.locals[&id];
        if (p.spawn.0, p.spawn.1) != position {
            return Err("Incorrect replacement spawn position".into());
        }
        if name.trim().is_empty() {
            return Err("No username given".into());
        }
        if p.alias.as_ref() == Some(&name) {
            return Ok(());
        }
        let key = canonical(&name);
        if self.coop_name_used(&key)
            || self
                .services
                .online
                .values()
                .any(|o| canonical(&o.username) == key)
            || self.services.accounts.users.contains_key(&key)
            || self.services.accounts.dropped.contains_key(&key)
        {
            return Err(format!("User \"{name}\" already connected"));
        }
        if p.alias.is_none()
            && self.services.online.len() + self.coop_count() >= self.max_players() as usize
        {
            return Err("Server is full".into());
        }
        self.locals.get_mut(&id).unwrap().alias = Some(name);
        self.reserve_population_view(id, position, width);
        Ok(())
    }

    pub(crate) fn enter_local(
        &mut self,
        owner: i16,
        slot: u8,
        width: u8,
    ) -> Result<(i16, Position, String), String> {
        let id = self.pending_local(owner, slot)?;
        let p = &self.locals[&id];
        let name = p.alias.clone().ok_or("Coop player login wasn't received")?;
        let spawn = p.spawn;
        self.finish_respawn(id);
        self.names.insert(id, name.clone());
        self.set_relevant_range(id, width.clamp(12, 20));
        self.set_animal_view_width(id, width);
        if !self.player_ready(id, spawn) {
            return Err("Could not save your character".into());
        }
        self.locals.get_mut(&id).unwrap().entered = true;
        Ok((id, spawn, name))
    }
}
