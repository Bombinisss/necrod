//! Build 42.23 WorldMapVisitedServer. One map per connection account, shared
//! by its local slots. Keep only touched rows, never a 4 MB buffer per login.
use super::{Accounts, Game, Key, StoreWrite, ACCOUNTS_KEY};
use flate2::{write::ZlibEncoder, Compression};
use nec_proto::table::Command;
use std::collections::BTreeMap;
use std::io::{self, Write};

// Vanilla meta grid spans cells -250..=250, eight 32-square units per cell.
const SIDE: usize = 501 * 8;
const STRIDE: usize = SIDE / 4;
const SIZE: usize = SIDE * STRIDE;

#[derive(Default)]
pub(super) struct Grid {
    rows: BTreeMap<u16, Box<[u8; STRIDE]>>,
    dirty: bool,
    detached: bool,
}

fn key(user: &str) -> String {
    format!("visited:v1:{user}")
}

pub(super) fn delete(user: &str) -> StoreWrite {
    StoreWrite::delete(Key::Meta(key(user)))
}

// coordToUnit in this build checks the remainder *after* division.
fn units(lo: i32, hi: i32) -> Option<std::ops::RangeInclusive<usize>> {
    let normalize = |v: i32| v.saturating_add(250 * 256).clamp(0, SIDE as i32 * 32 - 1);
    let (lo, hi) = (normalize(lo), normalize(hi));
    if lo >= hi {
        return None;
    }
    let end = hi / 32;
    let end = end - i32::from(end % 32 == 0);
    (lo / 32 <= end).then(|| (lo / 32) as usize..=end as usize)
}

impl Grid {
    fn mark(&mut self, bounds: [i32; 4], flags: u8) {
        let [x1, y1, x2, y2] = bounds;
        let (Some(xs), Some(ys)) = (units(x1, x2), units(y1, y2)) else {
            return;
        };
        let first = xs.start() / 4;
        let last = xs.end() / 4;
        let left = u8::MAX << (xs.start() % 4 * 2);
        let right = u8::MAX >> ((3 - xs.end() % 4) * 2);
        for y in ys {
            let row = self
                .rows
                .entry(y as u16)
                .or_insert_with(|| Box::new([0; STRIDE]));
            for col in first..=last {
                let mut bits = flags * 0x55;
                if col == first {
                    bits &= left;
                }
                if col == last {
                    bits &= right;
                }
                self.dirty |= row[col] & bits != bits;
                row[col] |= bits;
            }
        }
    }

    fn body(&self) -> io::Result<Vec<u8>> {
        if self.rows.is_empty() {
            return Ok(nec_proto::world_data::player_visited());
        }
        let mut bytes = vec![0; SIZE];
        for (&y, row) in &self.rows {
            let start = usize::from(y) * STRIDE;
            bytes[start..start + STRIDE].copy_from_slice(row.as_slice());
        }
        let mut encoder = ZlibEncoder::new(vec![0; 8], Compression::fast());
        encoder.write_all(&bytes)?;
        let mut body = encoder.finish()?;
        let length = body.len() - 8;
        body[..4].copy_from_slice(&(SIZE as u32).to_be_bytes());
        body[4..8].copy_from_slice(&(length as u32).to_be_bytes());
        Ok(body)
    }

    // Store only nonempty spans. Never replace an unreadable save with zeros.
    fn write(&self, user: &str) -> StoreWrite {
        if self.rows.is_empty() {
            return delete(user);
        }
        let mut data = Vec::new();
        for (&y, row) in &self.rows {
            let start = row.iter().position(|&b| b != 0).unwrap();
            let end = row.iter().rposition(|&b| b != 0).unwrap() + 1;
            for v in [y, start as u16, end as u16] {
                data.extend(v.to_be_bytes());
            }
            data.extend(&row[start..end]);
        }
        StoreWrite::put(Key::Meta(key(user)), data)
    }

    fn restore(mut data: &[u8]) -> io::Result<Self> {
        let invalid = || io::Error::new(io::ErrorKind::InvalidData, "invalid explored map row");
        let mut grid = Self::default();
        while !data.is_empty() {
            let (header, rest) = data.split_at_checked(6).ok_or_else(invalid)?;
            let read = |i: usize| u16::from_be_bytes([header[i], header[i + 1]]);
            let (y, start, end) = (read(0), usize::from(read(2)), usize::from(read(4)));
            if usize::from(y) >= SIDE || start >= end || end > STRIDE || grid.rows.contains_key(&y)
            {
                return Err(invalid());
            }
            let (span, rest) = rest.split_at_checked(end - start).ok_or_else(invalid)?;
            if span[0] == 0 || span[span.len() - 1] == 0 {
                return Err(invalid());
            }
            let mut row = Box::new([0; STRIDE]);
            row[start..end].copy_from_slice(span);
            grid.rows.insert(y, row);
            data = rest;
        }
        Ok(grid)
    }
}

impl Game {
    pub(crate) fn player_visited(&mut self, owner: i16) -> io::Result<Option<Vec<u8>>> {
        let Some(player) = self.services.online.get(&owner) else {
            return Ok(None);
        };
        if !self
            .services
            .accounts
            .users
            .contains_key(&super::canonical(&player.username))
        {
            // A whitelist removal leaves the existing session connected. A
            // late request must still complete without reviving the deleted map.
            return Ok(Some(nec_proto::world_data::player_visited()));
        }
        let entry = self.services.visited.entry(player.username.clone());
        let grid = match entry {
            std::collections::btree_map::Entry::Occupied(e) => e.into_mut(),
            std::collections::btree_map::Entry::Vacant(e) => {
                let bytes = self.inventory.store_mut().try_meta(&key(e.key()))?;
                e.insert(Grid::restore(bytes.as_deref().unwrap_or_default())?)
            }
        };
        grid.detached = false;
        grid.body().map(Some)
    }

    pub(in crate::game) fn update_visited(&mut self) {
        if self.services.visited.is_empty() {
            return;
        }
        for (&id, &(x, y, _)) in &self.positions {
            if self.dead.contains(&id) || self.bodies.get(&id).is_some_and(|b| b.condition.asleep) {
                continue;
            }
            let Some(user) = self.services.online.get(&self.connection_owner(id)) else {
                continue;
            };
            if let Some(grid) = self.services.visited.get_mut(&user.username) {
                let (x, y) = (x as i32, y as i32);
                grid.mark(
                    [
                        x.saturating_sub(25),
                        y.saturating_sub(25),
                        x.saturating_add(25),
                        y.saturating_add(25),
                    ],
                    3,
                );
            }
        }
    }

    pub(in crate::game) fn on_visited_command(&mut self, id: i16, cmd: &Command) {
        let Some(user) = self.services.online.get(&self.connection_owner(id)) else {
            return;
        };
        let Some(grid) = self.services.visited.get_mut(&user.username) else {
            return;
        };
        match cmd.verb.as_str() {
            "forget" => {
                grid.dirty |= !grid.rows.is_empty();
                grid.rows.clear();
            }
            "setKnownInSquares" => {
                if let [Some(a), Some(b), Some(c), Some(d)] =
                    ["x1", "y1", "x2", "y2"].map(|k| cmd.integer(k))
                {
                    grid.mark([a, b, c, d], 2);
                }
            }
            _ => {}
        }
    }

    pub(super) fn stage_visited(&self, writes: &mut Vec<StoreWrite>) {
        for (name, grid) in &self.services.visited {
            if grid.dirty {
                writes.push(grid.write(name));
            }
        }
    }

    pub(super) fn visited_saved(&mut self) {
        self.services.visited.retain(|_, grid| {
            grid.dirty = false;
            !grid.detached
        });
    }

    pub(super) fn unload_visited(&mut self, id: i16) {
        let Some(user) = self.services.online.get(&id) else {
            return;
        };
        let name = &user.username;
        let Some(grid) = self.services.visited.get_mut(name) else {
            return;
        };
        if grid.dirty {
            if let Err(error) = self.inventory.store_mut().commit(&[grid.write(name)]) {
                eprintln!("world map: retaining dirty exploration until next save: {error}");
                grid.detached = true;
                return;
            }
        }
        self.services.visited.remove(name);
    }

    pub(super) fn commit_account_removal(&mut self, next: Accounts, name: &str) -> io::Result<()> {
        next.validate()?;
        let data = serde_json::to_vec(&next).map_err(io::Error::other)?;
        self.inventory.store_mut().commit(&[
            StoreWrite::put(Key::Meta(ACCOUNTS_KEY.to_owned()), data),
            delete(name),
        ])?;
        self.services.visited.remove(name);
        self.services.accounts = next;
        self.services.motion_ranks.take();
        Ok(())
    }
}
