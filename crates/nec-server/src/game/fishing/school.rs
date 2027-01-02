use super::{spot, At, Game, State, Target};
use nec_proto::services::{put_i32, put_utf};
use nec_proto::PacketType;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap};
use std::path::Path;

const ZONE_RADIUS: i32 = 20;
const ZONE_SIZE: i32 = ZONE_RADIUS * 2;
const REST_MINUTES: i32 = 7_200;
const NOISE_MINUTES: i32 = 180;

#[derive(Clone, Serialize, Deserialize)]
pub(super) struct School {
    x: i32,
    y: i32,
    count: i32,
    pub(super) last_catch: i32,
}

impl School {
    fn contains(&self, x: i32, y: i32) -> bool {
        (self.x..self.x + ZONE_SIZE).contains(&x) && (self.y..self.y + ZONE_SIZE).contains(&y)
    }

    fn count(&self, now: i32) -> i32 {
        if now.saturating_sub(self.last_catch) > REST_MINUTES {
            0
        } else {
            self.count
        }
    }

    fn encode(&self) -> Vec<u8> {
        let mut body = Vec::new();
        put_utf(&mut body, &self.count.to_string());
        put_utf(&mut body, "Fishing");
        for value in [self.x, self.y, 0, ZONE_SIZE, ZONE_SIZE, self.last_catch] {
            put_i32(&mut body, value);
        }
        body
    }
}

pub(super) struct Schools {
    pub(super) disabled: BTreeMap<i64, i32>,
    points: HashMap<(i32, i32), usize>,
    no_fish: Vec<[i32; 4]>,
    abundance: u8,
    last_tick: Option<i32>,
}

impl Default for Schools {
    fn default() -> Self {
        Self {
            disabled: BTreeMap::new(),
            points: HashMap::new(),
            no_fish: Vec::new(),
            abundance: 3,
            last_tick: None,
        }
    }
}

impl Schools {
    pub(super) fn has_zones(&self) -> bool {
        !self.no_fish.is_empty()
    }

    pub(super) fn replace_zones(&mut self, other: &Self) {
        self.no_fish.clone_from(&other.no_fish);
        self.points.clear();
    }

    pub(super) fn load(&mut self, media: &Path) {
        self.no_fish = std::fs::read_to_string(media.join("lua/shared/Fishing/FishingZones.lua"))
            .ok()
            .as_deref()
            .and_then(|lua| {
                lua.split_once("Fishing.NoFishZones = {")
                    .map(|(_, data)| data)
            })
            .map(|data| {
                data.lines()
                    .take_while(|line| line.trim() != "}")
                    .filter_map(|line| {
                        let field = |name: &str| {
                            line.split_once(name)?
                                .1
                                .split_once('=')?
                                .1
                                .split([',', '}'])
                                .next()?
                                .trim()
                                .parse()
                                .ok()
                        };
                        Some([field("x1")?, field("y1")?, field("x2")?, field("y2")?])
                    })
                    .collect()
            })
            .unwrap_or_default();
        if let Ok(lua) = std::fs::read_to_string(media.join("lua/shared/Sandbox/Apocalypse.lua")) {
            self.overlay(&lua);
        }
    }

    fn overlay(&mut self, lua: &str) {
        if let Some(value) = lua.lines().find_map(|line| {
            let (key, value) = line.split_once('=')?;
            (key.trim() == "FishAbundance")
                .then_some(value.trim().trim_end_matches(','))?
                .parse::<u8>()
                .ok()
        }) {
            self.set_abundance(value);
        }
    }

    fn set_abundance(&mut self, value: u8) {
        if (1..=5).contains(&value) {
            self.abundance = value;
        }
    }

    pub(super) fn allowed(&self, x: i32, y: i32) -> bool {
        !self
            .no_fish
            .iter()
            .any(|&[x1, y1, x2, y2]| (x1..=x2).contains(&x) && (y1..=y2).contains(&y))
    }

    fn fish_point(&self, seed: i32, x: i32, y: i32) -> bool {
        self.allowed(x, y) && procedure_random(x, y, seed) > 0.995
    }

    pub(super) fn fish_at(&self, state: &State, at: At, now: i32) -> i32 {
        let mut total = 0;
        for dx in -6_i32..=6 {
            for dy in -6_i32..=6 {
                let point = (at.0 + dx, at.1 + dy);
                let key = spot((point.0, point.1, 0));
                if self.disabled.get(&key).is_some_and(|&until| until >= now) {
                    continue;
                }
                let distance = (dx as f32).hypot(dy as f32);
                if self.fish_point(state.fish_seed, point.0, point.1) {
                    let radius =
                        procedure_random(point.0, point.1, state.fish_seed.wrapping_add(6599))
                            + 2.0;
                    let count =
                        (procedure_random(point.0, point.1, state.fish_seed.wrapping_add(7297))
                            * 40.0
                            * (f32::from(self.abundance) / 5.0)) as i32;
                    let school = self
                        .points
                        .get(&point)
                        .and_then(|&index| state.schools.get(index))
                        .or_else(|| {
                            state
                                .schools
                                .iter()
                                .find(|school| school.contains(point.0, point.1))
                        });
                    let available = count - school.map_or(0, |school| school.count(now));
                    if distance <= radius {
                        total += available;
                    } else if distance <= radius + 1.5 {
                        total = (total as f32 + available as f32 * 0.5) as i32;
                    }
                }
                if let Some(expiry) = state.chum.get(&key).filter(|&&time| time >= now) {
                    let strength = state
                        .chum_full_at
                        .get(&key)
                        .copied()
                        .unwrap_or((*expiry).min(now));
                    let factor = (100 - strength.saturating_sub(now)).clamp(0, 100);
                    if distance <= 3.0 {
                        total += 15 * factor / 100;
                    } else if distance <= 4.5 {
                        total += 7 * factor / 100;
                    }
                }
            }
        }
        total.max(0)
    }

    pub(super) fn catch(state: &mut State, at: At, now: i32) -> usize {
        let index = state
            .schools
            .iter()
            .position(|school| school.contains(at.0, at.1))
            .unwrap_or_else(|| {
                state.schools.push(School {
                    x: at.0 - ZONE_RADIUS,
                    y: at.1 - ZONE_RADIUS,
                    count: 0,
                    last_catch: now,
                });
                state.schools.len() - 1
            });
        let school = &mut state.schools[index];
        school.count = school.count(now).saturating_add(1);
        school.last_catch = now;
        index
    }

    pub(super) fn cache_catch(&mut self, seed: i32, index: usize, at: At) {
        for x in at.0 - ZONE_RADIUS..=at.0 + ZONE_RADIUS {
            for y in at.1 - ZONE_RADIUS..=at.1 + ZONE_RADIUS {
                if self.fish_point(seed, x, y) {
                    self.points.insert((x, y), index);
                }
            }
        }
    }
}

/// Reproduce the reference's signed-long wrapping and signed remainder.
fn procedure_random(x: i32, y: i32, seed: i32) -> f32 {
    let mix = |n| (i64::from(n) << 13) ^ i64::from(n);
    let x = mix(x);
    let y = mix(y);
    let s = mix(seed);
    let t = x
        .wrapping_mul(790169)
        .wrapping_add(x.wrapping_pow(3).wrapping_mul(15731))
        .wrapping_add(y.wrapping_mul(789221))
        .wrapping_add(y.wrapping_pow(3).wrapping_mul(16057))
        .wrapping_add(s.wrapping_mul(788317))
        .wrapping_add(s.wrapping_pow(3).wrapping_mul(15401))
        .wrapping_add(x.wrapping_mul(y).wrapping_mul(209123))
        .wrapping_add(y.wrapping_mul(s).wrapping_mul(209581))
        .wrapping_add(x.wrapping_mul(s).wrapping_mul(208501))
        .wrapping_add(x.wrapping_mul(y).wrapping_mul(s).wrapping_mul(15749))
        .wrapping_add(1376312588);
    ((f64::from((t % 1_073_741_824) as f32 / 536_870_900.0) + 2.0) / 4.0) as f32
}

impl Game {
    pub(crate) fn configure_fishing(&mut self, lua: &str) {
        self.fishing.schools.overlay(lua);
    }

    pub(crate) fn configure_fish_abundance(&mut self, value: u8) {
        self.fishing.schools.set_abundance(value);
    }

    pub(crate) fn send_fishing_schools(&mut self, actor: i16) {
        let bodies: Vec<_> = self
            .fishing
            .state
            .schools
            .iter()
            .map(School::encode)
            .collect();
        for body in bodies {
            self.push(Target::Player(actor), PacketType::RegisterZone, body);
        }
    }

    pub(super) fn publish_fishing_school(&mut self, index: usize) {
        let body = self.fishing.state.schools[index].encode();
        self.push(Target::Near, PacketType::RegisterZone, body);
    }

    pub(crate) fn fish_noise(&mut self, at: At, radius: i32) {
        if at.2 != 0 || !(0..=134).contains(&radius) {
            return;
        }
        let now = self.fishing_minutes();
        let mut added = false;
        for dx in -radius..=radius {
            for dy in -radius..=radius {
                if dx * dx + dy * dy > radius * radius {
                    continue;
                }
                let (x, y) = (at.0 + dx, at.1 + dy);
                let key = spot((x, y, 0));
                let state = &self.fishing.state;
                if self.fishing.schools.fish_point(state.fish_seed, x, y)
                    || state.chum.get(&key).is_some_and(|&expiry| expiry >= now)
                {
                    added |= self
                        .fishing
                        .schools
                        .disabled
                        .insert(key, now.saturating_add(NOISE_MINUTES))
                        .is_none();
                }
            }
        }
        if added {
            self.send_fishing_data(Target::Near);
        }
    }

    pub(super) fn tick_fishing_schools(&mut self) {
        let now = self.fishing_minutes();
        if self.fishing.schools.last_tick == Some(now) {
            return;
        }
        self.fishing.schools.last_tick = Some(now);
        let disabled = &mut self.fishing.schools.disabled;
        let previous = disabled.len();
        disabled.retain(|_, expiry| *expiry >= now);
        let refresh = disabled.len() != previous;
        let mut state = self.fishing.state.clone();
        let count = state.chum.len();
        state.chum.retain(|_, expiry| *expiry >= now);
        state
            .chum_full_at
            .retain(|point, _| state.chum.contains_key(point));
        let expired_chum = count != state.chum.len();
        let reset: Vec<_> = state
            .schools
            .iter_mut()
            .enumerate()
            .filter_map(|(index, school)| {
                if school.count != 0 && school.count(now) == 0 {
                    school.count = 0;
                    school.last_catch = now;
                    Some(index)
                } else {
                    None
                }
            })
            .collect();
        if expired_chum || !reset.is_empty() {
            if let Ok(write) = super::state_write(&state) {
                if self.inventory.store_mut().commit(&[write]).is_ok() {
                    self.fishing.state = state;
                    for index in reset {
                        self.publish_fishing_school(index);
                    }
                }
            }
        }
        if refresh || expired_chum {
            self.send_fishing_data(Target::Near);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use nec_game::{inventory::Inventory, loot::LootTables};
    use nec_persist::MemoryStore;
    use nec_proto::Reader;

    #[test]
    fn stock_calendar_cutoffs_survive_reload_and_publish_once() {
        let mut game = Game::new(Inventory::new(
            Box::new(nec_game::fixtures::FakeMap),
            Box::new(MemoryStore::new()),
            nec_game::fixtures::catalog(),
            LootTables::default(),
            1,
        ));
        game.load_fishing(None, 29).unwrap();
        let now = game.fishing_minutes();
        let at = (10718, 9275, 0);
        let point = spot(at);
        let state = &mut game.fishing.state;
        Schools::catch(state, at, now - 7200);
        state.chum.insert(point, now);
        state.chum_full_at.insert(point, now - 60);
        let write = super::super::state_write(state).unwrap();
        game.inventory.store_mut().commit(&[write]).unwrap();
        game.load_fishing(None, 888).unwrap();
        game.fishing.schools.disabled.insert(point, now);
        game.tick_fishing_schools();
        assert_eq!(game.fishing.state.schools[0].count, 1);
        assert!(game.fishing.state.chum.contains_key(&point));
        assert!(game.fishing.schools.disabled.contains_key(&point));
        assert!(game.outbox.is_empty());
        game.world_age += 1.1 / 60.0;
        assert_eq!(game.fishing_minutes(), now + 1);
        game.tick_fishing_schools();
        game.tick_fishing_schools();
        assert!(game.fishing.schools.disabled.is_empty());
        for kind in [PacketType::RegisterZone, PacketType::FishingData] {
            assert_eq!(game.outbox.iter().filter(|m| m.kind == kind).count(), 1);
        }
        game.load_fishing(None, 888).unwrap();
        let state = &game.fishing.state;
        assert_eq!(state.fish_seed, 29);
        assert_eq!(state.schools[0].count, 0);
        assert_eq!(state.schools[0].last_catch, now + 1);
        assert!(state.chum.is_empty() && state.chum_full_at.is_empty());
    }

    #[test]
    fn adjacent_anglers_share_durable_counts_and_noise_only_disables_points() {
        let media = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
        let mut game = Game::new(Inventory::new(
            Box::new(nec_game::fixtures::FakeMap),
            Box::new(MemoryStore::new()),
            nec_game::fixtures::catalog(),
            LootTables::default(),
            1,
        ));
        game.load_fishing(Some(&media), 29).unwrap();
        assert_eq!(procedure_random(-13, 201, 36_745), 0.2968713);
        let point = (10_718, 9_275, 0);
        let neighbour = (point.0 + 1, point.1, 0);
        let schools = &mut game.fishing.schools;
        let state = &mut game.fishing.state;
        assert!(schools.fish_point(state.fish_seed, point.0, point.1));
        assert_eq!(schools.no_fish.len(), 14);
        for &[x1, y1, x2, y2] in &schools.no_fish {
            assert!(!schools.allowed(x1, y1) && !schools.allowed(x2, y2));
        }
        let time = 1_000;
        assert_eq!(schools.fish_at(state, point, time), 5);
        assert_eq!(schools.fish_at(state, neighbour, time), 5);
        let school = Schools::catch(state, point, time);
        schools.cache_catch(state.fish_seed, school, point);
        assert_eq!(schools.fish_at(state, neighbour, time), 4);
        let next = Schools::catch(state, neighbour, time);
        assert_eq!(school, next);
        assert_eq!(state.schools.len(), 1);
        assert_eq!(schools.fish_at(state, point, time), 3);
        let saved: State = serde_json::from_slice(&serde_json::to_vec(state).unwrap()).unwrap();
        let mut restored = Schools::default();
        restored.load(&media);
        assert_eq!(restored.fish_at(&saved, point, time), 3);
        assert_eq!(restored.fish_at(&saved, point, time + REST_MINUTES + 1), 5);
        let noise_minute = game.fishing_minutes();
        let key = spot(point);
        game.fish_noise(point, 1);
        assert_eq!(
            game.fishing.schools.disabled.get(&key),
            Some(&(noise_minute + NOISE_MINUTES))
        );
        assert_eq!(game.fishing.state.schools[0].count, 2);
        assert_eq!(
            game.fishing
                .schools
                .fish_at(&game.fishing.state, point, noise_minute),
            0
        );
        let payload = game.outbox.last().unwrap();
        assert_eq!(payload.kind, PacketType::FishingData);
        let mut reader = Reader::new(&payload.payload);
        assert_eq!(reader.i32().unwrap(), 29);
        assert_eq!(reader.i32().unwrap(), 0);
        assert_eq!(reader.i32().unwrap(), 1);
        assert_eq!(reader.i64().unwrap(), key);
        assert_eq!(reader.i32().unwrap(), 0);
        reader.finish().unwrap();
    }
}
