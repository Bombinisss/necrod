//! Direct-IP WorldMapPlayerPosition. Clients request identity when a revision changes.
use std::collections::{BTreeMap, BTreeSet};

use nec_proto::services::{put_f32, put_i16, put_i32, put_utf, Reader};
use nec_proto::PacketType;

use super::{canonical, Game, Target};

#[derive(Default)]
pub(super) struct WorldMap {
    next_ms: u64,
    entries: BTreeMap<i16, (i16, Identity)>,
}

impl WorldMap {
    pub(super) fn forget(&mut self, id: i16) {
        self.entries.remove(&id);
    }
}

#[derive(PartialEq)]
struct Identity {
    username: String,
    first: String,
    last: String,
    role: String,
    power: i32,
    flags: [u8; 3],
}

impl Identity {
    fn access(&self) -> &'static str {
        match self.role.as_str() {
            "admin" => "Admin",
            "moderator" => "Moderator",
            "overseer" => "Overseer",
            "gm" => "GM",
            "observer" => "Observer",
            _ => "None",
        }
    }
}

fn disguised<'a>(tags: impl Iterator<Item = &'a str>) -> bool {
    let (mut upper, mut lower) = (false, false);
    for tag in tags {
        match tag {
            "base:isdisguise" => return true,
            "base:isupperdisguise" => upper = true,
            "base:islowerdisguise" => lower = true,
            _ => {}
        }
    }
    upper && lower
}

impl Game {
    fn map_identity(&self, id: i16) -> Identity {
        let options = &self.services.options;
        let catalog = self.inventory.catalog();
        let role = self.effective_role(id);
        let hidden = (options.flag("UsernameDisguises") || options.flag("HideDisguisedUserName"))
            && disguised(
                self.worn_garments
                    .get(&id)
                    .into_iter()
                    .flatten()
                    .filter_map(|item| catalog.info(catalog.lookup(&item.item_type)?))
                    .flat_map(|info| info.script.tags.iter().map(String::as_str)),
            )
            // Stock checks the wearer's square even for members and online owners.
            && (!options.flag("SafehouseDisableDisguises")
                || role.has("CanGoInsideSafehouses")
                || !self.positions.get(&id).is_some_and(|&(x, y, _)| {
                    self.services.has_safehouse_at(x.floor() as i32, y.floor() as i32)
                }));
        let (first, last) = self
            .descriptors
            .get(&id)
            .and_then(|bytes| {
                let mut reader = Reader::new(bytes.get(4..)?);
                Some((reader.utf().ok()?, reader.utf().ok()?))
            })
            .unwrap_or_default();
        // Stock Roles.addStatic includes the None sentinel for these two roles.
        let sentinel = matches!(role.name.as_str(), "admin" | "moderator");
        Identity {
            username: self.services.online[&id].username.clone(),
            first,
            last,
            role: role.name.clone(),
            power: role.capabilities.len() as i32 + i32::from(sentinel),
            flags: [
                self.player_invisible(id) as u8,
                hidden as u8,
                role.has("SeesInvisiblePlayers") as u8,
            ],
        }
    }

    fn refresh_map_entry(&mut self, id: i16) {
        let identity = self.map_identity(id);
        let entries = &mut self.services.map.entries;
        if let Some((revision, old)) = entries.get_mut(&id) {
            if *old != identity {
                *revision = revision.wrapping_add(1);
                *old = identity;
            }
        } else {
            entries.insert(id, (1, identity));
        }
    }

    fn map_mode(&self, viewer: i16) -> i32 {
        if self.has_capability(viewer, "SeeWorldMap") {
            4
        } else {
            self.services.options.int("MapRemotePlayerVisibility")
        }
    }

    fn map_visible(&self, viewer: i16, other: i16, mode: i32) -> bool {
        if viewer == other
            || mode == 1
            || self.dead.contains(&other)
            || !self.positions.contains_key(&other)
        {
            return false;
        }
        let Some(player) = self.services.online.get(&other).filter(|p| p.joined) else {
            return false;
        };
        // IsoPlayer.checkCanSeeClient returns true on a dedicated server (mode 3).
        mode >= 3
            || self.services.groups.share_map_group(
                &canonical(&self.services.online[&viewer].username),
                &canonical(&player.username),
            )
    }

    pub(in crate::game) fn tick_world_map(&mut self, now: u64) {
        if now < self.services.map.next_ms {
            return;
        }
        self.services.map.next_ms = now.saturating_add(1000);
        let players: Vec<_> = self
            .services
            .online
            .iter()
            .filter_map(|(&id, p)| p.joined.then_some(id))
            .collect();
        if players.len() < 2 {
            return;
        }
        let mut refreshed = BTreeSet::new();
        for &viewer in &players {
            let mode = self.map_mode(viewer);
            if mode == 1 {
                continue;
            }
            let mut body = vec![0; 3];
            for &id in &players {
                if self.map_visible(viewer, id, mode) {
                    if refreshed.insert(id) {
                        self.refresh_map_entry(id);
                    }
                    let (x, y, _) = self.positions[&id];
                    put_i16(&mut body, id);
                    put_i16(&mut body, self.services.map.entries[&id].0);
                    put_f32(&mut body, x);
                    put_f32(&mut body, y);
                }
            }
            let count = (body.len() - 3) / 12;
            if count > 0 {
                body[1..3].copy_from_slice(&(count as i16).to_be_bytes());
                self.push(
                    Target::Player(viewer),
                    PacketType::WorldMapPlayerPosition,
                    body,
                );
            }
        }
    }

    pub(crate) fn on_map_request(&mut self, viewer: i16, payload: &[u8]) {
        if !self.services.online.get(&viewer).is_some_and(|p| p.joined)
            || !self.has_capability(viewer, "LoginOnServer")
        {
            return;
        }
        let mut reader = Reader::new(payload);
        let Ok(count) = reader.i16() else { return };
        if count <= 0 || reader.remaining() != count as usize * 2 {
            return;
        }
        let mode = self.map_mode(viewer);
        let mut body = vec![1, 0, 0];
        let mut sent = BTreeSet::new();
        for _ in 0..count {
            let Ok(id) = reader.i16() else { return };
            if !self.map_visible(viewer, id, mode) || !sent.insert(id) {
                continue;
            }
            self.refresh_map_entry(id);
            let (revision, row) = &self.services.map.entries[&id];
            let (x, y, _) = self.positions[&id];
            put_i16(&mut body, id);
            put_i16(&mut body, *revision);
            for field in [row.username.as_str(), &row.first, &row.last, row.access()] {
                put_utf(&mut body, field);
            }
            put_i32(&mut body, row.power);
            put_f32(&mut body, x);
            put_f32(&mut body, y);
            body.extend_from_slice(&row.flags);
        }
        if !sent.is_empty() {
            body[1..3].copy_from_slice(&(sent.len() as i16).to_be_bytes());
            self.push(
                Target::Player(viewer),
                PacketType::WorldMapPlayerPosition,
                body,
            );
        }
    }
}

#[test]
fn disguise_requires_a_full_tag_or_both_halves() {
    assert!(!disguised(["base:isupperdisguise"].into_iter()));
    assert!(!disguised(["base:islowerdisguise"].into_iter()));
    assert!(disguised(
        ["base:isupperdisguise", "base:islowerdisguise"].into_iter()
    ));
    assert!(disguised(["base:isdisguise"].into_iter()));
}
