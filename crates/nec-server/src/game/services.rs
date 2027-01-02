//! Authenticated multiplayer services, driven by the world executor.

mod accounts;
mod admin;
mod voice;
mod capabilities;
mod chat;
mod help;
mod scripts;
pub(super) mod coop;
mod groups;
mod identity;
mod ingress;
mod login_queue;
mod options;
mod sandbox;
mod staff_modes;
mod experience;
mod player_traits;
mod body_stats;
mod validation;
mod remove_item;
mod inventory_admin;
mod trading;
mod teleport;
mod save;
mod moderation;
mod hordes;
mod trash;
mod world_map;
mod visited;
mod worldgen;
mod hidden_authors;
mod map_symbols;
#[cfg(test)]
mod tests;

use std::collections::BTreeMap;
use std::io;
use std::net::IpAddr;

use nec_persist::{Key, Store, StoreWrite};
use nec_proto::services::{put_i16, put_utf, Reader};
use nec_proto::{Login, PacketType};
use serde::{de::DeserializeOwned, Serialize};

use super::{Game, Target};
use accounts::{Accounts, Role};

const ACCOUNTS_KEY: &str = "m7:accounts:v1";
const UNLIMITED_ENDURANCE: usize = 5;
const UNLIMITED_CARRY: usize = 8;
const BUILD_CHEAT: usize = 9;
// CheatType ordinal -> existing service state index. The old force and role
// label fields are not cheats. Keep the two animal toggles distinct.
const CHEAT_FLAGS: [usize; 25] = [
    3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 15, 14, 16, 20, 17, 18, 19, 2, 21, 22, 26, 23, 24, 25,
];

fn player_cheats(flags: &[u8; 27]) -> nec_proto::join::PlayerCheats {
    nec_proto::join::PlayerCheats(CHEAT_FLAGS.map(|index| flags[index] != 0))
}

const FLAGS: [Option<&str>; 27] = [
    None,
    Some("ToggleWriteRoleNameAbove"),
    Some("UseZombieDontAttackCheat"),
    Some("ToggleGodModHimself"),
    Some("ToggleInvisibleHimself"),
    Some("ToggleUnlimitedEndurance"),
    Some("ToggleUnlimitedAmmo"),
    Some("ToggleKnowAllRecipes"),
    Some("ToggleUnlimitedCarry"),
    Some("UseBuildCheat"),
    Some("UseFarmingCheat"),
    Some("UseFishingCheat"),
    Some("UseHealthCheat"),
    Some("UseMechanicsCheat"),
    Some("UseMovablesCheat"),
    Some("UseFastMoveCheat"),
    Some("UseTimedActionInstantCheat"),
    Some("ToggleNoclipHimself"),
    Some("CanSeeAll"),
    Some("CanHearAll"),
    Some("UseBrushToolManager"),
    Some("UseLootZed"),
    Some("UseLootLog"),
    Some("AnimalCheats"),
    Some("AnimalCheats"),
    Some("ClimateManager"),
    Some("UseDebugContextMenu"),
];
// Generated from the stock JAR using the synthetic password "necrod-fixture".
#[cfg(test)]
pub(in crate::game) const FIXTURE_VERIFIER: &str =
    "$2a$12$O/BFHoDFPrfFaNPAACmWpue3IsWROyAM2QCtEdqNYSo3L8DgVaNTG";

pub(super) struct Services {
    voice: voice::Settings,
    ingress: ingress::Ingress,
    accounts: Accounts,
    online: BTreeMap<i16, Online>,
    // Default admins first, then descending role position. Only reliable
    // motion needs the remote observers outside normal spatial relevance.
    motion_ranks: std::sync::OnceLock<Vec<(bool, i32, i16)>>,
    queue: login_queue::LoginQueue,
    // SafetySystemManager retains choices across connections, not server restarts.
    saved_safety: std::collections::VecDeque<(String, bool, u64)>,
    map: world_map::WorldMap,
    visited: BTreeMap<String, visited::Grid>,
    symbols: nec_proto::map_symbols::Symbols,
    options: options::Options,
    last_scheduled_save_ms: u64,
    generator: worldgen::Generator,
    media: Option<std::path::PathBuf>,
    map_scripts: nec_game::map_scripts::MapScripts,
    sandbox_preset: String,
    sandbox_file: BTreeMap<String, String>,
    sandbox_wire: Option<BTreeMap<String, String>>,
    chat: chat::Chats,
    help: help::Help,
    groups: groups::Groups,
    group_sessions: groups::GroupSessions,
    trades: trading::Trades,
    tickets: admin::Tickets,
    pvp_events: admin::PvpEvents,
    world_name: String,
    login_failures: BTreeMap<IpAddr, (u64, u8)>,
}

impl Default for Services {
    fn default() -> Self {
        Self {
            voice: Default::default(),
            ingress: ingress::Ingress::default(),
            accounts: Accounts::default(),
            online: BTreeMap::new(),
            motion_ranks: Default::default(),
            queue: Default::default(),
            saved_safety: Default::default(),
            map: world_map::WorldMap::default(),
            visited: BTreeMap::new(),
            symbols: Default::default(),
            options: options::Options::default(),
            last_scheduled_save_ms: 0,
            generator: Default::default(),
            media: None,
            map_scripts: Default::default(),
            sandbox_preset: nec_game::population::DEFAULT_PRESET.to_owned(),
            sandbox_file: BTreeMap::new(),
            sandbox_wire: None,
            chat: chat::Chats::default(),
            help: Default::default(),
            groups: groups::Groups::default(),
            group_sessions: groups::GroupSessions::default(),
            trades: trading::Trades::default(),
            tickets: admin::Tickets::default(),
            pvp_events: admin::PvpEvents::default(),
            world_name: "servertest".to_owned(),
            login_failures: BTreeMap::new(),
        }
    }
}

pub(super) struct DeathWhitelist(Accounts, String);

struct Online {
    validation: validation::State,
    tag: Option<(String, [f32; 3])>,
    username: String,
    address: IpAddr,
    joined: bool,
    extra: [u8; 27],
    admin_flags: [u8; 27],
    muted: bool,
    general_muted: bool,
    voice: voice::Channel,
    debug_player: bool,
    latency: i16,
}

impl Services {
    pub(super) fn active_sandbox(&self) -> bool {
        self.sandbox_wire.is_some()
    }

    pub(super) fn safety_toggle_ms(&self) -> u64 {
        (self.options.int("SafetyToggleTimer") as u64) * 1_000
    }

    pub(super) fn safety_cooldown_ms(&self) -> u64 {
        self.options.int("SafetyCooldownTimer") as u64 * 1_000
    }

    pub(super) fn safety_disconnect_ms(&self) -> u64 {
        // GameServer.DelayedConnection uses twice the configured seconds.
        self.options.int("SafetyDisconnectDelay") as u64 * 2_000
    }
}

fn canonical(name: &str) -> String {
    name.trim().to_lowercase()
}

fn load<T: DeserializeOwned>(store: &dyn Store, key: &str) -> io::Result<Option<T>> {
    store
        .meta(key)
        .map(|body| {
            serde_json::from_slice(&body).map_err(|_| {
                io::Error::new(io::ErrorKind::InvalidData, format!("invalid saved {key}"))
            })
        })
        .transpose()
}

fn save<T: Serialize>(store: &mut dyn Store, key: &str, value: &T) -> io::Result<()> {
    let body = serde_json::to_vec(value).map_err(io::Error::other)?;
    store.commit(&[StoreWrite::put(Key::Meta(key.to_owned()), body)])
}

impl Game {
    pub(crate) fn on_role_packet(&mut self, id: i16, kind: PacketType, payload: &[u8]) {
        match kind {
            PacketType::RequestRoles
                if payload.is_empty() && self.has_capability(id, "RolesRead") =>
            {
                self.push(
                    Target::Player(id),
                    PacketType::Roles,
                    self.services.accounts.snapshot(),
                );
            }
            PacketType::RolesEdit if self.has_capability(id, "RolesWrite") => {
                let previous = self.services.accounts.clone();
                let mut next = previous.clone();
                let Some(effect) = next.edit_role(self.effective_role(id), payload) else {
                    return;
                };
                if self.commit_accounts(next).is_ok() {
                    match effect {
                        accounts::RoleEdit::Roster => {}
                        accounts::RoleEdit::Setup(name) => {
                            self.refresh_role_members(&previous, Some(&name));
                        }
                        accounts::RoleEdit::Reassign => self.role_updates(&previous),
                    }
                    let body = self.services.accounts.snapshot();
                    // Roles.java broadcasts edits even to clients that cannot request the list.
                    let joined: Vec<_> = self
                        .services
                        .online
                        .iter()
                        .filter_map(|(&player, online)| online.joined.then_some(player))
                        .collect();
                    for player in joined {
                        self.push(Target::Player(player), PacketType::Roles, body.clone());
                    }
                }
            }
            PacketType::Cheats => {
                self.read_extra(id, payload);
            }
            _ => {}
        }
    }

    fn read_extra(&mut self, id: i16, payload: &[u8]) -> Option<()> {
        let mut read = Reader::new(payload);
        let slot = u8::try_from(read.i16().ok()?).ok()?;
        let id = self.local_player(id, slot)?;
        let count = usize::try_from(read.i32().ok()?).ok()?;
        if count > CHEAT_FLAGS.len() {
            return None;
        }
        let mut requested = [0; 27];
        for &ordinal in read.take(count).ok()? {
            requested[*CHEAT_FLAGS.get(usize::from(ordinal))?] = 1;
        }
        read.finish().ok()?;
        self.filter_extra(id, &mut requested);
        let previous = self.services.online.get(&id)?.extra;
        let god_changed = previous[3] != requested[3] && self.services.online[&id].admin_flags[3] == 0;
        if god_changed && !self.settle_player_fire(id) {
            self.publish_role_state(id, false);
            return None;
        }
        let carry_changed = previous[UNLIMITED_CARRY] != requested[UNLIMITED_CARRY];
        let endurance_changed = previous[UNLIMITED_ENDURANCE] != requested[UNLIMITED_ENDURANCE];
        if carry_changed || endurance_changed {
            self.advance_received_clock();
        }
        let extra = &mut self.services.online.get_mut(&id)?.extra;
        if *extra != requested {
            *extra = requested;
            if !self.commit_power_profile(
                id,
                god_changed && requested[3] != 0,
                endurance_changed && requested[UNLIMITED_ENDURANCE] != 0,
            ) {
                self.services.online.get_mut(&id)?.extra = previous;
                self.publish_role_state(id, false);
                return Some(());
            }
            if god_changed && requested[3] == 0 {
                self.god_disabled(id);
            }
            if carry_changed {
                self.sync_carry_change(id);
            }
        }
        // Stock echoes the filtered selection even on a no-op, so the
        // editor can discard a speculative toggle rejected by the role.
        self.publish_role_state(id, false);
        Some(())
    }

    pub(super) fn account_command(&mut self, line: &str) -> Option<String> {
        let (verb, _) = line
            .trim_start_matches('/')
            .split_once(char::is_whitespace)
            .unwrap_or((line, ""));
        if verb.eq_ignore_ascii_case("adduser") {
            let args = nec_game::commands::split_words(line.trim_start_matches('/'));
            if line.matches('"').count() % 2 != 0 || !(2..=3).contains(&args.len()) {
                return Some(self.services.help.description("AddUser"));
            }
            let password = args.get(2).map(String::as_str).filter(|s| !s.is_empty());
            return Some(self.create_command_user(None, args[1].trim(), password)
                .unwrap_or_else(str::to_owned));
        }
        if !matches!(verb.to_ascii_lowercase().as_str(), "setpassword" | "setrole") {
            return None;
        }
        Some(self.do_account_command(verb, line).unwrap_or_else(|e| e).to_owned())
    }

    fn do_account_command(&mut self, verb: &str, line: &str) -> Result<&'static str, &'static str> {
        let args = nec_game::commands::split_words(line.trim_start_matches('/'));
        let [_, name, argument] = args.as_slice() else {
            return Err("Expected username and value.");
        };
        let key = canonical(name);
        let previous = self.services.accounts.clone();
        let mut next = previous.clone();
        let change = verb.to_ascii_lowercase();
        match change.as_str() {
            "setpassword" => next
                .users
                .get_mut(&key)
                .ok_or("UnknownUsername")?
                .set_password(Some(&accounts::stock_token(argument)?))?,
            _ => {
                let role = if argument.eq_ignore_ascii_case("none") {
                    next.default_user()
                } else {
                    next.role(argument).ok_or("Unknown role.")?
                }
                .name
                .clone();
                next.users.get_mut(&key).ok_or("UnknownUsername")?.role = role;
            }
        }
        self.commit_accounts(next)
            .map_err(|_| "Account change failed.")?;
        if change == "setpassword" {
            if let Some(id) = self.service_connection(name) {
                self.kick_service_player(id, "Your password changed.");
            }
        } else {
            self.role_updates(&previous);
        }
        Ok("Account updated.")
    }

    pub(crate) fn load_services(&mut self) -> io::Result<()> {
        let store = self.inventory.store_mut();
        self.services.accounts = match load(store, ACCOUNTS_KEY)? {
            Some(state) => state,
            None => {
                let mut state = Accounts::default();
                state.migrate(store)?;
                save(store, ACCOUNTS_KEY, &state)?;
                state
            }
        };
        let sandbox = if let Some(data) = store.meta("m7:sandbox:v1") {
            let (wire, _) = options::decode_saved_sandbox(&data).ok_or_else(|| {
                io::Error::new(io::ErrorKind::InvalidData, "invalid saved sandbox snapshot")
            })?;
            let sandbox = self.sandbox.clone().with_options(&wire);
            self.experience.apply_sandbox_options(&wire);
            Some((sandbox, wire))
        } else {
            None
        };
        self.services.groups = load(store, groups::KEY)?.unwrap_or_default();
        if let Some(bytes) = store.try_meta(map_symbols::KEY)? {
            self.services.symbols = nec_proto::map_symbols::Symbols::restore(&bytes)
                .ok_or_else(|| io::Error::other("invalid shared map symbols"))?;
        }
        self.services.tickets = load(store, admin::TICKETS_KEY)?.unwrap_or_default();
        if let Some((sandbox, wire)) = sandbox {
            self.apply_vehicle_options(&wire);
            self.apply_farm_options(&wire);
            self.apply_animal_options(&wire);
            self.services.sandbox_wire = Some(wire);
            self.set_sandbox(sandbox);
        }
        let mut writes = Vec::new();
        let erosion = self.restore_erosion_clock(&mut writes)?;
        self.inventory
            .save_food_storage_settings(&self.sandbox, writes)
            .map_err(|error| {
                io::Error::other(format!(
                    "could not restore food storage settings: {error:?}"
                ))
            })?;
        self.erosion_clock = Some(erosion);
        if let Some(map) = &self.map {
            map.set_growth_tick(self.erosion_time()[2]);
        }
        if let Some(value) = self
            .services
            .sandbox_wire
            .as_ref()
            .and_then(|wire| wire.get("FishAbundance"))
            .and_then(|value| value.parse().ok())
        {
            self.configure_fish_abundance(value);
        }
        self.restore_groups();
        self.services.accounts.validate()
    }

    pub(crate) fn ping_limit(&self) -> i32 {
        self.services.options.int("PingLimit")
    }

    pub(crate) fn kick_for_ping(&mut self, id: i16) {
        if self.services.online.get(&id).is_some_and(|p| p.joined)
            && !self.has_capability(id, "CantBeKickedIfTooLaggy")
        {
            self.kick_service_player(id, "UI_OnConnectFailed_Ping");
        }
    }

    #[cfg(test)]
    pub(crate) fn login_account(
        &mut self,
        id: i16,
        address: IpAddr,
        login: &Login,
    ) -> Result<String, String> {
        self.login_with_ping(id, address, login, None)
    }

    pub(crate) fn login_with_ping(
        &mut self,
        id: i16,
        address: IpAddr,
        login: &Login,
        average_ping: Option<i32>,
    ) -> Result<String, String> {
        if self.services.generator.running() {
            return Err("server-closed".to_owned());
        }
        if login.client_version != "42.23.0" {
            // Do not put control characters or an arbitrary-sized client value in a denial.
            let version: String = login
                .client_version
                .chars()
                .filter(|c| c.is_ascii_alphanumeric() || *c == '.')
                .take(24)
                .collect();
            return Err(format!("ClientVersionMismatch##{version}##42.23.0"));
        }
        if login.auth_type != 1 {
            return Err("WrongAuthenticationMethod".to_owned());
        }
        let username = login.username.trim();
        if !self.services.options.flag("AllowNonAsciiUsername") && !username.is_ascii() {
            return Err("NonAsciiCharacters".to_owned());
        }
        if !self.valid_account_name(username) {
            return Err("InvalidUsername".to_owned());
        }
        let key = canonical(&login.username);
        if self
            .services
            .online
            .values()
            .any(|s| canonical(&s.username) == key) || self.coop_name_used(&key)
        {
            return Err("AlreadyConnected".to_owned());
        }
        let now = self.now_ms();
        if self
            .services
            .login_failures
            .get(&address)
            .is_some_and(|&(expiry, failures)| now < expiry && failures >= 6)
        {
            return Err("AccessDenied".to_owned());
        }
        let mut next = self.services.accounts.clone();
        let username = match next.authenticate(
            address,
            login.username.trim(),
            &login.password,
            self.services.options.flag("Open"),
        ) {
            Ok(name) => name,
            Err(reason) => {
                let failures = &mut self.services.login_failures;
                failures.retain(|_, (expiry, _)| now < *expiry);
                if failures.len() < 4096 || failures.contains_key(&address) {
                    let (_, count) = failures
                        .entry(address)
                        .or_insert((now.saturating_add(60_000), 0));
                    *count = count.saturating_add(1);
                }
                return Err(reason.to_owned());
            }
        };
        // Stock counts reserved player IDs, including clients still loading.
        // Hidden roles do not take a slot. Admission bypass is a separate capability.
        if !next.role_for(&username).has("CanAlwaysJoinServer")
            && self.services.online.keys()
                .filter(|&&id| !self.has_capability(id, "HideFromSteamUserList"))
                .count() + self.coop_count() >= self.max_players() as usize
        {
            return Err("ServerFull".to_owned());
        }
        if self.reject_busy_login() {
            return Err("Server is too busy.".to_owned());
        }
        let limit = self.ping_limit();
        if limit > 0 && average_ping.is_some_and(|ping| ping > limit)
            && !next.role_for(&username).has("CantBeKickedIfTooLaggy")
        {
            return Err("Ping".to_owned());
        }
        if let Err(error) = self.commit_accounts(next) {
            eprintln!("m7: could not persist account login: {error}");
            return Err("AccessDenied".to_owned());
        }
        self.services.online.insert(
            id,
            Online {
                validation: validation::State::connected(self.now_ms()),
                tag: None,
                username: username.clone(),
                address,
                joined: false,
                extra: [0; 27],
                admin_flags: [0; 27],
                muted: false,
                general_muted: false,
                voice: Default::default(),
                debug_player: false,
                latency: 0,
            },
        );
        Ok(username)
    }

    pub(crate) fn mark_services_joined(&mut self, id: i16) {
        self.finish_loading_profiles(id);
        if let Some(player) = self.services.online.get_mut(&id) {
            player.joined = true;
            self.services.motion_ranks.take();
            self.replay_wars(id);
            self.replay_hidden_authors(id);
        }
    }

    pub(crate) fn restore_join_safety(&mut self, id: i16) -> nec_proto::lifecycle::SafetyState {
        if let Some(player) = self.services.online.get(&id) {
            let name = canonical(&player.username);
            let saved = &mut self.services.saved_safety;
            if let Some(index) = saved.iter().position(|(key, ..)| key == &name) {
                let (_, enabled, cooldown) = saved.remove(index).unwrap();
                self.safety_toggles.insert(id, super::PlayerSafety::Restored(enabled));
                if cooldown > 0 {
                    self.safety_cooldowns.insert(id, self.now_ms() + cooldown);
                }
            }
            self.log_safety(id, "restore");
        }
        self.safety_state(id)
    }

    pub(super) fn clear_saved_safety(&mut self) {
        self.services.saved_safety.clear();
    }

    pub(super) fn leave_services(&mut self, id: i16) {
        self.cancel_trades(id);
        if let Some(player) = self.services.online.get(&id).filter(|p| p.joined && !self.dead.contains(&id)) {
            let name = canonical(&player.username);
            let enabled = self.safety_state(id).enabled;
            let cooldown = self.remaining_safety_cooldown(id);
            let limit = self.max_players() as usize * 1000;
            self.log_safety(id, "store");
            let saved = &mut self.services.saved_safety;
            saved.retain(|(key, ..)| key != &name);
            saved.push_front((name, enabled, cooldown));
            saved.truncate(limit);
        }
        self.unload_visited(id);
        self.services.map.forget(id);
        self.flush_packet_rates(id, true);
        self.services.ingress.forget(id);
        if let Some(player) = self.services.online.remove(&id) {
            self.services.motion_ranks.take();
            self.leave_login_queue(id);
            self.forget_group_player(id, &player.username);
        }
        self.forget_chat_player(id);
    }

    pub(crate) fn close_services(&mut self) {
        // The client uses this empty packet to distinguish a saved shutdown from a kick.
        for id in self.services.online.keys().copied().collect::<Vec<_>>() {
            self.flush_packet_rates(id, true);
            self.push(Target::Connection(id), PacketType::ServerQuit, Vec::new());
        }
    }

    pub(super) fn whitelist_command(&mut self, caller: Option<i16>, line: &str) -> Option<String> {
        let line = line.trim().trim_start_matches('/');
        if !line.split_whitespace().next()?.eq_ignore_ascii_case("removeuserfromwhitelist") {
            return None;
        }
        if let Some(id) = caller {
            if !self.has_capability(id, "ManipulateWhitelist") {
                let actor = &self.services.online.get(&id)?.username;
                let command = if line.len() > 4096 { "removeuserfromwhitelist" } else { line };
                return Some(format!("Player \"{actor}\" has not right to execute \"{command}\" command"));
            }
        }
        let args = nec_game::commands::split_words(line);
        let name = match args.as_slice() {
            [_, name] if accounts::valid_username(name) && line.matches('"').count() % 2 == 0 => name,
            _ => return Some("Usage: /removeuserfromwhitelist \"username\"".into()),
        };
        let key = canonical(name);
        // Stock's DELETE uses the stored spelling, even though login checks
        // compare names case-insensitively. Missing rows also report success.
        if self.services.accounts.users.get(&key).is_some_and(|user| user.username == *name) {
            let previous = self.services.accounts.clone();
            if self.commit_account_removal(previous.without_whitelist_entry(key), name).is_err() {
                return Some("Account change failed.".into());
            }
            self.role_updates(&previous);
        }
        let actor = caller.and_then(|id| self.services.online.get(&id))
            .map_or("System", |player| player.username.as_str());
        self.append_server_log("admin.log", &format!("{actor} removed user {name} from whitelist"));
        Some(format!("User {name} removed from white list"))
    }

    pub(super) fn stage_whitelist_death(
        &self, id: i16, writes: &mut Vec<StoreWrite>,
    ) -> io::Result<Option<DeathWhitelist>> {
        if !self.services.options.flag("DropOffWhiteListAfterDeath") {
            return Ok(None);
        }
        let Some(name) = self.names.get(&id) else { return Ok(None) };
        let key = canonical(name);
        let current = &self.services.accounts;
        if !current.users.contains_key(&key) || current.role_for(name).has("CanAlwaysJoinServer") {
            return Ok(None);
        }
        let accounts = current.without_whitelist_entry(key);
        let data = serde_json::to_vec(&accounts).map_err(io::Error::other)?;
        writes.push(StoreWrite::put(Key::Meta(ACCOUNTS_KEY.to_owned()), data));
        writes.push(visited::delete(name));
        Ok(Some(DeathWhitelist(accounts, name.clone())))
    }

    pub(super) fn apply_whitelist_death(&mut self, change: DeathWhitelist) {
        self.services.visited.remove(&change.1);
        self.services.accounts = change.0;
        self.services.motion_ranks.take();
    }

    pub(crate) fn admit_character_creation(&mut self, id: i16) -> bool {
        if !self.services.options.flag("Open")
            && self.services.online.get(&id).is_some_and(|p| {
                self.services.accounts.dropped.contains_key(&canonical(&p.username))
            })
        {
            self.kick_service_player(id, "UI_OnConnectFailed_AccessDenied");
            return false;
        }
        true
    }

    pub(crate) fn has_login(&self, id: i16) -> bool {
        self.services.online.get(&id).is_some_and(|player| {
            let key = canonical(&player.username);
            self.services.accounts.users.contains_key(&key)
                || self.services.accounts.dropped.contains_key(&key)
        }) && self.has_capability(id, "LoginOnServer")
    }

    pub(crate) fn statistics_period(&self) -> u64 {
        self.services.options.int("MultiplayerStatisticsPeriod") as u64
    }

    pub(crate) fn can_get_statistics(&self, id: i16) -> bool {
        self.has_capability(id, "GetStatistic")
    }

    pub(crate) fn game_statistics(&mut self, ticks: u64, culled: u64) -> crate::statistics::Counters {
        let players = self.services.online.values().filter(|p| p.joined).count() + self.coop_count();
        let (objects, instances) = self.animal_statistics();
        let simulated = self.zombies.living().filter(|(z, _)| z.owner.is_some()).count();
        vec![
            ("zombies-loaded", self.zombies.len() as f64),
            ("zombies-culled", culled as f64),
            ("animals-objects", objects as f64),
            ("loaded-cells", self.loaded_server_cells.len() as f64),
            ("players", players as f64),
            ("zombies-simulated", simulated as f64),
            ("animals-instances", instances as f64),
            // Stock registers this counter but never increments it.
            ("zombies-teleports", 0.0),
            ("players-teleports", std::mem::take(&mut self.player_jumps) as f64),
            ("zombies-updates", ticks as f64),
            ("zombies-updated", std::mem::take(&mut self.zombie_updates) as f64),
            ("zombies-total", self.zombies.len() as f64),
        ]
    }

    pub(crate) fn connection_statistics(&mut self) -> crate::statistics::Counters {
        let [burned, killed, turned, fire, zombie, player, corpses] = *self.queue_counters();
        vec![
            ("zombies-killed-today", killed.into()),
            ("players-killed-by-fire-today", fire.into()),
            ("zombies-killed-by-fire-today", burned.into()),
            ("players-killed-by-zombie-today", zombie.into()),
            ("players-killed-by-player-today", player.into()),
            ("zombified-players-today", turned.into()),
            ("burned-corpses-today", corpses.into()),
        ]
    }

    pub(super) fn has_capability(&self, id: i16, capability: &str) -> bool {
        self.services
            .online
            .get(&id)
            .is_some_and(|_| self.effective_role(id).has(capability))
    }

    pub(crate) fn effective_role(&self, id: i16) -> &Role {
        self.services.online.get(&id).map_or_else(
            || self.services.accounts.default_user(),
            |online| self.services.accounts.role_for(&online.username),
        )
    }

    pub(super) fn reliable_motion_observers(&self, sender: i16) -> impl Iterator<Item = i16> + '_ {
        let ranks = self.services.motion_ranks.get_or_init(|| {
            let admin = self.services.accounts.default_admin();
            let mut ranks: Vec<_> = self.services.online.iter()
                .filter(|(id, player)| player.joined && self.connection_owner(**id) == **id)
                .map(|(&id, player)| {
                    let role = self.services.accounts.role_for(&player.username);
                    (role.name == admin.name, role.position, id)
                }).collect();
            ranks.sort_unstable_by(|a, b| b.cmp(a));
            ranks
        });
        let position = self.effective_role(sender).position;
        ranks.iter()
            .take_while(move |&&(admin, rank, _)| admin || rank > position)
            .map(|&(_, _, id)| id)
            .filter(move |&id| id != sender)
    }

    fn commit_accounts(&mut self, next: Accounts) -> io::Result<()> {
        next.validate()?;
        save(self.inventory.store_mut(), ACCOUNTS_KEY, &next)?;
        self.services.accounts = next;
        self.services.motion_ranks.take();
        Ok(())
    }

    pub(super) fn statistics_command(&self, caller: Option<i16>, line: &str) -> Option<String> {
        let line = line.trim().trim_start_matches('/');
        if !line.split_whitespace().next()?.eq_ignore_ascii_case("stats") {
            return None;
        }
        if let Some(id) = caller {
            if !self.can_get_statistics(id) {
                let username = &self.services.online.get(&id)?.username;
                let line = if line.len() > 4096 { "stats" } else { line };
                return Some(format!("Player \"{username}\" has not right to execute \"{line}\" command"));
            }
        }
        let words = nec_game::commands::split_words(line);
        Some(self.statistics.query(&words[1..]))
    }

    pub(super) fn log_command(&self, caller: Option<i16>, line: &str) -> Option<String> {
        let line = line.trim().trim_start_matches('/');
        if !line.split_whitespace().next()?.eq_ignore_ascii_case("log") {
            return None;
        }
        if let Some(id) = caller {
            if !self.has_capability(id, "DebugConsole") {
                let name = &self.services.online.get(&id)?.username;
                let command = if line.len() > 4096 { "log" } else { line };
                return Some(format!("Player \"{name}\" has not right to execute \"{command}\" command"));
            }
        }
        Some(crate::diagnostics::command(&nec_game::commands::split_words(line)[1..]))
    }

    pub(super) fn debug_command(&mut self, caller: Option<i16>, line: &str) -> Option<String> {
        let line = line.trim().trim_start_matches('/');
        let verb = line.split_whitespace().next()?.to_ascii_lowercase();
        if !matches!(verb.as_str(), "debugplayer" | "settimespeed" | "sts") {
            return None;
        }
        if let Some(id) = caller {
            let username = &self.services.online.get(&id)?.username;
            if !self.has_capability(id, "ConnectWithDebug") {
                let line = if line.len() > 4096 { verb.as_str() } else { line };
                return Some(format!("Player \"{username}\" has not right to execute \"{line}\" command"));
            }
        }
        let words = nec_game::commands::split_words(line);
        if verb == "debugplayer" {
            let [_, name] = words.as_slice() else {
                return Some("/debugplayer \"username\"".into());
            };
            let Some(id) = self.service_player(name) else {
                return Some("no such user".into());
            };
            let player = self.services.online.get_mut(&id)?;
            player.debug_player = !player.debug_player;
            return Some(if player.debug_player { "debug on" } else { "debug off" }.into());
        }

        // Bound catch-up work for a single world tick. Stock parses arbitrary digit strings.
        let speed = match words.as_slice() {
            [_, value] if value.bytes().all(|b| b.is_ascii_digit()) => value.parse::<u16>().ok(),
            _ => None,
        };
        let Some(speed) = speed else {
            return Some("Set the time multiplier on the server. Use /setTimeSpeed period. Example /setTimeSpeed 10".into());
        };
        self.advance_received_clock();
        self.time_speed = f64::from(speed);
        // SetMultiplierPacket writes GameTime.getMultiplier(), including stock's
        // 60 / averageFPS and 0.8 factors. Use its nominal 10 Hz dedicated tick.
        let wire = self.simulation_speed(self.clock_fast_forward) as f32 * 6.0 * 0.8;
        self.push(Target::Near, PacketType::SetMultiplier, wire.to_be_bytes().to_vec());
        Some(format!("Multiplier was set on the following value: {speed}.0"))
    }

    pub(super) fn service_player(&self, name: &str) -> Option<i16> {
        let key = canonical(name);
        self.services.online.iter().find_map(|(id, player)| {
            (player.joined && canonical(&player.username) == key).then_some(*id)
        })
    }

    fn service_connection(&self, name: &str) -> Option<i16> {
        let key = canonical(name);
        self.services
            .online
            .iter()
            .find_map(|(id, player)| (canonical(&player.username) == key).then_some(*id))
    }

    fn role_updates(&mut self, previous: &Accounts) {
        self.refresh_role_members(previous, None);
    }

    // Roles.setupRole refreshes every member of that role, even on an
    // unchanged save. Other roles can be renumbered by the same save but
    // their players are rebound solely by the roster packet.
    fn refresh_role_members(&mut self, previous: &Accounts, setup: Option<&str>) {
        let changed: Vec<_> = self
            .services
            .online
            .iter()
            .filter_map(|(id, player)| {
                let role = self.services.accounts.role_for(&player.username);
                let refresh = match setup {
                    Some(name) => role.name == name,
                    None => role != previous.role_for(&player.username),
                };
                refresh.then_some((*id, role.has("LoginOnServer")))
            })
            .collect();
        if !changed.is_empty() {
            self.advance_received_clock();
        }
        for (id, allowed) in changed {
            if allowed {
                if let Some(player) = self.services.online.get(&id) {
                    let old = previous.role_for(&player.username);
                    let new = self.effective_role(id);
                    let live_change = player.joined && old.name != new.name;
                    let update_cheats = live_change || (player.joined && setup.is_some());
                    let before = player.extra;
                    let mut extra = before;
                    self.filter_extra(id, &mut extra);
                    if update_cheats {
                        // Both changeRole and setupRole grant newly acquired modes.
                        // Retained capabilities preserve the player's own choices.
                        for flag in [3, 4, 17] {
                            let capability = FLAGS[flag].unwrap();
                            if new.has(capability) && !old.has(capability)
                                && (flag != 3 || !self.dead.contains(&id))
                            {
                                extra[flag] = 1;
                            }
                        }
                    }
                    if live_change {
                        extra[1] = 0;
                    }
                    let god_changed = extra[3] != before[3] && player.admin_flags[3] == 0;
                    if god_changed {
                        self.settle_player_fire(id);
                    }
                    if let Some(player) = self.services.online.get_mut(&id) {
                        player.extra = extra;
                    }
                    if god_changed && extra[3] == 0 {
                        self.god_disabled(id);
                    }
                    if update_cheats {
                        self.role_changed_at(id, self.now_ms());
                    }
                    if before != extra && !self.commit_power_profile(id, god_changed && extra[3] != 0, false) {
                        // Role changes are already committed. Keep revocations
                        // effective but don't grant unsaved automatic powers.
                        extra = before;
                        self.filter_extra(id, &mut extra);
                        self.services.online.get_mut(&id).unwrap().extra = extra;
                        self.save_profile(id);
                    }
                    self.publish_role_state(id, true);
                    if live_change {
                        let show = self.has_capability(id, "ToggleWriteRoleNameAbove")
                            && (2..=19).any(|i| !matches!(i, 6 | 7 | 15) && extra[i] != 0);
                        self.services.online.get_mut(&id).unwrap().extra[1] = u8::from(show);
                    }
                }
                self.sync_carry_change(id);
            } else {
                self.kick_service_player(id, "Your role no longer permits login.");
            }
        }
        self.reconcile_chats();
    }

    pub(super) fn player_god_mode(&self, id: i16) -> bool {
        self.services
            .online
            .get(&id)
            .is_some_and(|player| player.extra[3] != 0 || player.admin_flags[3] != 0)
    }

    pub(super) fn player_invisible(&self, id: i16) -> bool {
        self.services.online.get(&id).is_some_and(|player| player.extra[4] != 0 || player.admin_flags[4] != 0)
    }

    pub(super) fn can_see_player(&self, observer: i16, player: i16) -> bool {
        !self.player_invisible(player) || self.has_capability(observer, "SeesInvisiblePlayers")
    }

    pub(super) fn player_unlimited_ammo(&self, id: i16) -> bool {
        self.services.online.get(&id).is_some_and(|player| player.extra[6] != 0)
            && self.has_capability(id, "ToggleUnlimitedAmmo")
    }

    pub(super) fn player_unlimited_endurance(&self, id: i16) -> bool {
        self.services.online.get(&id).is_some_and(|p| p.extra[UNLIMITED_ENDURANCE] != 0)
    }

    pub(super) fn player_unlimited_carry(&self, id: i16) -> bool {
        self.services
            .online
            .get(&id)
            .is_some_and(|player| player.extra[UNLIMITED_CARRY] != 0)
    }

    pub(super) fn player_knows_all_recipes(&self, id: i16) -> bool {
        self.services.online.get(&id).is_some_and(|player| player.extra[7] != 0)
            && self.has_capability(id, "ToggleKnowAllRecipes")
    }

    pub(super) fn player_health_cheat(&self, id: i16) -> bool {
        self.services.online.get(&id).is_some_and(|player| player.extra[12] != 0)
            && self.has_capability(id, "UseHealthCheat")
    }

    pub(super) fn player_farming_cheat(&self, id: i16) -> bool {
        self.services.online.get(&id).is_some_and(|player| player.extra[10] != 0)
            && self.has_capability(id, "UseFarmingCheat")
    }

    pub(super) fn player_fishing_cheat(&self, id: i16) -> bool {
        self.services.online.get(&id).is_some_and(|player| player.extra[11] != 0)
            && self.has_capability(id, "UseFishingCheat")
    }

    pub(super) fn player_animal_cheat(&self, id: i16) -> bool {
        self.services.online.get(&id).is_some_and(|player| player.extra[23] != 0)
            && self.has_capability(id, "AnimalCheats")
    }

    pub(super) fn player_mechanics_cheat(&self, id: i16) -> bool {
        self.services.online.get(&id).is_some_and(|player| player.extra[13] != 0)
            && self.has_capability(id, "UseMechanicsCheat")
    }

    pub(super) fn player_movables_cheat(&self, id: i16) -> bool {
        self.services.online.get(&id).is_some_and(|player| player.extra[14] != 0)
            && self.has_capability(id, "UseMovablesCheat")
    }

    pub(super) fn player_fast_move(&self, id: i16) -> bool {
        self.services.online.get(&id).is_some_and(|player| player.extra[15] != 0)
            && self.has_capability(id, "UseFastMoveCheat")
    }

    pub(super) fn instant_actions_enabled(&self, id: i16) -> bool {
        self.services.online.get(&id).is_some_and(|player| player.extra[16] != 0)
            && self.has_capability(id, "UseTimedActionInstantCheat")
    }

    pub(super) fn player_build_cheat(&self, id: i16) -> bool {
        self.services.online.get(&id).is_some_and(|player| player.extra[BUILD_CHEAT] != 0)
            && self.has_capability(id, "UseBuildCheat")
    }

    fn filter_extra(&self, id: i16, flags: &mut [u8; 27]) {
        for (value, required) in flags.iter_mut().zip(FLAGS) {
            if let Some(capability) = required {
                if !self.has_capability(id, capability) {
                    *value = 0;
                }
            } else {
                *value = 0;
            }
        }
    }

    pub(super) fn saved_self_cheats(&self, id: i16) -> nec_proto::join::PlayerCheats {
        self.services.online.get(&id).map(|p| player_cheats(&p.extra)).unwrap_or_default()
    }

    pub(super) fn restore_self_cheats(
        &mut self, id: i16, saved: nec_proto::join::PlayerCheats,
    ) -> nec_proto::join::PlayerCheats {
        // GameServer checks the current role, even for an existing profile.
        // ExtraInfo overrides are independent of these self-selected powers.
        let mut flags = [0; 27];
        for (index, enabled) in CHEAT_FLAGS.into_iter().zip(saved.0) {
            flags[index] = u8::from(enabled);
        }
        self.filter_extra(id, &mut flags);
        if let Some(player) = self.services.online.get_mut(&id) {
            player.extra = flags;
        }
        player_cheats(&flags)
    }

    // Lua isAdmin() compares role object identity. RolesPacket rebinds
    // the connection to the default role instance after PlayerRole.
    pub(crate) fn editor_role_snapshot(&self, id: i16) -> Option<Vec<u8>> {
        (self.has_capability(id, "RolesRead") && self.has_capability(id, "UseDebugContextMenu"))
            .then(|| self.services.accounts.snapshot())
    }

    pub(crate) fn player_role_body(&self, id: i16) -> Vec<u8> {
        let mut body = id.to_be_bytes().to_vec();
        self.effective_role(id).write(&mut body);
        body
    }

    fn publish_role_state(&mut self, id: i16, include_role: bool) {
        let Some(player) = self.services.online.get(&id).filter(|player| player.joined) else {
            return;
        };
        let mut cheats = id.to_be_bytes().to_vec();
        player_cheats(&player.extra).write(&mut cheats);
        let role = include_role.then(|| self.player_role_body(id));
        let recipients: Vec<_> = std::iter::once(id)
            .chain(self.remote_players.iter().filter_map(|&(observer, watched)| {
                (watched == id && observer != id).then_some(observer)
            }))
            .collect();
        for recipient in recipients {
            if let Some(body) = &role {
                self.push(Target::Player(recipient), PacketType::PlayerRole, body.clone());
            }
            self.push(Target::Player(recipient), PacketType::Cheats, cheats.clone());
        }
    }

    fn kick_service_player(&mut self, id: i16, reason: &str) {
        if !self.services.online.contains_key(&id) {
            return;
        }
        self.queue_service_disconnect(id, "UI_Policy_Kick", reason);
        self.session_gone(id);
    }

    fn queue_service_disconnect(&mut self, id: i16, description: &str, reason: &str) {
        let Some(player) = self.services.online.get(&id) else {
            return;
        };
        let mut body = Vec::new();
        if player.joined {
            put_utf(&mut body, description);
        }
        put_utf(&mut body, reason);
        self.push(
            if player.joined {
                Target::Player(id)
            } else {
                Target::Connection(id)
            },
            if player.joined {
                PacketType::Kicked
            } else {
                PacketType::AccessDenied
            },
            body,
        );
    }
}
