use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::net::IpAddr;
use std::time::{SystemTime, UNIX_EPOCH};

use argon2::{
    password_hash::{PasswordHash, PasswordHasher, PasswordVerifier, SaltString},
    Argon2,
};
use md5::{Digest, Md5};
use nec_persist::Store;
use nec_proto::services::{put_utf, Reader, RoleWire};
use rand_core::OsRng;
use serde::{Deserialize, Serialize};

use super::{canonical, capabilities::NAMES};

const DEFAULT_IDS: [&str; 9] = [
    "defaultForBanned",
    "defaultForNewUser",
    "defaultForUser",
    "defaultForPriorityUser",
    "defaultForObserver",
    "defaultForGM",
    "defaultForOverseer",
    "defaultForModerator",
    "defaultForAdmin",
];
const STOCK_PREFIX: &str = "$2a$12$O/BFHoDFPrfFaNPAACmWpu";

#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub(crate) struct Role {
    pub name: String,
    pub description: String,
    pub colour: [f32; 4],
    pub position: i32,
    pub capabilities: Vec<String>,
    pub read_only: bool,
}

impl Role {
    pub fn has(&self, name: &str) -> bool {
        self.capabilities.iter().any(|held| held == name)
    }

    pub fn ordinals(&self) -> Vec<u8> {
        NAMES
            .iter()
            .enumerate()
            .filter_map(|(index, name)| self.has(name).then_some(index as u8))
            .collect()
    }

    pub fn wire<'a>(&'a self, capabilities: &'a [u8]) -> RoleWire<'a> {
        RoleWire {
            name: &self.name,
            description: &self.description,
            colour: self.colour,
            position: self.position,
            capabilities,
            read_only: self.read_only,
        }
    }

    pub fn write(&self, out: &mut Vec<u8>) {
        self.wire(&self.ordinals()).write(out);
    }

    pub fn apply(&self, player: &mut nec_proto::join::ConnectedPlayer) {
        player.role_name.clone_from(&self.name);
        player.role_description.clone_from(&self.description);
        player.role_colour = self.colour;
        player.role_position = self.position;
        player.role_capabilities = self.ordinals();
        player.role_read_only = self.read_only;
    }

    fn basic_login(&self) -> bool {
        self.has("LoginOnServer") && self.capabilities.iter().all(|cap| matches!(
            cap.as_str(), "LoginOnServer" | "PriorityLogin" | "CantBeKickedIfTooLaggy"
        ))
    }

    pub(super) fn may_release_to(&self, role: &Role) -> bool {
        role.basic_login() || self.may_delegate(role)
    }

    pub(super) fn may_delegate(&self, role: &Role) -> bool {
        self.position >= role.position && role.capabilities.iter().all(|cap| self.has(cap))
    }
}

#[derive(Clone, Serialize, Deserialize)]
pub(super) struct Account {
    pub username: String,
    #[serde(default)]
    pub display_name: Option<String>,
    pub role: String,
    password: Option<String>,
    pub last_connection: u64,
    pub last_address: Option<IpAddr>,
    pub warnings: i32,
    pub kicks: i32,
    #[serde(default)]
    pub totp_secret: Option<String>,
    #[serde(default)]
    recovery_required: bool,
}

impl Account {
    pub fn new(username: &str, role: String) -> Self {
        Self {
            username: username.to_owned(),
            display_name: None,
            role,
            password: None,
            last_connection: 0,
            last_address: None,
            warnings: 0,
            kicks: 0,
            totp_secret: None,
            recovery_required: false,
        }
    }

    pub fn set_password(&mut self, token: Option<&str>) -> Result<(), &'static str> {
        self.password = token.map(store_token).transpose()?;
        self.recovery_required = false;
        Ok(())
    }

    fn verify_token(&self, token: &str) -> Result<(), &'static str> {
        let Some(stored) = self.password.as_deref() else {
            return Err("UserPasswordRequired");
        };
        let hash = PasswordHash::new(stored).map_err(|_| "AccessDenied")?;
        Argon2::default()
            .verify_password(token.as_bytes(), &hash)
            .map_err(|_| "InvalidUsernamePassword")
    }

    pub fn reset_password(&mut self) {
        self.password = None;
        self.recovery_required = true;
    }

    pub fn requires_recovery(&self) -> bool {
        self.recovery_required
    }
}

#[derive(Clone, Serialize, Deserialize)]
pub(super) struct UserLog {
    pub kind: String,
    pub text: String,
    pub actor: String,
    pub at: u64,
    pub amount: i32,
}

#[derive(Clone, Serialize, Deserialize)]
pub(super) struct Ban {
    pub username: String,
    pub reason: String,
}

#[derive(Clone, Serialize, Deserialize)]
pub(super) struct Accounts {
    pub users: BTreeMap<String, Account>,
    // Separate admission from identity. Reopening the server must not let
    // another person claim a former member's name and group memberships.
    #[serde(default)]
    pub dropped: BTreeMap<String, Account>,
    roles: Vec<Role>,
    defaults: [String; 9],
    legacy: BTreeMap<String, (String, String)>,
    pub banned_users: BTreeMap<String, Ban>,
    pub banned_ips: BTreeMap<IpAddr, Ban>,
    pub banned_steam_ids: BTreeMap<u64, Ban>,
    #[serde(default)]
    pub allowed_steam_ids: BTreeSet<String>,
    #[serde(default)]
    pub retired: BTreeSet<String>,
    #[serde(default)]
    pub logs: BTreeMap<String, Vec<UserLog>>,
}

pub(super) enum RoleEdit {
    Roster,
    Setup(String),
    Reassign,
}

impl Default for Accounts {
    fn default() -> Self {
        Self {
            users: BTreeMap::new(),
            dropped: BTreeMap::new(),
            // Stock Roles.addStatic, including capability names and display order.
            roles: serde_json::from_str(include_str!("stock_roles.json"))
                .expect("valid stock roles"),
            defaults: [
                "banned",
                "user",
                "user",
                "priority",
                "observer",
                "gm",
                "gm",
                "moderator",
                "admin",
            ]
            .map(str::to_owned),
            legacy: BTreeMap::new(),
            banned_users: BTreeMap::new(),
            banned_ips: BTreeMap::new(),
            banned_steam_ids: BTreeMap::new(),
            allowed_steam_ids: BTreeSet::new(),
            retired: BTreeSet::new(),
            logs: BTreeMap::new(),
        }
    }
}

pub(super) fn timestamp() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |time| time.as_millis() as u64)
}

pub(super) fn valid_username(name: &str) -> bool {
    // Keep historical Necrod names addressable for moderation and migration.
    // Stock's command and login checks are narrower than account lookup.
    name == name.trim() && !name.is_empty() && !name.chars().any(char::is_control)
        && (stock_name(name) || (name.len() <= 48 && name.chars()
            .all(|c| c.is_alphanumeric() || matches!(c, '_' | '-' | '.' | ' '))))
}

// ServerWorldDatabase.isValidUserName counts Java UTF-16 code units.
// AllowNonAsciiUsername belongs to authClient, not GameServer.addUser.
pub(super) fn stock_name(name: &str) -> bool {
    name == name.trim()
        && (2..=32).contains(&name.encode_utf16().count())
        && !name.chars().any(|c| c.is_control() || ";@$,\\/.'?\"".contains(c))
        && (name == "admin" || !name.to_ascii_lowercase().starts_with("admin"))
}

pub(super) fn valid_text(value: &str, max: usize) -> bool {
    !value.trim().is_empty() && value.len() <= max && !value.chars().any(char::is_control)
}

fn valid_token(token: &str) -> bool {
    token.len() == 60
        && token.strip_prefix(STOCK_PREFIX).is_some_and(|hash| {
            hash.bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || b"./".contains(&byte))
        })
}

fn store_token(token: &str) -> Result<String, &'static str> {
    if !valid_token(token) {
        return Err("InvalidUsernamePassword");
    }
    let salt = SaltString::generate(&mut OsRng);
    Argon2::default()
        .hash_password(token.as_bytes(), &salt)
        .map(|hash| hash.to_string())
        .map_err(|_| "AccessDenied")
}

/// Stock's fixed-salt bcrypt of lowercase MD5 hex, used at the wire boundary only.
pub(super) fn stock_token(password: &str) -> Result<String, &'static str> {
    const SALT: [u8; 16] = [
        64, 16, 199, 38, 161, 71, 70, 216, 71, 112, 244, 66, 8, 74, 24, 175,
    ];
    let password = password.trim();
    if password.is_empty() || password.len() > 256 || password.chars().any(char::is_control) {
        return Err("UserPasswordRequired");
    }
    let md5 = format!("{:x}", Md5::digest(password.as_bytes()));
    bcrypt::hash_with_salt(md5, 12, SALT)
        .map(|result| result.format_for_version(bcrypt::Version::TwoA))
        .map_err(|_| "AccessDenied")
}

impl Accounts {
    pub(super) fn role(&self, name: &str) -> Option<&Role> {
        let key = canonical(name);
        self.roles.iter().find(|role| canonical(&role.name) == key)
    }

    pub(super) fn role_names(&self) -> String {
        self.roles.iter().map(|role| role.name.as_str()).collect::<Vec<_>>().join(", ")
    }

    pub(super) fn default_admin(&self) -> &Role {
        self.role(&self.defaults[8]).expect("validated default admin role")
    }

    pub(super) fn default_user(&self) -> &Role {
        self.role(&self.defaults[2])
            .expect("validated default user role")
    }

    pub(super) fn role_for(&self, name: &str) -> &Role {
        let key = canonical(name);
        if self.banned_users.contains_key(&key) {
            // Existing bans keep the role selected when the ban was issued.
            // Older saves can still hold the previous, login-enabled role.
            return self.users.get(&key)
                .and_then(|account| self.role(&account.role))
                .filter(|role| !role.has("LoginOnServer"))
                .unwrap_or_else(|| self.role(&self.defaults[0]).expect("validated banned role"));
        }
        self.users
            .get(&key)
            .and_then(|account| self.role(&account.role))
            .unwrap_or_else(|| self.default_user())
    }

    pub(super) fn ban_account(&mut self, key: String, ban: Ban) {
        if let Some(user) = self.users.get_mut(&key) {
            user.role.clone_from(&self.defaults[0]);
        }
        self.banned_users.insert(key, ban);
    }

    /// ServerWorldDatabase.banUser assigns the current user default on
    /// release. Never restore the former staff role, or change an unrelated
    /// active account on a repeated unban or address-only release.
    pub(super) fn unban_account(&mut self, key: &str) -> bool {
        let denied = self.users.get(key)
            .and_then(|user| self.role(&user.role))
            .is_some_and(|role| !role.has("LoginOnServer"));
        if self.banned_users.remove(key).is_none() && !denied {
            return false;
        }
        if let Some(user) = self.users.get_mut(key) {
            user.role.clone_from(&self.defaults[2]);
        }
        true
    }

    pub(super) fn migrate(&mut self, store: &dyn Store) -> io::Result<()> {
        let mut custom = BTreeMap::<String, String>::new();
        for (key, value) in store.meta_entries("capabilities:")? {
            let name = key.strip_prefix("capabilities:").expect("prefix filtered");
            let caps = String::from_utf8(value).map_err(io::Error::other)?;
            if custom.insert(canonical(name), name.to_owned()).is_some() {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "ambiguous legacy role names",
                ));
            }
            // Preserve legacy capabilities in a separate custom role. Built-in
            // roles retain their stock capability sets.
            let mut capabilities = vec!["LoginOnServer".to_owned()];
            for c in caps.lines().map(str::trim).filter(|c| !c.is_empty()) {
                if !NAMES.contains(&c) || c == "None" {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        "invalid legacy capability",
                    ));
                }
                if !capabilities.iter().any(|known| known == c) {
                    capabilities.push(c.to_owned());
                }
            }
            let imported = if self.role(name).is_some() {
                format!("Legacy {name}")
            } else {
                name.to_owned()
            };
            if !valid_text(&imported, 64) || self.role(&imported).is_some() {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "invalid legacy role name",
                ));
            }
            self.roles.push(Role {
                name: imported.clone(),
                description: "Imported Necrod grant".to_owned(),
                colour: [0.9, 0.9, 0.9, 1.0],
                position: 2100 + self.roles.len() as i32,
                capabilities,
                read_only: false,
            });
            custom.insert(canonical(name), imported);
        }
        self.roles.sort_by_key(|role| role.position);
        for (key, value) in store.meta_entries("role:")? {
            let username = key.strip_prefix("role:").expect("prefix filtered");
            let name = String::from_utf8(value).map_err(io::Error::other)?;
            let role = custom
                .get(&canonical(&name))
                .cloned()
                .or_else(|| self.role(&name).map(|role| role.name.clone()));
            if !valid_username(username)
                || role.is_none()
                || self
                    .legacy
                    .insert(canonical(username), (username.to_owned(), role.unwrap()))
                    .is_some()
            {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "invalid or ambiguous legacy account grant",
                ));
            }
        }
        self.validate()
    }

    pub(super) fn validate(&self) -> io::Result<()> {
        let invalid = || {
            io::Error::new(
                io::ErrorKind::InvalidData,
                "invalid persisted account or role state",
            )
        };
        let mut seen = std::collections::BTreeSet::new();
        if self.roles.len() > 127
            || self.roles.iter().any(|role| {
                !valid_text(&role.name, 64)
                    || !seen.insert(canonical(&role.name))
                    || role.description.len() > 512
                    || role.colour.iter().any(|v| !(0.0..=1.0).contains(v))
                    || role.capabilities.len() > 127
                    || role
                        .capabilities
                        .iter()
                        .any(|c| !NAMES.contains(&c.as_str()))
            })
            || self
                .roles
                .windows(2)
                .any(|pair| pair[0].position >= pair[1].position)
            || self.defaults.iter().any(|name| self.role(name).is_none())
            || !self.role(&self.defaults[1]).is_some_and(Role::basic_login)
            || self
                .role(&self.defaults[0])
                .is_some_and(|r| r.has("LoginOnServer"))
            || self.users.iter().any(|(key, account)| {
                *key != canonical(&account.username) || self.role(&account.role).is_none()
            })
            || self.dropped.iter().any(|(key, account)| {
                *key != canonical(&account.username) || self.users.contains_key(key)
            })
        {
            return Err(invalid());
        }
        Ok(())
    }

    pub(super) fn without_whitelist_entry(&self, key: String) -> Self {
        let mut next = self.clone();
        if let Some(mut account) = next.users.remove(&key) {
            account.role = next.default_user().name.clone();
            next.dropped.insert(key, account);
        }
        next
    }

    pub fn add_account(&mut self, username: &str, token: Option<&str>) -> Result<(), &'static str> {
        let key = canonical(username);
        if !valid_username(username) || self.users.contains_key(&key) {
            return Err("InvalidUsername");
        }
        let (name, role) = self
            .legacy
            .remove(&key)
            .unwrap_or_else(|| (username.to_owned(), self.defaults[1].clone()));
        let mut account = Account::new(&name, role);
        account.set_password(token)?;
        self.retired.remove(&key);
        self.dropped.remove(&key);
        self.users.insert(key, account);
        Ok(())
    }

    pub fn add_remote_account(
        &mut self,
        username: &str,
        token: Option<&str>,
    ) -> Result<(), &'static str> {
        let key = canonical(username);
        if self.retired.contains(&key) || self.legacy.contains_key(&key) || self.dropped.contains_key(&key) {
            return Err("Trusted provisioning required");
        }
        self.add_account(username, token)
    }

    /// ServerWorldDatabase.updateUserCounters sums the visible log amounts.
    /// Cached account fields predate editable history and may include removed rows.
    pub(super) fn user_counters(&self, key: &str) -> [i32; 3] {
        let mut totals = [0i32; 3];
        for row in self.logs.get(key).into_iter().flatten() {
            let slot = match row.kind.as_str() {
                "WarningPoint" => 0,
                "SuspiciousActivity" => 1,
                "Kicked" => 2,
                _ => continue,
            };
            totals[slot] = totals[slot].saturating_add(row.amount);
        }
        totals
    }

    pub fn log(&mut self, target: &str, kind: &str, text: &str, actor: &str, amount: i32) {
        let log = self.logs.entry(target.to_owned()).or_default();
        if matches!(kind, "Kicked" | "Banned" | "SuspiciousActivity" | "UnauthorizedPacket") {
            if let Some(row) = log.iter_mut().find(|row| {
                row.kind == kind && row.text == text && row.actor == actor
            }) {
                row.amount = row.amount.saturating_add(1);
                row.at = timestamp();
                return;
            }
        }
        if log.len() >= 500 {
            log.remove(0);
        }
        log.push(UserLog {
            kind: kind.to_owned(),
            text: text.to_owned(),
            actor: actor.to_owned(),
            at: timestamp(),
            amount,
        });
    }

    pub(super) fn authenticate(
        &mut self,
        address: IpAddr,
        username: &str,
        token: &str,
        open: bool,
    ) -> Result<String, &'static str> {
        let key = canonical(username);
        // ServerWorldDatabase skips only the local server address when
        // applying IP bans. Named account bans still apply on loopback.
        if self.banned_users.contains_key(&key)
            || (address != std::net::Ipv4Addr::LOCALHOST && self.banned_ips.contains_key(&address))
        {
            return Err("Banned");
        }
        if !valid_username(username) {
            return Err("InvalidUsername");
        }
        if token.is_empty() {
            return Err("UserPasswordRequired");
        }
        if !valid_token(token) {
            return Err("InvalidUsernamePassword");
        }
        if let Some(account) = self.users.get(&key).or_else(|| self.dropped.get(&key)) {
            if !open && self.dropped.contains_key(&key) {
                return Err("UnknownUsername");
            }
            if account.totp_secret.is_some() {
                return Err("WrongAuthenticationMethod");
            }
            account.verify_token(token)?;
        } else {
            if !open || self.legacy.contains_key(&key) || self.retired.contains(&key) {
                return Err("UnknownUsername");
            }
            self.add_account(username, Some(token))?;
        }
        if !self.role_for(username).has("LoginOnServer") {
            return Err("Banned");
        }
        if let Some(mut account) = self.dropped.remove(&key) {
            account.role = self.default_user().name.clone();
            self.users.insert(key.clone(), account);
        }
        let account = self.users.get_mut(&key).expect("verified account");
        account.last_connection = timestamp();
        account.last_address = Some(address);
        Ok(account.username.clone())
    }

    pub(super) fn snapshot(&self) -> Vec<u8> {
        let mut out = vec![self.roles.len() as u8];
        for role in &self.roles {
            role.write(&mut out);
        }
        for name in &self.defaults {
            put_utf(&mut out, name);
        }
        out
    }

    pub(super) fn edit_role(&mut self, actor: &Role, bytes: &[u8]) -> Option<RoleEdit> {
        let mut read = Reader::new(bytes);
        let op = read.u8().ok()?;
        let (default_id, direction) = match op {
            3 => (Some(read.utf().ok()?), 0),
            4 => (None, read.u8().ok()? as i8),
            0..=2 => (None, 0),
            _ => return None,
        };
        let name = read.utf().ok()?;
        if !valid_text(&name, 64) || name != name.trim() {
            return None;
        }
        let index = self
            .roles
            .iter()
            .position(|r| canonical(&r.name) == canonical(&name));
        if op == 0 {
            read.finish().ok()?;
            if index.is_some() || self.roles.len() >= 127 {
                return None;
            }
            let position = self.roles.first()?.position.checked_sub(1)?;
            let role = Role {
                name,
                description: String::new(),
                colour: [1.0; 4],
                position,
                capabilities: vec!["LoginOnServer".to_owned()],
                read_only: false,
            };
            if !actor.may_delegate(&role) {
                return None;
            }
            self.roles.push(role);
            self.roles.sort_by_key(|r| r.position);
            return Some(RoleEdit::Roster);
        }
        let index = index?;
        let old = self.roles[index].clone();
        if !actor.may_delegate(&old) || (old.read_only && op != 3) {
            return None;
        }
        match op {
            1 => {
                let stock = Accounts::default();
                for (index, value) in self.defaults.iter_mut().enumerate() {
                    if *value == old.name {
                        value.clone_from(&stock.defaults[index]);
                    }
                }
                for account in self.users.values_mut().filter(|a| a.role == old.name) {
                    account.role.clone_from(&self.defaults[2]);
                }
                self.legacy.retain(|_, (_, role)| *role != old.name);
                self.roles.remove(index);
            }
            2 => {
                let role = &mut self.roles[index];
                role.description = read.utf().ok()?;
                for channel in &mut role.colour {
                    *channel = read.f32().ok()?;
                }
                let count = read.i16().ok()?;
                if !(0..=127).contains(&count) {
                    return None;
                }
                role.capabilities.clear();
                for _ in 0..count {
                    let cap = read.utf().ok()?;
                    if !NAMES.contains(&cap.as_str())
                        || !actor.has(&cap)
                        || role.capabilities.contains(&cap)
                    {
                        return None;
                    }
                    role.capabilities.push(cap);
                }
            }
            3 => {
                let key = default_id?;
                let i = DEFAULT_IDS[..8].iter().position(|id| *id == key)?;
                if !actor.may_delegate(self.role(&self.defaults[i])?) {
                    return None;
                }
                self.defaults[i].clone_from(&old.name);
            }
            4 => {
                if !matches!(direction, -1 | 1) {
                    return None;
                }
                // Roles.moveRole falls through to the next slot even for
                // Down on the first role. Never cross the editor's rank.
                let other = if direction == -1 && index > 0 {
                    index - 1
                } else {
                    index + 1
                };
                let adjacent = self.roles.get(other)?;
                if !actor.may_delegate(adjacent)
                    || (other > index && adjacent.position >= actor.position)
                {
                    return None;
                }
                self.roles.swap(index, other);
            }
            _ => return None,
        }
        read.finish().ok()?;
        if matches!(op, 2 | 4) {
            // Roles.save calls updatePositions on SetupRole and MoveRole.
            // Fixed roles anchor each consecutive run of editable ranks.
            let mut next = 255;
            for role in &mut self.roles {
                if !role.read_only {
                    role.position = next;
                }
                next = role.position.checked_add(1)?;
            }
        }
        Some(match op {
            2 => RoleEdit::Setup(old.name),
            4 => RoleEdit::Roster,
            _ => RoleEdit::Reassign,
        })
    }
}

impl super::Game {
    // Client commands are distinct from trusted console provisioning. Never
    // echo the full command, the supplied password or the stock wire token.
    pub(in crate::game) fn client_account_command(
        &mut self,
        id: i16,
        line: &str,
    ) -> Option<String> {
        let line = line.trim().trim_start_matches('/');
        let verb = line.split_whitespace().next()?.to_ascii_lowercase();
        let usage = match verb.as_str() {
            "adduser" => "AddUser",
            "setpassword" => "SetPassword",
            "changepwd" => "ChangePwd",
            _ => return None,
        };
        let actor = self.services.online.get(&id)?.username.clone();
        let own = verb == "changepwd";
        if !own && !self.has_capability(id, "ModifyNetworkUsers") {
            return Some(format!(
                "Player \"{actor}\" has not right to execute \"{verb}\" command"
            ));
        }
        let words = nec_game::commands::split_words(line);
        if line.matches('"').count() % 2 != 0 {
            return Some(self.services.help.description(usage));
        }
        let (name, value) = match words.as_slice() {
            [_, name] if verb == "adduser" => (name.trim(), None),
            [_, arg, value] if !value.trim().is_empty() => (
                if own { actor.as_str() } else { arg.trim() },
                Some(value.as_str()),
            ),
            _ => return Some(self.services.help.description(usage)),
        };
        let result = if verb == "adduser" {
            self.create_command_user(Some(&actor), name, value)
        } else {
            let previous = own.then(|| words[1].trim());
            self.change_remote_password(id, &actor, name, previous, value?)
        };
        Some(result.unwrap_or_else(|e| e.to_owned()))
    }

    pub(super) fn valid_account_name(&self, name: &str) -> bool {
        stock_name(name) && (name == "admin" || !self.services.options.words.detect(name))
    }

    pub(super) fn create_command_user(
        &mut self,
        caller: Option<&str>,
        name: &str,
        password: Option<&str>,
    ) -> Result<String, &'static str> {
        if !self.valid_account_name(name) {
            return Ok(if valid_text(name, 128) {
                format!("Invalid username \"{name}\"")
            } else {
                "Invalid username".into()
            });
        }
        if self.services.accounts.users.contains_key(&canonical(name)) {
            return Err("A user with this name already exists");
        }
        let mut next = self.services.accounts.clone();
        let token = password.map(stock_token).transpose()?;
        if caller.is_none() && token.is_some() {
            // Only explicit local provisioning may reclaim a retired identity.
            next.add_account(name, token.as_deref())?;
        } else {
            next.add_remote_account(name, token.as_deref())?;
        }
        self.commit_accounts(next)
            .map_err(|_| "Account change failed.")?;
        let how = if password.is_some() {
            "with"
        } else {
            "without"
        };
        let actor = caller.unwrap_or("System");
        self.append_server_log(
            "admin.log",
            &format!("{actor} created user {name} {how} password"),
        );
        if caller.is_none() && password.is_some() {
            // Preserve the local provisioner's established acknowledgement.
            Ok("Account updated.".into())
        } else {
            Ok(format!("User {name} created {how} password"))
        }
    }

    fn change_remote_password(
        &mut self,
        id: i16,
        actor: &str,
        name: &str,
        previous: Option<&str>,
        password: &str,
    ) -> Result<String, &'static str> {
        let key = canonical(name);
        let account = self
            .services
            .accounts
            .users
            .get(&key)
            .filter(|a| a.username == name)
            .ok_or("UnknownUsername")?;
        if account.requires_recovery() || account.totp_secret.is_some() {
            return Err("Trusted provisioning required");
        }
        if let Some(previous) = previous {
            // GameServer.changePwd compares the supplied old value directly
            // against the account's wire credential, without transforming it.
            if !valid_token(previous) || account.verify_token(previous).is_err() {
                return Ok(format!("Wrong password for user {actor}"));
            }
        } else if !self
            .services
            .accounts
            .role(&account.role)
            .is_some_and(|role| self.effective_role(id).may_delegate(role))
        {
            return Err("AccessDenied");
        }
        let mut next = self.services.accounts.clone();
        let token = if previous.is_some() && valid_token(password) {
            password.to_owned()
        } else {
            stock_token(password)?
        };
        next.users
            .get_mut(&key)
            .ok_or("UnknownUsername")?
            .set_password(Some(&token))?;
        self.commit_accounts(next)
            .map_err(|_| "Account change failed.")?;
        self.append_server_log("admin.log", &format!("{actor} changed password for {name}"));
        if let Some(target) = self.service_connection(name) {
            self.kick_service_player(target, "Your password changed.");
        }
        Ok("Password updated.".into())
    }
}
