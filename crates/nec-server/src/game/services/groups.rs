use std::collections::{BTreeMap, HashSet};
use std::time::{SystemTime, UNIX_EPOCH};

use nec_proto::inventory::ContainerId;
use nec_proto::services::{put_f32, put_i16, put_i32, put_i64, put_utf, Reader};
use nec_proto::PacketType::{self, *};
use serde::{Deserialize, Serialize};

use super::{canonical, save, Game, Services, Target};

mod commands;
mod war;

pub(super) const KEY: &str = "m7:groups:v1";
const MAX_MEMBERS: usize = 256;
const MAX_COORDINATE: i32 = 1_000_000;

#[derive(Default, Clone, Deserialize, Serialize)]
pub(super) struct Groups {
    factions: BTreeMap<String, Faction>,
    houses: BTreeMap<i32, House>,
    zones: BTreeMap<String, Zone>,
}

#[derive(Clone, Deserialize, Serialize)]
struct Zone {
    #[serde(flatten)]
    rect: Rect,
    // Older saves only recorded the rectangle and used title order.
    #[serde(default)]
    order: u64,
}

#[derive(Default)]
pub(super) struct GroupSessions {
    // None is a console invitation, distinct from a connected user named admin.
    invitations: BTreeMap<(i32, String, String), (Option<i16>, u64)>,
    pub(super) faction_stats: BTreeMap<i16, [bool; 2]>,
    spawn_buildings: HashSet<nec_world::BuildingId>,
    region_centers: Vec<(String, f32, f32)>,
    next_house_check: u64,
    wars: Vec<war::War>,
}

#[derive(Clone, Deserialize, Serialize)]
struct Roster {
    title: String,
    owner: String,
    members: BTreeMap<String, String>,
}

impl Roster {
    fn new(title: String, owner: String) -> Self {
        Self {
            title,
            owner,
            members: BTreeMap::new(),
        }
    }

    fn has(&self, key: &str) -> bool {
        self.owned_by(key) || self.members.contains_key(key)
    }

    fn owned_by(&self, key: &str) -> bool {
        canonical(&self.owner) == key
    }

    fn write_live(&self, out: &mut Vec<u8>, list_owner: bool) {
        put_utf(out, &self.title);
        put_utf(out, &self.owner);
        put_i16(out, self.members.len() as i16 + i16::from(list_owner));
        if list_owner {
            put_utf(out, &self.owner);
        }
        write_names(out, self.members.values());
    }

    fn transfer(&mut self, owner: String) {
        self.members.remove(&canonical(&owner));
        self.members.insert(
            canonical(&self.owner),
            std::mem::replace(&mut self.owner, owner),
        );
    }
}

impl Groups {
    pub(super) fn share_map_group(&self, a: &str, b: &str) -> bool {
        self.factions.values().map(|f| &f.roster)
            .chain(self.houses.values().map(|h| &h.roster))
            .any(|r| r.has(a) && r.has(b))
    }
}

fn write_names<'a>(out: &mut Vec<u8>, names: impl Iterator<Item = &'a String>) {
    for name in names {
        put_utf(out, name);
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
struct Rect {
    x: i32,
    y: i32,
    w: i32,
    h: i32,
}

impl Rect {
    fn new(x: i32, y: i32, w: i32, h: i32) -> Option<Self> {
        let x2 = x.checked_add(w)?;
        let y2 = y.checked_add(h)?;
        let bounds = -MAX_COORDINATE..=MAX_COORDINATE;
        ([x, y, x2, y2].iter().all(|p| bounds.contains(p)) && w > 0 && h > 0).then_some(Self {
            x,
            y,
            w,
            h,
        })
    }

    fn contains(self, x: i32, y: i32) -> bool {
        (self.x..self.x + self.w).contains(&x) && (self.y..self.y + self.h).contains(&y)
    }

    fn contains_position(self, (x, y, _): (f32, f32, f32)) -> bool {
        self.contains(x.floor() as i32, y.floor() as i32)
    }

    fn overlaps(self, other: Self) -> bool {
        self.x < other.x + other.w
            && other.x < self.x + self.w
            && self.y < other.y + other.h
            && other.y < self.y + self.h
    }

    fn stock_id(self) -> i32 {
        let sum = self.x.wrapping_add(self.y);
        (sum.wrapping_mul(sum.wrapping_add(1)) / 2).wrapping_add(self.x)
    }

    fn write(self, out: &mut Vec<u8>) {
        for value in [self.x, self.y, self.w, self.h] {
            put_i32(out, value);
        }
    }

    fn write_zone(self, out: &mut Vec<u8>, title: &str) {
        for value in [
            self.x,
            self.y,
            self.x + self.w,
            self.y + self.h,
            self.w + self.h,
        ] {
            put_i32(out, value);
        }
        put_utf(out, title);
    }
}

#[derive(Clone, Deserialize, Serialize)]
struct Faction {
    roster: Roster,
    tag: Option<(String, i32)>,
}

impl Faction {
    fn live(&self) -> Vec<u8> {
        let mut out = Vec::new();
        self.roster.write_live(&mut out, false);
        out.push(u8::from(self.tag.is_some()));
        if let Some((tag, colour)) = &self.tag {
            put_utf(&mut out, tag);
            put_i32(&mut out, *colour);
        }
        out
    }

    fn meta(&self, out: &mut Vec<u8>) {
        put_utf(out, &self.roster.title);
        put_utf(out, &self.roster.owner);
        put_i32(out, self.roster.members.len() as i32);
        out.push(u8::from(self.tag.is_some()));
        if let Some((tag, colour)) = &self.tag {
            put_utf(out, tag);
            for shift in [0, 8, 16] {
                put_f32(out, ((colour >> shift) & 0xff) as f32 / 255.0);
            }
        }
        write_names(out, self.roster.members.values());
    }
}

#[derive(Clone, Deserialize, Serialize)]
struct House {
    roster: Roster,
    rect: Rect,
    hit_points: i32,
    created: i64,
    visited: i64,
    #[serde(default)]
    location: String,
    respawn: BTreeMap<String, String>,
    // SafeHouse.load adds the owner in the constructor. A later setOwner
    // removes that row. This affects live sync only, never membership limits.
    #[serde(skip)]
    list_owner: bool,
}

impl House {
    fn live(&self) -> Vec<u8> {
        let mut out = Vec::new();
        self.roster.write_live(&mut out, self.list_owner);
        self.rect.write(&mut out);
        put_i32(&mut out, self.hit_points);
        put_i16(&mut out, self.respawn.len() as i16);
        write_names(&mut out, self.respawn.values());
        out
    }

    fn meta(&self, out: &mut Vec<u8>) {
        self.rect.write(out);
        put_utf(out, &self.roster.owner);
        put_i32(out, self.hit_points);
        put_i32(out, self.roster.members.len() as i32);
        write_names(out, self.roster.members.values());
        put_i64(out, self.visited);
        put_utf(out, &self.roster.title);
        put_i64(out, self.created);
        put_utf(out, &self.location);
        put_i32(out, self.respawn.len() as i32);
        write_names(out, self.respawn.values());
    }
}

fn wall_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as i64
}

fn label(value: &str, min: usize, max: usize) -> Option<String> {
    let value = value.trim();
    ((min..=max).contains(&value.encode_utf16().count()) && !value.chars().any(char::is_control))
        .then(|| value.to_owned())
}

fn invitation_body(
    ty: i32,
    key: &str,
    host: &str,
    invitee: &str,
    confirmed: Option<bool>,
) -> Vec<u8> {
    let mut body = Vec::new();
    if ty == 4 {
        put_utf(&mut body, key);
        put_utf(&mut body, host);
        put_utf(&mut body, invitee);
    } else {
        put_i32(&mut body, key.parse().expect("numeric safehouse ID"));
        put_utf(&mut body, invitee);
        put_utf(&mut body, host);
    }
    if let Some(accepted) = confirmed {
        body.push(u8::from(accepted));
    }
    body
}

// SafeHouse.setLocation uses the rectangle origin and the map preview
// centers of the configured spawn regions. Equal distances keep the first.
fn house_location(centers: &[(String, f32, f32)], rect: Rect) -> String {
    let mut best = 100_000.0_f32;
    let mut location = "";
    for (name, x, y) in centers {
        let distance = ((x - rect.x as f32).powi(2) + (y - rect.y as f32).powi(2)).sqrt();
        if distance < best {
            best = distance;
            location = name;
        }
    }
    location.to_owned()
}

#[test]
fn safehouse_location_uses_origin_and_first_nearest_configured_region() {
    let rect = Rect::new(100, 200, 30, 8).unwrap();
    let regions = [
        ("First".into(), 98.0, 200.0),
        ("Second".into(), 102.0, 200.0),
        ("Center".into(), 115.0, 204.0),
    ];
    assert_eq!(house_location(&regions, rect), "First");
    assert_eq!(house_location(&regions[1..], rect), "Second");
    assert_eq!(house_location(&[], rect), "");
    let media = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
    let installed = ["Muldraugh, KY", "Rosewood, KY"].map(|name| region_center(&media, name).unwrap());
    assert_eq!(house_location(&installed, Rect::new(8140, 11730, 6, 4).unwrap()), "Rosewood, KY");
    assert!(region_center(&media, "../maps/Muldraugh, KY").is_none());
}

fn region_center(media: &std::path::Path, name: &str) -> Option<(String, f32, f32)> {
    use std::path::{Component, Path};
    let mut parts = Path::new(name).components();
    if !matches!(parts.next(), Some(Component::Normal(_))) || parts.next().is_some() {
        return None;
    }
    let file = std::fs::read_to_string(media.join("maps").join(name).join("map.info")).ok()?;
    let (mut x, mut y) = (0.0, 0.0);
    for line in file.lines().map(str::trim) {
        if let Some(value) = line.strip_prefix("zoomX=") {
            x = value.trim().parse().ok()?;
        } else if let Some(value) = line.strip_prefix("zoomY=") {
            y = value.trim().parse().ok()?;
        }
    }
    Some((name.to_owned(), x, y))
}

impl Game {
    pub(crate) fn set_spawn_buildings(&mut self, data: &nec_game::GameData) {
        let centers = &mut self.services.group_sessions.region_centers;
        centers.clear();
        if let Some(media) = &self.services.media {
            centers.extend(data.spawn_regions.iter().filter_map(|r| region_center(media, &r.name)));
        }
        // Older Necrod worlds omitted the name. Keep a saved location even
        // if the server now offers a different selection of spawn regions.
        for house in self.services.groups.houses.values_mut() {
            if house.location.is_empty() {
                house.location = house_location(centers, house.rect);
            }
        }
        // Stock SpawnPoints.initServer2 skips regional spawn buildings
        // when an explicit server point was accepted at startup.
        if self.configured_spawn().is_some() {
            self.services.group_sessions.spawn_buildings.clear();
            return;
        }
        self.services.group_sessions.spawn_buildings = data
            .spawn_regions
            .iter()
            .flat_map(|region| region.points.iter())
            .flat_map(|(_, points)| points.iter())
            .filter_map(|&(x, y, z)| data.world.building_id_at(x as i32, y as i32, z as i32))
            .collect();
    }

    pub(in crate::game) fn is_registered_spawn_building(&self, building: nec_world::BuildingId) -> bool {
        self.services.group_sessions.spawn_buildings.contains(&building)
    }

    pub(crate) fn metadata(&self) -> Vec<u8> {
        let state = &self.services.groups;
        let mut out = Vec::new();
        put_i32(&mut out, state.houses.len() as i32);
        for house in state.houses.values() {
            house.meta(&mut out);
        }
        put_i32(&mut out, state.zones.len() as i32);
        // The client uses the first matching zone for overlapping squares.
        let mut zones: Vec<_> = state.zones.iter().collect();
        zones.sort_by_key(|(_, zone)| zone.order);
        for (title, zone) in zones {
            zone.rect.write_zone(&mut out, title);
        }
        put_i32(&mut out, state.factions.len() as i32);
        for faction in state.factions.values() {
            faction.meta(&mut out);
        }
        put_i32(&mut out, 0);
        out
    }

    pub(super) fn restore_groups(&mut self) {
        for house in self.services.groups.houses.values_mut() {
            house.list_owner = true;
        }
        let factions: Vec<_> = self.services.groups.factions.keys().cloned().collect();
        let houses: Vec<_> = self
            .services
            .groups
            .houses
            .keys()
            .map(i32::to_string)
            .collect();
        for key in factions {
            self.new_group_chat(4, key);
        }
        for key in houses {
            self.new_group_chat(5, key);
        }
    }

    pub(super) fn group_chat_member(&self, id: i16, ty: i32, key: &str) -> bool {
        let Some(player) = self.services.online.get(&id) else {
            return false;
        };
        self.roster(ty, key)
            .is_some_and(|roster| roster.has(&canonical(&player.username)))
    }

    fn roster(&self, ty: i32, key: &str) -> Option<&Roster> {
        if ty == 4 {
            Some(&self.services.groups.factions.get(key)?.roster)
        } else {
            Some(&self.services.groups.houses.get(&key.parse().ok()?)?.roster)
        }
    }

    fn belongs(&self, ty: i32, username: &str, except: &str) -> bool {
        if ty == 4 {
            self.services
                .groups
                .factions
                .iter()
                .any(|(key, faction)| key != except && faction.roster.has(username))
        } else {
            let except = except.parse().ok();
            self.services
                .groups
                .houses
                .iter()
                .any(|(id, house)| Some(*id) != except && house.roster.has(username))
        }
    }

    fn commit_groups(&mut self, next: Groups) -> Option<()> {
        if let Err(error) = save(self.inventory.store_mut(), KEY, &next) {
            eprintln!("m7: group change could not be saved: {error}");
            return None;
        }
        self.services.groups = next;
        Some(())
    }

    pub(crate) fn on_group_packet(&mut self, id: i16, kind: PacketType, payload: &[u8]) {
        let Some(actor) = self
            .services
            .online
            .get(&id)
            .filter(|player| player.joined)
            .map(|player| player.username.clone())
        else {
            return;
        };
        let result = match kind {
            WarStateSync => self.change_war(id, &actor, payload),
            SyncNonPvpZone => self.edit_zone(id, payload),
            FactionStats => self.update_faction_stats(id, payload),
            FactionCreate => self.create_faction(id, &actor, payload),
            FactionInvite | FactionAccept | SafehouseInvite | SafehouseAccept => {
                self.group_invitation(id, &actor, kind, payload)
            }
            FactionRemoveMember | FactionChangeOwner | FactionChangeTag | FactionChangeTitle
            | FactionDisband => self.edit_faction(id, &actor, kind, payload),
            SafehouseClaim | SafezoneClaim => self.claim_safehouse(id, &actor, kind, payload),
            SafehouseChangeMember
            | SafehouseChangeOwner
            | SafehouseChangeRespawn
            | SafehouseChangeTitle
            | SafehouseRelease => self.edit_house(id, &actor, kind, payload),
            _ => None,
        };
        if result.is_none() && matches!(kind, SyncNonPvpZone | SafehouseClaim | SafezoneClaim) {
            eprintln!("m7: refused {kind:?} for player {id}");
        }
    }

    fn eligible_faction(&self, id: i16) -> bool {
        self.services.options.flag("Faction")
            && (self.has_capability(id, "FactionCheat")
                || self.survived_hours(id)
                    >= self.services.options.int("FactionDaySurvivedToCreate") as f64 * 24.0)
    }

    fn survived_hours(&self, id: i16) -> f64 {
        self.bodies
            .get(&id)
            .map_or(0.0, |body| body.condition.hours_survived)
    }

    fn create_faction(&mut self, id: i16, actor: &str, payload: &[u8]) -> Option<()> {
        let mut read = Reader::new(payload);
        let name = label(&read.utf().ok()?, 3, 15)?;
        let key = canonical(&name);
        let owner = canonical(actor);
        if canonical(&read.utf().ok()?) != owner
            || !self.eligible_faction(id)
            || self.belongs(4, &owner, "")
            || self.services.groups.factions.contains_key(&key)
        {
            return None;
        }
        read.finish().ok()?;
        let faction = Faction {
            roster: Roster::new(name, actor.to_owned()),
            tag: None,
        };
        let body = faction.live();
        let mut next = self.services.groups.clone();
        next.factions.insert(key.clone(), faction);
        self.commit_groups(next)?;
        self.new_group_chat(4, key);
        self.push(Target::Near, FactionSync, body);
        self.reconcile_chats();
        Some(())
    }

    fn edit_faction(
        &mut self,
        id: i16,
        actor: &str,
        kind: PacketType,
        payload: &[u8],
    ) -> Option<()> {
        let mut read = Reader::new(payload);
        let old_title = read.utf().ok()?;
        let key = canonical(&old_title);
        let actor = canonical(actor);
        let mut next = self.services.groups.clone();
        let faction = next.factions.get_mut(&key)?;
        let old_title = faction.roster.title.clone();
        let manager = faction.roster.owned_by(&actor) || self.has_capability(id, "FactionCheat");
        let (packet, body) = match kind {
            FactionRemoveMember => {
                let name = canonical(&read.utf().ok()?);
                if !manager && actor != name {
                    return None;
                }
                faction.roster.members.remove(&name)?;
                (FactionSync, faction.live())
            }
            FactionChangeOwner if manager => {
                let name = read.utf().ok()?;
                let owner = self.service_player(&name)?;
                let key_name = canonical(&name);
                if !self.eligible_faction(owner)
                    || self.belongs(4, &key_name, &key)
                    || faction.roster.owned_by(&key_name)
                    || (!faction.roster.has(&key_name)
                        && faction.roster.members.len() >= MAX_MEMBERS)
                {
                    return None;
                }
                faction
                    .roster
                    .transfer(self.services.online[&owner].username.clone());
                (FactionSync, faction.live())
            }
            FactionChangeTag if manager => {
                faction.tag = if read.bool().ok()? {
                    let tag = label(&read.utf().ok()?, 1, 4)?;
                    if (faction.roster.members.len() + 1)
                        < self
                            .services
                            .options
                            .int("FactionPlayersRequiredForTag")
                            .max(0) as usize
                    {
                        return None;
                    }
                    Some((tag, read.i32().ok()?))
                } else {
                    None
                };
                (FactionSync, faction.live())
            }
            FactionChangeTitle if manager => {
                let title = label(&read.utf().ok()?, 3, 15)?;
                let destination = canonical(&title);
                faction.roster.title = title.clone();
                let faction = next.factions.remove(&key)?;
                if next.factions.insert(destination, faction).is_some() {
                    return None;
                }
                let mut body = Vec::new();
                put_utf(&mut body, &old_title);
                put_utf(&mut body, &title);
                read.finish().ok()?;
                self.commit_groups(next)?;
                self.clear_group_invitations(4, &key);
                self.rename_group_chat(4, key, canonical(&title));
                self.push(Target::Near, kind, body);
                return Some(());
            }
            FactionDisband if manager => {
                next.factions.remove(&key);
                let mut body = Vec::new();
                put_utf(&mut body, &old_title);
                (kind, body)
            }
            _ => return None,
        };
        read.finish().ok()?;
        self.commit_groups(next)?;
        if matches!(kind, FactionDisband | FactionChangeOwner) {
            self.clear_group_invitations(4, &key);
        }
        if kind == FactionDisband {
            self.remove_group_chat(4, key);
        }
        self.push(Target::Near, packet, body);
        self.reconcile_chats();
        Some(())
    }

    fn group_invitation(
        &mut self,
        id: i16,
        actor: &str,
        kind: PacketType,
        payload: &[u8],
    ) -> Option<()> {
        let mut read = Reader::new(payload);
        let (ty, key, host, invitee) = if matches!(kind, FactionInvite | FactionAccept) {
            (
                4,
                canonical(&read.utf().ok()?),
                read.utf().ok()?,
                read.utf().ok()?,
            )
        } else {
            let key = read.i32().ok()?.to_string();
            let invitee = read.utf().ok()?;
            (5, key, read.utf().ok()?, invitee)
        };
        let accepting = matches!(kind, FactionAccept | SafehouseAccept);
        let accepted = if accepting {
            Some(read.bool().ok()?)
        } else {
            None
        };
        read.finish().ok()?;
        let roster = self.roster(ty, &key)?;
        let wire_key = if ty == 4 {
            roster.title.clone()
        } else {
            key.clone()
        };
        let actor_key = canonical(actor);
        let invitee_key = canonical(&invitee);
        let host_key = canonical(&host);
        if ty == 5 && (invitee.is_empty() || host.is_empty()) {
            return None;
        }
        if ty == 5 && !self.has_capability(id, "CanSetupSafehouses") {
            if accepting {
                if actor_key != invitee_key {
                    return self.reject_house_action(id, actor, kind, "SafeHousePlayer", "player not found");
                }
                if self.belongs(5, &invitee_key, "") {
                    return self.reject_house_action(id, actor, kind, "SafeHousePlayer",
                        "player is already member or owner of safehouse");
                }
            } else if !roster.owned_by(&actor_key) {
                return self.reject_house_action(id, actor, kind, "SafeHouseOwner", "owner not found");
            }
        }
        let offer = (ty, key.clone(), invitee_key.clone());
        let override_cap = if ty == 4 {
            "FactionCheat"
        } else {
            "CanSetupSafehouses"
        };
        let now = self.now_ms();
        if let Some(accepted) = accepted {
            if actor_key != invitee_key {
                return None;
            }
            let (inviter, expires) = *self.services.group_sessions.invitations.get(&offer)?;
            let host_name = match inviter {
                Some(id) if roster.owned_by(&host_key) || self.has_capability(id, override_cap) => {
                    self.services.online.get(&id)?.username.clone()
                }
                None if ty == 5 => "admin".to_owned(),
                _ => return None,
            };
            if now > expires || canonical(&host_name) != host_key {
                return None;
            }
            if accepted {
                if self.belongs(ty, &invitee_key, "") || roster.members.len() >= MAX_MEMBERS {
                    return None;
                }
                let mut next = self.services.groups.clone();
                let (packet, body) = if ty == 4 {
                    let faction = next.factions.get_mut(&key)?;
                    faction
                        .roster
                        .members
                        .insert(invitee_key.clone(), actor.to_owned());
                    (FactionSync, faction.live())
                } else {
                    let house = next.houses.get_mut(&key.parse().ok()?)?;
                    house
                        .roster
                        .members
                        .insert(invitee_key.clone(), actor.to_owned());
                    (SafehouseSync, house.live())
                };
                self.commit_groups(next)?;
                self.services
                    .group_sessions
                    .invitations
                    .retain(|(t, _, receiver), _| *t != ty || receiver != &invitee_key);
                self.push(Target::Near, packet, body);
            } else if ty == 5 {
                let body = self.services.groups.houses.get(&key.parse().ok()?)?.live();
                self.push(Target::Near, SafehouseSync, body);
            }
            self.services.group_sessions.invitations.remove(&offer);
            let body = invitation_body(ty, &wire_key, &host_name, actor, Some(accepted));
            if ty == 5 {
                self.push(Target::Near, kind, body);
            } else {
                self.push(Target::Player(inviter?), kind, body.clone());
                self.push(Target::Player(id), kind, body);
            }
            if accepted {
                self.reconcile_chats();
            }
        } else {
            if host_key != actor_key
                || !(roster.owned_by(&actor_key) || self.has_capability(id, override_cap))
                || self.belongs(ty, &invitee_key, "")
                || roster.members.len() >= MAX_MEMBERS
            {
                return None;
            }
            let target = self.service_player(&invitee)?;
            let target_name = &self.services.online.get(&target)?.username;
            let body = invitation_body(ty, &wire_key, actor, target_name, None);
            self.services
                .group_sessions
                .invitations
                .insert(offer, (Some(id), now.saturating_add(300_000)));
            self.push(Target::Player(target), kind, body);
        }
        Some(())
    }

    fn clear_group_invitations(&mut self, ty: i32, key: &str) {
        self.services
            .group_sessions
            .invitations
            .retain(|(group, name, _), _| *group != ty || name != key);
    }

    pub(super) fn forget_group_player(&mut self, id: i16, name: &str) {
        let name = canonical(name);
        self.services.group_sessions.faction_stats.remove(&id);
        self.services
            .group_sessions
            .invitations
            .retain(|(_, _, target), (sender, _)| *sender != Some(id) && *target != name);
    }

    fn update_faction_stats(&mut self, id: i16, payload: &[u8]) -> Option<()> {
        let mut read = Reader::new(payload);
        if !self.wire_player_is(id, read.i16().ok()?) {
            return None;
        }
        let flags = [read.bool().ok()?, read.bool().ok()?];
        read.finish().ok()?;
        self.services.group_sessions.faction_stats.insert(id, flags);
        let observers: Vec<_> = self
            .remote_players
            .iter()
            .filter_map(|&(observer, subject)| (subject == id).then_some(observer))
            .collect();
        for observer in observers {
            self.push(
                Target::Player(observer),
                FactionStats,
                faction_flags(id, flags),
            );
        }
        Some(())
    }

    pub(in crate::game) fn faction_stats_for(&self, id: i16) -> Option<Vec<u8>> {
        Some(faction_flags(
            id,
            *self.services.group_sessions.faction_stats.get(&id)?,
        ))
    }

    fn edit_zone(&mut self, id: i16, payload: &[u8]) -> Option<()> {
        if !self.has_capability(id, "CanSetupNonPVPZone") {
            return None;
        }
        let mut read = Reader::new(payload);
        let (x, y, x2, y2) = (
            read.i32().ok()?,
            read.i32().ok()?,
            read.i32().ok()?,
            read.i32().ok()?,
        );
        let _reported_size = read.i32().ok()?;
        let title = read.utf().ok()?;
        if label(&title, 1, 80).is_none() || title.len() > 320 {
            return None;
        }
        let remove = read.bool().ok()?;
        read.finish().ok()?;
        let mut next = self.services.groups.clone();
        let rect = if remove {
            let Some(zone) = next.zones.remove(&title) else {
                return Some(());
            };
            zone.rect
        } else {
            let rect = Rect::new(
                x.min(x2),
                y.min(y2),
                x.max(x2).checked_sub(x.min(x2))?,
                y.max(y2).checked_sub(y.min(y2))?,
            )?;
            if let Some(old) = next.zones.get(&title) {
                return (old.rect == rect).then_some(());
            }
            let order = next.zones.values().map(|z| z.order).max().unwrap_or(0).checked_add(1)?;
            next.zones.insert(title.clone(), Zone { rect, order });
            rect
        };
        self.commit_groups(next)?;
        let mut body = Vec::new();
        rect.write_zone(&mut body, &title);
        body.push(u8::from(remove));
        self.push(Target::OthersOfPlayer(id), SyncNonPvpZone, body);
        Some(())
    }

    fn reject_house_action(
        &mut self,
        id: i16,
        actor: &str,
        kind: PacketType,
        check: &'static str,
        message: &str,
    ) -> Option<()> {
        self.validation_failure(id, actor, "AntiCheatSafeHouse", check,
            &format!("{kind:?}Packet: {message}"));
        // Disabling penalties never authorizes an otherwise invalid roster edit.
        None
    }

    fn claim_safehouse(
        &mut self,
        id: i16,
        actor: &str,
        kind: PacketType,
        payload: &[u8],
    ) -> Option<()> {
        let mut read = Reader::new(payload);
        let reported = read.i16().ok()?;
        let title = label(&read.utf().ok()?, 1, 80)?;
        let admin = self.has_capability(id, "CanSetupSafehouses");
        let options = &self.services.options;
        if !(options.flag("PlayerSafehouse") || options.flag("AdminSafehouse") && admin)
            || (!admin && self.survived_hours(id)
                < options.int("SafehouseDaySurvivedToClaim") as f64 * 24.0)
            || (kind == SafezoneClaim && !admin)
        {
            return None;
        }
        let position = *self.positions.get(&id)?;
        let rect = if kind == SafezoneClaim {
            let rect = Rect::new(
                read.i32().ok()?,
                read.i32().ok()?,
                read.i32().ok()?,
                read.i32().ok()?,
            )?;
            let limit = options.int("MaxSafezoneSize");
            if limit > 0 && i64::from(rect.w) * i64::from(rect.h) > i64::from(limit) {
                return None;
            }
            let terrain = self
                .map
                .as_ref()?
                .chunk(rect.x.div_euclid(8), rect.y.div_euclid(8))?;
            if !terrain.squares.iter().any(|square| {
                square.z == 0
                    && i32::from(square.x) == rect.x.rem_euclid(8)
                    && i32::from(square.y) == rect.y.rem_euclid(8)
            }) {
                return None;
            }
            rect
        } else {
            let position = [position.0, position.1, position.2].map(|p| p.floor() as i32);
            let square = [read.f32().ok()?, read.f32().ok()?, read.f32().ok()?];
            if !square.iter().all(|p| p.is_finite()) || position != square.map(|p| p.floor() as i32)
            {
                return None;
            }
            let [x, y, z] = position;
            let map = self.map.as_ref()?;
            let building = map.building_id_at(x, y, z)?;
            if self.is_registered_spawn_building(building) {
                return None;
            }
            if !options.flag("SafehouseAllowNonResidential") {
                let rooms = map.building_rooms(building);
                if !rooms
                    .iter()
                    .any(|(_, room)| matches!(room.name.as_str(), "bedroom" | "livingroom"))
                    || rooms.iter().any(|(_, room)| {
                        !matches!(
                            room.name.as_str(),
                            "bathroom"
                                | "bedroom"
                                | "closet"
                                | "fishingstorage"
                                | "garage"
                                | "hall"
                                | "kidsbedroom"
                                | "kitchen"
                                | "laundry"
                                | "livingroom"
                                | "diningroom"
                                | "sewingroom"
                                | "office"
                                | "emptyoutside"
                                | "empty"
                        )
                    })
                {
                    return None;
                }
            }
            let (x, y, x2, y2) = map.building_bounds_at(x, y, z)?;
            let rect = Rect::new(
                x.checked_sub(2)?,
                y.checked_sub(2)?,
                x2.checked_sub(x)?.checked_add(5)?,
                y2.checked_sub(y)?.checked_add(5)?,
            )?;
            if self.positions.iter().any(|(&other, &pos)| {
                other != id && !self.dead.contains(&other) && rect.contains_position(pos)
            }) {
                return None;
            }
            rect
        };
        read.finish().ok()?;
        let key = rect.stock_id();
        if self.services.groups.houses.contains_key(&key)
            || self
                .services
                .groups
                .houses
                .values()
                .any(|house| house.rect.overlaps(rect))
        {
            return None;
        }
        // SafezoneClaim uses OnlinePlayer for the editor's selected owner.
        // Residential claims instead identify the caller or their local slot.
        let owner = if kind == SafezoneClaim {
            let selected = self.services.online.get(&reported)?;
            if !selected.joined {
                return None;
            }
            selected.username.as_str()
        } else {
            if !self.wire_player_is(id, reported) {
                if admin { return None; }
                return self.reject_house_action(id, actor, kind, "SafeHousePlayer", "player not found");
            }
            actor
        };
        if self.belongs(5, &canonical(owner), "") {
            if admin { return None; }
            return self.reject_house_action(id, actor, kind, "SafeHousePlayer",
                "player is already member or owner of safehouse");
        }
        let date = wall_ms();
        let house = House {
            roster: Roster::new(title, owner.to_owned()),
            list_owner: false,
            rect,
            hit_points: 0,
            created: date,
            visited: date,
            location: house_location(&self.services.group_sessions.region_centers, rect),
            respawn: BTreeMap::new(),
        };
        let body = house.live();
        let mut next = self.services.groups.clone();
        next.houses.insert(key, house);
        self.commit_groups(next)?;
        self.new_group_chat(5, key.to_string());
        self.push(Target::Near, SafehouseSync, body);
        self.reconcile_chats();
        Some(())
    }

    fn edit_house(
        &mut self,
        id: i16,
        username: &str,
        kind: PacketType,
        payload: &[u8],
    ) -> Option<()> {
        let mut read = Reader::new(payload);
        let key = read.i32().ok()?;
        let mut next = self.services.groups.clone();
        let house = next.houses.get_mut(&key)?;
        let actor = canonical(username);
        let manager =
            house.roster.owned_by(&actor) || self.has_capability(id, "CanSetupSafehouses");
        if kind == SafehouseRelease {
            read.finish().ok()?;
            if !manager {
                return self.reject_house_action(id, username, kind, "SafeHouseOwner", "owner not found");
            }
            return self.release_house(key);
        }
        let value = read.utf().ok()?;
        let member = canonical(&value);
        let respawn = if kind == SafehouseChangeRespawn { read.bool().ok()? } else { false };
        read.finish().ok()?;
        // PacketTypes runs consistency checks before applying the configured penalty.
        if value.is_empty() || (kind == SafehouseChangeMember && house.roster.owned_by(&member)) {
            return None;
        }
        if kind == SafehouseChangeOwner {
            let player = self.service_player(&member)?;
            if self.survived_hours(player)
                < self.services.options.int("SafehouseDaySurvivedToClaim") as f64 * 24.0
                || house.roster.owned_by(&member)
                || self.belongs(5, &member, &key.to_string())
            {
                return None;
            }
        }
        if matches!(kind, SafehouseChangeMember | SafehouseChangeRespawn) {
            if !manager && actor != member {
                return self.reject_house_action(id, username, kind, "SafeHouseMember",
                    "player not found and sender is not owner");
            }
            if !house.roster.has(&member) && !self.has_capability(id, "CanSetupSafehouses") {
                return self.reject_house_action(id, username, kind, "SafeHouseMember",
                    "player is not member or owner of safehouse");
            }
        } else if !manager {
            return self.reject_house_action(id, username, kind, "SafeHouseOwner", "owner not found");
        }
        let eject = match kind {
            SafehouseChangeMember if manager || member == actor => {
                house.roster.members.remove(&member)?;
                house.respawn.remove(&member);
                self.service_player(&member)
            }
            SafehouseChangeOwner if manager => {
                let player = self.service_player(&member)?;
                if !house.roster.has(&member) && house.roster.members.len() >= MAX_MEMBERS {
                    return None;
                }
                house.list_owner = false;
                house
                    .roster
                    .transfer(self.services.online[&player].username.clone());
                None
            }
            SafehouseChangeTitle if manager => {
                house.roster.title = label(&value, 1, 80)?;
                None
            }
            SafehouseChangeRespawn if (manager || actor == member) && house.roster.has(&member) => {
                if respawn {
                    let name = house
                        .roster
                        .members
                        .get(&member)
                        .unwrap_or(&house.roster.owner)
                        .clone();
                    house.respawn.insert(member, name);
                } else {
                    house.respawn.remove(&member);
                }
                None
            }
            _ => return None,
        };
        let body = house.live();
        self.commit_groups(next)?;
        if kind == SafehouseChangeOwner {
            self.clear_group_invitations(5, &key.to_string());
        }
        self.push(Target::Near, SafehouseSync, body);
        self.reconcile_chats();
        if let Some(player) = eject {
            if let Some(&position) = self.positions.get(&player) {
                self.enforce_house_entry(player, position);
            }
        }
        Some(())
    }

    fn release_house(&mut self, key: i32) -> Option<()> {
        let mut next = self.services.groups.clone();
        next.houses.remove(&key)?;
        self.commit_groups(next)?;
        self.clear_group_invitations(5, &key.to_string());
        self.services.group_sessions.wars.retain(|w| w.house != key);
        self.remove_group_chat(5, key.to_string());
        self.push(Target::Near, SafehouseRelease, key.to_be_bytes().to_vec());
        self.reconcile_chats();
        Some(())
    }

    pub(crate) fn safehouse_spawn(&self, player: i16) -> Option<(i32, i32, i32)> {
        if !self.services.options.flag("SafehouseAllowRespawn") {
            return None;
        }
        let user = canonical(&self.services.online.get(&player)?.username);
        let house = self
            .services
            .groups
            .houses
            .values()
            .find(|house| house.roster.has(&user) && house.respawn.contains_key(&user))?;
        Some((
            house.rect.x + house.rect.h / 2,
            house.rect.y + house.rect.w / 2,
            0,
        ))
    }

    pub(in crate::game) fn enforce_house_entry(
        &mut self,
        player: i16,
        position: (f32, f32, f32),
    ) -> bool {
        let Some(house) = self.entry_block(player, position) else {
            return true;
        };
        let outside = self
            .positions
            .get(&player)
            .copied()
            .filter(|&p| !house.rect.contains_position(p))
            .unwrap_or_else(|| self.house_exit(player, house.rect));
        self.teleport_service_player(player, outside);
        false
    }

    pub(crate) fn admitted_spawn(&self, player: i16, position: (f32, f32, f32)) -> (f32, f32, f32) {
        self.entry_block(player, position)
            .map_or(position, |house| self.house_exit(player, house.rect))
    }

    fn house_exit(&self, player: i16, rect: Rect) -> (f32, f32, f32) {
        let mut x = rect.x - 1;
        let mut y = rect.y - 1;
        while let Some(adjacent) = self.restricted_house(player, x, y) {
            x = adjacent.rect.x - 1;
            y = adjacent.rect.y - 1;
        }
        (x as f32 + 0.5, y as f32 + 0.5, 0.0)
    }

    fn entry_block(&self, player: i16, position: (f32, f32, f32)) -> Option<&House> {
        if self.services.options.flag("SafehouseAllowTrepass") {
            return None;
        }
        let house =
            self.restricted_house(player, position.0.floor() as i32, position.1.floor() as i32)?;
        (!self.house_open_to_outsiders(house)).then_some(house)
    }

    fn house_open_to_outsiders(&self, house: &House) -> bool {
        self
            .services
            .options
            .flag("DisableSafehouseWhenOwnerConnected")
            && self
                .services
                .online
                .values()
                .any(|online| online.joined && house.roster.has(&canonical(&online.username)))
    }

    fn restricted_house(&self, player: i16, x: i32, y: i32) -> Option<&House> {
        self.services.restricted_house(player, x, y)
    }

    pub(in crate::game) fn house_interaction_allowed(&self, player: i16, x: i32, y: i32) -> bool {
        self.restricted_house(player, x, y).is_none()
    }

    pub(in crate::game) fn safehouse_trespass_enabled(&self) -> bool {
        self.services.options.flag("SafehouseAllowTrepass")
    }

    pub(in crate::game) fn house_construction_allowed(&self, player: i16, x: i32, y: i32) -> bool {
        self.restricted_house(player, x, y)
            .is_none_or(|house| self.house_open_to_outsiders(house))
    }

    pub(in crate::game) fn belongs_to_safehouse_at(&self, player: i16, x: i32, y: i32) -> bool {
        let Some(online) = self.services.online.get(&player) else {
            return false;
        };
        let actor = canonical(&online.username);
        self.services
            .groups
            .houses
            .values()
            .any(|house| house.rect.contains(x, y) && house.roster.has(&actor))
    }

    pub(in crate::game) fn non_pvp_zone_at(&self, x: i32, y: i32) -> bool {
        self.services.groups.zones.values().any(|zone| zone.rect.contains(x, y))
    }

    pub(in crate::game) fn player_in_safety_zone(&self, id: i16) -> bool {
        self.positions.get(&id).is_some_and(|&pos| {
            self.services.groups.zones.values().any(|zone| zone.rect.contains_position(pos))
        })
    }

    // SafetySystemManager.update pauses the player's clock in the union
    // of all zones and publishes the state on both membership edges.
    pub(in crate::game) fn sync_safety_zones(&mut self, now: u64) {
        if self.services.groups.zones.is_empty() && self.safety_zone_since.is_empty() {
            return;
        }
        let changed: Vec<_> = self.slots.keys().copied()
            .filter(|id| !self.dead.contains(id) && self.positions.contains_key(id))
            .filter(|id| self.player_in_safety_zone(*id) != self.safety_zone_since.contains_key(id))
            .collect();
        for id in changed {
            if let Some(start) = self.safety_zone_since.remove(&id) {
                if let Some(end) = self.safety_cooldowns.get_mut(&id) {
                    if *end > start {
                        *end = end.saturating_add(now.saturating_sub(start));
                    }
                }
                if let Some(crate::game::PlayerSafety::Toggle { due_ms, .. }) = self.safety_toggles.get_mut(&id) {
                    if *due_ms > start {
                        *due_ms = due_ms.saturating_add(now.saturating_sub(start));
                    }
                }
                self.log_safety(id, "restore");
            } else {
                self.safety_zone_since.insert(id, now);
                self.log_safety(id, "store");
            }
            self.push(Target::Near, PacketType::ChangeSafety, self.safety_state(id).encode_update(id));
        }
    }

    #[cfg(test)]
    pub(in crate::game) fn group_pvp_allowed(
        &self,
        attacker: i16,
        target: i16,
        non_melee: bool,
    ) -> bool {
        !self.player_god_mode(target) && self.faction_denial(attacker, target, non_melee).is_none()
            && !self.player_in_safety_zone(attacker) && !self.player_in_safety_zone(target)
    }

    fn faction_denial(&self, attacker: i16, target: i16, non_melee: bool) -> Option<&'static str> {
        let same_faction = self.services.groups.factions.keys().any(|key| {
            self.group_chat_member(attacker, 4, key) && self.group_chat_member(target, 4, key)
        });
        if !same_faction {
            return None;
        }
        if non_melee {
            return Some("only melee pvp is allowed for faction members");
        }
        let enabled = [attacker, target].iter().any(|id| {
            self.services.group_sessions.faction_stats.get(id).is_some_and(|flags| flags[1])
        });
        (!enabled).then_some("faction melee pvp is disabled by players")
    }

    // Only consistent player entries reach this point. Stock may skip a zone
    // entry without an account action. Never turn that skip into permission.
    pub(in crate::game) fn player_event_allowed(
        &mut self, attacker: i16, target: i16, non_melee: bool, packet: &'static str,
    ) -> bool {
        let reason = if self.player_god_mode(target) {
            "target is in god-mode"
        } else if !self.health_rules.pvp {
            "server pvp is disabled"
        } else if let Some(reason) = self.faction_denial(attacker, target, non_melee) {
            reason
        } else if self.health_rules.safety && self.safety_state(attacker).enabled && self.safety_state(target).enabled {
            "pvp is disabled by players"
        } else if let Some(id) = [attacker, target].into_iter().find(|&id| self.player_in_safety_zone(id)) {
            if !self.safety_zone_since.get(&id).is_some_and(|&start| self.now_ms().saturating_sub(start) < 1500) {
                return false;
            }
            if id == attacker { "wielder is in non-pvp zone" } else { "target is in non-pvp zone" }
        } else {
            return true;
        };
        let owner = self.connection_owner(attacker);
        if let Some(actor) = self.services.online.get(&owner).map(|p| p.username.clone()) {
            self.validation_failure(owner, &actor, "AntiCheatSafety", "Safety",
                &format!("{packet}: {reason}"));
        }
        false
    }

    pub(in crate::game) fn update_houses(&mut self) {
        self.tick_wars();
        let now = self.now_ms();
        if now < self.services.group_sessions.next_house_check {
            return;
        }
        self.services.group_sessions.next_house_check = now.saturating_add(60_000);
        self.services
            .group_sessions
            .invitations
            .retain(|_, (_, expires)| *expires > now);
        self.expire_houses_at(wall_ms());
    }

    pub(super) fn expire_houses_at(&mut self, wall: i64) {
        let hours = self.services.options.int("SafeHouseRemovalTime");
        let mut next = self.services.groups.clone();
        let mut expired = Vec::new();
        let mut visited = false;
        for (&key, house) in &mut next.houses {
            if self.services.online.iter().any(|(id, player)| {
                player.joined
                    && house.roster.has(&canonical(&player.username))
                    && self
                        .positions
                        .get(id)
                        .is_some_and(|&position| house.rect.contains_position(position))
            }) {
                house.visited = wall;
                visited = true;
            } else if hours > 0
                && wall.saturating_sub(house.visited) > i64::from(hours) * 3_600_000
            {
                expired.push(key);
            }
        }
        if visited {
            self.commit_groups(next);
        }
        for key in expired {
            self.release_house(key);
        }
    }
}

impl Services {
    fn restricted_house(&self, player: i16, x: i32, y: i32) -> Option<&House> {
        let online = self.online.get(&player)?;
        if self
            .accounts
            .role_for(&online.username)
            .has("CanGoInsideSafehouses")
        {
            return None;
        }
        let actor = canonical(&online.username);
        self.groups
            .houses
            .values()
            .find(|house| {
                house.rect.contains(x, y)
                    && !house.roster.has(&actor)
                    && !self.war_access(house, &actor)
            })
    }

    pub(in crate::game) fn house_container_allowed(
        &self,
        player: i16,
        container: &ContainerId,
    ) -> bool {
        if self.options.flag("SafehouseAllowLoot") {
            return true;
        }
        container_squares_pass(container, |x, y| {
            self.restricted_house(player, x, y).is_none()
        })
    }

    // Chunks can be requested before the character has joined. Omit
    // protected contents until the recipient has a known identity.
    pub(in crate::game) fn storage_snapshot_allowed(&self, player: i16, container: &ContainerId) -> bool {
        !self.protected_container(container)
            || (self.online.contains_key(&player) && self.house_container_allowed(player, container))
    }

    pub(in crate::game) fn protected_container(&self, container: &ContainerId) -> bool {
        !self.options.flag("SafehouseAllowLoot")
            && !container_squares_pass(container, |x, y| {
                self.groups
                    .houses
                    .values()
                    .all(|house| !house.rect.contains(x, y))
            })
    }

    pub(in crate::game) fn has_safehouse_at(&self, x: i32, y: i32) -> bool {
        self.groups
            .houses
            .values()
            .any(|house| house.rect.contains(x, y))
    }
}

fn container_squares_pass(container: &ContainerId, allowed: impl Fn(i32, i32) -> bool) -> bool {
    match container {
        ContainerId::DeadBody { x, y, .. }
        | ContainerId::WorldObject { x, y, .. }
        | ContainerId::IsoObject { x, y, .. }
        | ContainerId::ObjectContainer { x, y, .. }
        | ContainerId::ObjectInVehicle { x, y, .. }
        | ContainerId::Vehicle { x, y, .. } => allowed(*x, *y),
        ContainerId::Floor { x, y, squares, .. } => {
            allowed(*x, *y) && squares.iter().all(|&(x, y)| allowed(x, y))
        }
        _ => true,
    }
}

fn faction_flags(id: i16, flags: [bool; 2]) -> Vec<u8> {
    let mut result = id.to_be_bytes().to_vec();
    result.extend(flags.map(u8::from));
    result
}
