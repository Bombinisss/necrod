//! Native SyncZone designations used by livestock. Edges connect, corners do not.
use super::{At, Game, Key, PacketType, StoreWrite, Target};
use nec_proto::Reader;
use std::collections::{HashMap, HashSet};
pub(super) const PREFIX: &str = "m8:animal-zone:";

#[derive(Clone, Debug)]
pub(super) struct Pen {
    from: At,
    end: (i32, i32),
    pub(super) data: Vec<u8>,
}
impl Pen {
    pub(super) fn parse(data: &[u8]) -> Option<(u64, Option<Self>)> {
        let mut r = Reader::new(data);
        if r.u8().ok()? != 1 {
            return None;
        }
        let add = r.u8().ok()?;
        let id = r.f64().ok()?;
        if !id.is_finite() {
            return None;
        }
        if add == 0 {
            r.finish().ok()?;
            return Some((id.to_bits(), None));
        }
        let (x, y, z, h, w) = (
            r.i32().ok()?,
            r.i32().ok()?,
            r.i32().ok()?,
            r.i32().ok()?,
            r.i32().ok()?,
        );
        if add != 1 || r.utf().ok()? != "AnimalZone" || r.utf().ok()?.len() > 512 {
            return None;
        }
        r.i32().ok()?;
        r.finish().ok()?;
        // DesignationZone.load clamps height and width independently.
        // SyncZonePacket.write serializes the loaded zone, including on rejoin.
        let (h, w) = (h.clamp(0, 200), w.clamp(0, 200));
        let mut data = data.to_vec();
        data[22..26].copy_from_slice(&h.to_be_bytes());
        data[26..30].copy_from_slice(&w.to_be_bytes());
        Some((
            id.to_bits(),
            Some(Self {
                from: (x, y, z),
                end: (x.checked_add(w)?, y.checked_add(h)?),
                data,
            }),
        ))
    }
    fn contains(&self, (x, y, z): At) -> bool {
        self.from.2 == z
            && (self.from.0..self.end.0).contains(&x)
            && (self.from.1..self.end.1).contains(&y)
    }
    pub(super) fn seen_neighbor(&self, from: At, w: i32, h: i32) -> Option<String> {
        let other = Self { from, end: (from.0+w, from.1+h), data: Vec::new() };
        if !other.adjacent(self) {return None}
        let mut r = nec_proto::Reader::new(&self.data);
        r.take(30).ok()?;
        r.utf().ok()?;
        let name = r.utf().ok()?.to_owned();
        (r.i32().ok()? > 0).then_some(name)
    }
    fn adjacent(&self, b: &Self) -> bool {
        if !self.contains(self.from) || !b.contains(b.from) {
            return false;
        }
        // DesignationZoneAnimal.getAllDZones probes the ring immediately
        // outside this pen. A polygon's bounding box can enclose that ring.
        let crosses = |lo, hi, start, end| {
            (start < lo && lo <= end) || (start <= hi && hi < end)
        };
        self.from.2 == b.from.2
            && (crosses(self.from.0, self.end.0, b.from.0, b.end.0)
                && self.from.1 < b.end.1
                && b.from.1 < self.end.1
                || crosses(self.from.1, self.end.1, b.from.1, b.end.1)
                    && self.from.0 < b.end.0
                    && b.from.0 < self.end.0)
    }
}
fn component(pens: &HashMap<u64, Pen>, root: u64) -> HashSet<u64> {
    let mut seen = HashSet::from([root]);
    let mut todo = vec![root];
    while let Some(id) = todo.pop() {
        for (&other, pen) in pens {
            if !seen.contains(&other) && pens[&id].adjacent(pen) {
                seen.insert(other);
                todo.push(other);
            }
        }
    }
    seen
}

pub(super) fn area(pens: &HashMap<u64, Pen>, at: At) -> Option<u64> {
    let (&id, _) = pens.iter().find(|(_, p)| p.contains(at))?;
    Some(component(pens, id).into_iter().map(|key| {
        let p = &pens[&key];
        (p.end.0 - p.from.0) as u64 * (p.end.1 - p.from.1) as u64
    }).sum())
}

pub(super) fn connected(pens: &HashMap<u64, Pen>, a: At, b: At) -> bool {
    pens.iter().any(|(&id, p)| p.contains(a)
        && component(pens, id).iter().any(|k| pens[k].contains(b)))
}
// DesignationZone stores integer hours since the 07:00 world epoch.
pub(super) fn next_midnight(age: f64) -> u64 {
    let hour = age.floor() as u64;
    hour.saturating_add(24 - (hour % 24 + 7) % 24)
}

impl Game {
    // IsoAnimal picks a connected zone uniformly, then an interior
    // square. isFree(false) ignores characters. A pen with no usable
    // interior falls back to the animal's square in checkPoop.
    pub(super) fn pen_dung_square(&self, at: At, rng: &mut super::Rng) -> Option<At> {
        let pens = &self.animals.pens;
        let (&root, _) = pens.iter().find(|(_, pen)| pen.contains(at))?;
        let mut group: Vec<_> = component(pens, root).into_iter().collect();
        group.sort_unstable();
        group.retain(|id| {
            let pen = &pens[id];
            pen.end.0 - pen.from.0 > 2 && pen.end.1 - pen.from.1 > 2
        });
        if group.is_empty() { return None; }
        for _ in 0..1000 {
            let pen = &pens[&group[rng.below(group.len() as u32) as usize]];
            let (x, y, z) = pen.from;
            let x = x + 1 + rng.below((pen.end.0 - x - 2) as u32) as i32;
            let y = y + 1 + rng.below((pen.end.1 - y - 2) as u32) as i32;
            if self.supports_ground_newborn((x, y, z)) {
                return Some((x, y, z));
            }
        }
        None
    }

    // DesignationZoneAnimal counts floor items across the entire connected pen.
    pub(super) fn pen_accepts_dung(&self, at: At) -> bool {
        let pens = &self.animals.pens;
        let Some((&root, _)) = pens.iter().find(|(_, pen)| pen.contains(at)) else {
            return false;
        };
        let group = component(pens, root);
        let mut tiles = 0u64;
        let mut chunks = HashSet::new();
        for id in &group {
            let pen = &pens[id];
            tiles += (pen.end.0 - pen.from.0) as u64 * (pen.end.1 - pen.from.1) as u64;
            for x in pen.from.0.div_euclid(8)..=(pen.end.0 - 1).div_euclid(8) {
                for y in pen.from.1.div_euclid(8)..=(pen.end.1 - 1).div_euclid(8) {
                    chunks.insert((x, y));
                }
            }
        }
        let mut count = 0u64;
        for (x, y) in chunks {
            for ((dx, dy, z), items) in self.inventory.floor_items_in_chunk(x, y) {
                let pos = (x * 8 + i32::from(dx), y * 8 + i32::from(dy), z);
                if group.iter().any(|id| pens[id].contains(pos)) {
                    count += items.iter().filter(|item| {
                        self.inventory.catalog().info(item.record.registry_id())
                            .is_some_and(|info| info.script.food.is_dung)
                    }).count() as u64;
                    if count > tiles / 2 {
                        return false;
                    }
                }
            }
        }
        true
    }

    pub(super) fn night_hutch(&self, at: At, species: &super::Species) -> Option<At> {
        if !self.hutch_roosting(species) {
            return None;
        }
        self.connected_hutch(at, species, false)
    }

    pub(super) fn connected_hutch(&self, at: At, species: &super::Species, allow_closed: bool) -> Option<At> {
        if self.animals.pens.is_empty()
            || !matches!(species.kind.as_str(), "hen" | "cockerel" | "chick" | "turkeyhen" | "gobblers" | "turkeypoult")
        {
            return None;
        }
        let (&id, _) = self.animals.pens.iter().find(|(_, p)| p.contains(at))?;
        let group = component(&self.animals.pens, id);
        self.hutch_sites().filter(|&host| {
            group.iter().any(|k| self.animals.pens[k].contains(host))
                && (allow_closed || self.hutch_door_open(host))
                && self.hutch_supports_species(host, &species.kind)
                && self.free_hutch_slots(host).next().is_some()
        }).min_by_key(|&(x, y, z)| (at.0.abs_diff(x) + at.1.abs_diff(y + 1), x, y, z))
    }

    // DebugAddEnclosure.run uses the server-side player's current square.
    // Advertise the zone only after the entire structure has been accepted.
    pub(in crate::game) fn debug_enclosure(&mut self, actor: i16) -> Option<()> {
        use rand_core::{OsRng, RngCore};
        if self.dead.contains(&actor) || !self.has_capability(actor, "UseDebugContextMenu") {
            return None;
        }
        let &(px, py, pz) = self.positions.get(&actor)?;
        if !px.is_finite() || !py.is_finite() || !pz.is_finite() || pz.floor() != 0. {
            return None;
        }
        let (x, y) = (px.floor() as i32, py.floor() as i32);
        x.checked_sub(10)?;
        y.checked_sub(10)?;
        x.checked_add(10)?;
        y.checked_add(10)?;
        if self.animals.pens.values().any(|pen| {
            pen.from.2 == 0
                && pen.from.0 < x + 10
                && pen.end.0 > x - 10
                && pen.from.1 < y + 10
                && pen.end.1 > y - 10
        }) {
            return None;
        }
        let id = (0..32)
            .map(|_| f64::from(100_000 + OsRng.next_u32() % 9_999_999))
            .find(|id| !self.animals.pens.contains_key(&id.to_bits()))?;
        let mut data = vec![1, 1];
        data.extend(id.to_be_bytes());
        for n in [x - 10, y - 10, 0, 20, 20] {
            data.extend(n.to_be_bytes());
        }
        nec_proto::services::put_utf(&mut data, "AnimalZone");
        nec_proto::services::put_utf(&mut data, "NewZone");
        data.extend(0_i32.to_be_bytes());
        let (key, pen) = Pen::parse(&data)?;
        let pen = pen?;
        let write = StoreWrite::put(Key::Meta(format!("{PREFIX}{key}")), data.clone());
        self.build_debug_enclosure(actor, x, y, write)?;
        self.animals.pens.insert(key, pen);
        self.push(Target::Near, PacketType::SyncZone, data);
        Some(())
    }

    pub(super) fn load_pens(&mut self) -> std::io::Result<()> {
        for (_, bytes) in self.inventory.store().meta_entries(PREFIX)? {
            if let Some((id, Some(p))) = Pen::parse(&bytes) {
                self.animals.pens.insert(id, p);
            }
        }
        Ok(())
    }
    pub(super) fn send_pens(&mut self, actor: i16) {
        for data in self
            .animals
            .pens
            .values()
            .map(|p| p.data.clone())
            .collect::<Vec<_>>()
        {
            self.push(Target::Player(actor), PacketType::SyncZone, data);
        }
    }
    pub(super) fn sync_pen(&mut self, actor: i16, bytes: &[u8]) {
        let Some((id, pen)) = Pen::parse(bytes) else {
            return;
        };
        let key = Key::Meta(format!("{PREFIX}{id}"));
        let Some(p) = pen.as_ref().or_else(|| self.animals.pens.get(&id)) else {
            return;
        };
        let (x, y, z) = p.from;
        let Some(&(px, py, pz)) = self.positions.get(&actor) else { return };
        if pz.floor() as i32 != z
            || (px - x as f32).abs() > 128.
            || (py - y as f32).abs() > 128.
            || !self.house_interaction_allowed(actor, x, y)
        {
            return;
        }
        if let Some(old) = self.animals.pens.get(&id) {
            if old.from != p.from {
                return;
            }
        }
        // SyncZone sends one id for the entire connected enclosure.
        let mut removed = HashSet::new();
        let writes = if let Some(zone) = &pen {
            vec![StoreWrite::put(key, zone.data.clone())]
        } else {
            removed = component(&self.animals.pens, id);
            for k in &removed {
                let (x, y, _) = self.animals.pens[k].from;
                if !self.house_interaction_allowed(actor, x, y) {
                    return;
                }
            }
            removed.iter().map(|k| StoreWrite::delete(Key::Meta(format!("{PREFIX}{k}")))).collect()
        };
        if self.inventory.apply_item_edits(&[], writes).is_err() {
            return;
        }
        let relay = if let Some(p) = pen {
            let relay = p.data.clone();
            self.animals.pens.insert(id, p);
            relay
        } else {
            self.animals.pens.retain(|k, _| !removed.contains(k));
            bytes.to_vec()
        };
        for peer in self.positions.keys().copied().collect::<Vec<_>>() {
            if peer != actor {
                self.push(Target::Player(peer), PacketType::SyncZone, relay.clone());
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::game::animals::tests::with_hen;
    #[test]
    fn debug_enclosure_is_one_authorized_and_recoverable_edit() {
        use nec_game::fixtures::store_with_failure_injection;
        use nec_persist::SqliteStore;
        use std::path::Path;
        let assets = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
        let db = std::env::temp_dir().join(format!(
            "necrod-enclosure-{}-{}.db",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let open = || {
            let data = nec_game::GameData::load(&assets, "Muldraugh, KY").unwrap();
            let (store, fail) =
                store_with_failure_injection(Box::new(SqliteStore::open(&db).unwrap()));
            let mut game = Game::new(data.inventory(store, 42));
            game.set_world(data.world.clone());
            game.load_topology(Some(&assets)).unwrap();
            game.setup_m7_options("", None, None).unwrap();
            game.load_services().unwrap();
            game.load_pens().unwrap();
            let login = nec_proto::Login {
                username: "brushuser".into(),
                password: crate::game::services::FIXTURE_VERIFIER.into(),
                client_version: "42.23.0".into(),
                auth_type: 1,
            };
            game.login_account(0, std::net::Ipv4Addr::LOCALHOST.into(), &login)
                .unwrap();
            game.prepare_character(0, "brushuser", 0, &[], &[], &[])
                .unwrap();
            game.mark_services_joined(0);
            game.slots.insert(0, 0);
            game.positions.insert(0, (10599.5, 9494.5, 0.0));
            (game, fail)
        };
        let (mut game, fail) = open();
        let corner = (10589, 9484, 0);
        let roof = (10590, 9485, 1);
        let check = |game: &Game| {
            assert_eq!(game.animals.pens.len(), 1);
            let pen = game.animals.pens.values().next().unwrap();
            assert_eq!((pen.from, pen.end), (corner, (10609, 9504)));
            assert_eq!(game.object_rows(corner).len(), 2);
            assert!(game
                .animal_topology_obstacle(corner, (10589, 9483, 0))
                .is_some());
            assert!(game
                .animal_topology_obstacle(corner, (10588, 9484, 0))
                .is_some());
            // The deck is a terrain floor. Check weather exposure through
            // the effective map, not the extra dynamic-object overlay.
            assert!(game.thermal_enclosure([10590, 9485, 0]).roof);
            assert!(!game.thermal_enclosure([10596, 9485, 0]).roof);
            assert!(game.site(roof).is_some_and(|s| !s.sprites.is_empty()));
        };
        game.outbox.clear();
        assert!(game.debug_enclosure(0).is_none());
        game.console_command("setrole brushuser admin");
        game.outbox.clear();
        fail();
        assert!(game.debug_enclosure(0).is_none());
        assert!(game.outbox.is_empty());
        assert!(game.animals.pens.is_empty());
        assert!(game.object_rows(corner).is_empty());
        assert!(!game.thermal_enclosure([10590, 9485, 0]).roof);
        game.debug_enclosure(0).unwrap();
        check(&game);
        let adds: Vec<_> = game
            .outbox
            .iter()
            .filter(|p| p.kind == PacketType::AddItemToMap)
            .collect();
        assert_eq!(adds.len(), 120);
        assert_eq!(adds.iter().filter(|p| p.payload.len() == 584).count(), 80);
        assert_eq!(
            game.outbox
                .iter()
                .filter(|p| p.kind == PacketType::SyncZone)
                .count(),
            1
        );
        game.outbox.clear();
        assert!(game.debug_enclosure(0).is_none());
        assert!(game.outbox.is_empty());
        let id = *game.animals.pens.keys().next().unwrap();
        drop(game);
        let restored = open().0;
        check(&restored);
        assert!(restored.animals.pens.contains_key(&id));
        drop(restored);
        std::fs::remove_file(db).unwrap();
    }
    fn pen(id: f64, x: i32, y: i32) -> Vec<u8> {
        let mut data = vec![1, 1];
        data.extend(id.to_be_bytes());
        for n in [x, y, 0, 4, 4] {
            data.extend(n.to_be_bytes());
        }
        data.extend(b"\x00\x0aAnimalZone\x00\x04Test\0\0\0\0");
        data
    }
    #[test]
    fn pen_predators_replay_whole_hours_once_on_return_and_leave_a_ground_carcass() {
        use super::super::{tests::with_hen, Place, Record};
        let mut game = with_hen();
        let hen = game.animals.species["hen"].clone();
        let mut bird = game.animals.records[&1].clone();
        bird.updated = 7.5;
        assert_eq!(game.predator_hours(&mut bird, &hen, false, 8.), 0);
        assert!(bird.pen_left_hour.is_none());
        let (key, zone) = Pen::parse(&pen(1., 9, 9)).unwrap();
        game.animals.pens.insert(key, zone.unwrap());
        assert_eq!(game.predator_hours(&mut bird, &hen, false, 8.), 0);
        bird.updated = 20.;
        assert_eq!(game.predator_hours(&mut bird, &hen, false, 30.), 0);
        let mut loaded: Record = serde_json::from_slice(&serde_json::to_vec(&bird).unwrap()).unwrap();
        assert_eq!(game.predator_hours(&mut loaded, &hen, true, 55.25), 48);
        assert_eq!(game.predator_hours(&mut loaded, &hen, true, 56.), 0);
        game.animals.rules.meta_predator = true;
        game.zombie_seed = (0..1000).find(|&seed| {
            game.zombie_seed = seed;
            game.predator_strikes(&loaded, &hen, 55.25, 48)
        }).unwrap();
        game.world_age = 55.25;
        game.commit_animal(1, bird, &[], vec![]).unwrap();
        game.animals.known.entry(1).or_default().insert(1);
        game.advance_herd(super::super::AnimalPass {
            now: 1000, age: game.world_age, speed: game.animal_speed(), attempted: Default::default(),
            remaining: vec![(1, game.animals.records[&1].clone())].into_iter(),
            released: Default::default(), encounters: vec![], nursing: vec![],
        });
        assert_eq!(game.animals.records[&1].place, Place::Dead);
        assert_eq!(game.inventory.corpses_on(10, 10, 0), 1);
        assert_eq!(game.floor_blood_splats(1, 1).len(), 20);
    }

    #[test]
    fn rabbit_dung_uses_daily_rolls_size_and_connected_pen_density() {
        use super::super::{Record, Place, populate_species};
        let media = nec_game::find_media_dir().unwrap();
        let data = nec_game::GameData::load(&media, "Muldraugh, KY").unwrap();
        let mut game = Game::new(data.inventory(Box::new(nec_persist::MemoryStore::new()), 29));
        game.set_world(data.world.clone());
        let species = populate_species(&media);
        let at = (10628, 9465, 0);
        let mut rabbit = Record::newborn(1, "rabdoe".into(), at, -3600.);
        let doe = &species["rabdoe"];
        assert_eq!(doe.dung_chance, 50.);
        let attempt = |game: &mut Game, animal: &Record, rolls| {
            game.prepare_animal_dung(animal, &species[&animal.kind], rolls, None, &mut Vec::new())
        };
        assert!(attempt(&mut game, &rabbit, [0, 0]).is_none());
        for x in [10628, 10629] {
            game.animals.pens.insert(x as u64, Pen {
                from: (x, 9465, 0), end: (x + 1, 9466), data: Vec::new(),
            });
        }
        rabbit.spawn = "m8:migration:rabbit:test".into();
        assert!(attempt(&mut game, &rabbit, [0, 0]).is_none());
        rabbit.domesticated = true;
        rabbit.place = Place::Hutch(at);
        assert!(attempt(&mut game, &rabbit, [0, 0]).is_none());
        rabbit.place = Place::Ground;
        for rolls in [[61, 0], [0, 51]] {
            assert!(attempt(&mut game, &rabbit, rolls).is_none());
        }
        let floor = super::super::ContainerId::Floor {
            x: 10629, y: 9465, z: 0, squares: Vec::new(),
        };
        for (kind, expected) in [("rabdoe", 0.08333333), ("rabkitten", 0.025)] {
            rabbit.kind = kind.into();
            let (_, _, item) = attempt(&mut game, &rabbit, [60, 50]).unwrap();
            assert!((item.base_fields().unwrap().weight.unwrap() - expected).abs() < 1e-6);
            game.inventory.insert_item(&floor, item).unwrap();
        }
        assert!(!game.pen_accepts_dung(at));
    }

    #[test]
    fn pen_midnights_place_rabbit_dung_inside_the_pen_once_across_restarts() {
        use super::super::{Record, Rng, populate_species};
        use nec_proto::inventory::ContainerId;
        let media = nec_game::find_media_dir().unwrap();
        let data = nec_game::GameData::load(&media, "Muldraugh, KY").unwrap();
        let path = std::env::temp_dir().join(format!(
            "necrod-pen-midnight-{}-{}.db", std::process::id(),
            std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()
        ));
        let origin = (10628, 9465, 0);
        let inside = (10629, 9466, 0);
        let key = Key::Meta(format!("{}1", super::super::PREFIX));
        let seed = (0..10000_u64).find(|seed| [17_f64, 41.].iter().all(|hour| {
            let mut rng = Rng::new(*seed ^ hour.to_bits() ^ 1);
            rng.below(100) <= 60 && rng.below(100) <= 50
        })).unwrap();
        let open = || {
            let store = Box::new(nec_persist::SqliteStore::open(&path).unwrap());
            let mut game = Game::new(data.inventory(store, 29));
            game.set_world(data.world.clone());
            game.zombie_seed = seed;
            game.animals.species = populate_species(&media);
            game.animals.pens.insert(1, Pen {
                from: origin, end: (10631, 9468), data: Vec::new(),
            });
            let rabbit = game.inventory.store().get(&key).map(|saved| {
                serde_json::from_slice::<Record>(&saved).unwrap()
            }).unwrap_or_else(|| {
                let mut animal = Record::newborn(1, "rabdoe".into(), origin, -3600.);
                animal.updated = 16.9;
                animal.next_dung = 40.;
                animal
            });
            game.animals.records.insert(1, rabbit);
            game
        };
        let floor = |(x, y, z): At| ContainerId::Floor { x, y, z: z as i8, squares: vec![] };
        assert_eq!(next_midnight(16.99), 17);
        assert_eq!(next_midnight(17.), 41);
        {
            let mut game = open();
            assert!(game.supports_ground_newborn(inside));
            let mut short = game.animals.records[&1].clone();
            short.pen_midnight = Some(17);
            short.next_dung = 16.;
            let doe = game.animals.species["rabdoe"].clone();
            assert!(game.due_animal_dung(&mut short, &doe, 16.99, &mut Vec::new()).is_none());
            assert_eq!(short.pen_midnight, None);
            assert!(short.next_dung > 16.99);
            game.world_age = 17.5;
            game.tick_animals(1);
            assert_eq!(game.animals.records[&1].pen_midnight, Some(17));
            assert!(game.inventory.items_in(&floor(inside)).unwrap().is_empty());
        }
        for (now, count, pending) in [(41.1, 1, Some(41)), (41.2, 2, None), (41.3, 2, None)] {
            let mut game = open();
            game.animals.known.entry(7).or_default().insert(1);
            game.world_age = now;
            game.tick_animals(1);
            assert_eq!(game.animals.records[&1].pen_midnight, pending);
            assert!(game.inventory.items_in(&floor(origin)).unwrap().is_empty());
            let items = game.inventory.items_in(&floor(inside)).unwrap();
            assert_eq!(items.len(), count);
            assert!(items.iter().all(|item| game.inventory.catalog()
                .info(item.registry_id()).unwrap().script.food.is_dung));
        }
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn stock_designation_bounds_are_used_for_storage_relay_and_sqlite_reopen() {
        use nec_game::{inventory::Inventory, loot::LootTables};
        let path = std::env::temp_dir().join(format!(
            "necrod-pen-{}-{}.db",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()
        ));
        let open = || Game::new(Inventory::new(
            Box::new(nec_game::fixtures::FakeMap),
            Box::new(nec_persist::SqliteStore::open(&path).unwrap()),
            nec_game::fixtures::catalog(),
            LootTables::default(),
            1,
        ));
        let sized = |h: i32, w: i32| {
            let mut data = pen(1., 9, 9);
            data[22..26].copy_from_slice(&h.to_be_bytes());
            data[26..30].copy_from_slice(&w.to_be_bytes());
            data
        };
        let key = Key::Meta(format!("{PREFIX}{}", 1_f64.to_bits()));
        {
            let mut game = open();
            game.positions.insert(1, (10., 10., 0.));
            game.positions.insert(2, (12., 10., 0.));
            for (h, w, expected) in [
                (201, 4, sized(200, 4)),
                (-1, 200, sized(0, 200)),
                (4, i32::MAX, sized(4, 200)),
            ] {
                game.outbox.clear();
                game.sync_pen(1, &sized(h, w));
                assert_eq!(game.outbox.len(), 1);
                assert_eq!(game.outbox[0].target, Target::Player(2));
                assert_eq!(game.outbox[0].payload, expected);
                assert_eq!(game.inventory.store().get(&key), Some(expected));
                if h < 0 { assert_eq!(area(&game.animals.pens, (9, 9, 0)), None); }
            }
            // An older save may still contain the original oversized dimensions.
            game.inventory.store_mut().commit(&[StoreWrite::put(key, sized(4, 512))]).unwrap();
        }
        {
            let mut game = open();
            game.load_pens().unwrap();
            assert_eq!(area(&game.animals.pens, (208, 12, 0)), Some(800));
            assert_eq!(area(&game.animals.pens, (209, 12, 0)), None);
            game.send_pens(2);
            assert_eq!(game.outbox.last().unwrap().payload, sized(4, 200));
        }
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn pen_round_trip_connected_edges_and_removal() {
        let mut g = with_hen();
        g.positions.insert(2, (10., 10., 0.));
        let mut invalid = pen(1., 9, 9);
        invalid.pop();
        g.sync_pen(1, &invalid);
        assert!(g.animals.pens.is_empty());
        for (id, x, y) in [(1., 9, 9), (2., 13, 9), (3., 17, 13)] {
            let data = pen(id, x, y);
            g.sync_pen(1, &data);
            assert_eq!(g.outbox.last().unwrap().payload, data);
        }
        g.animals.pens.clear();
        g.load_pens().unwrap();
        assert!(connected(&g.animals.pens, (10, 10, 0), (16, 12, 0)));
        assert!(!connected(&g.animals.pens, (10, 10, 0), (17, 13, 0)));
        assert!(!connected(&g.animals.pens, (10, 10, 0), (16, 12, 1)));
        assert_eq!(area(&g.animals.pens, (10, 10, 0)), Some(32));
        assert_eq!(area(&g.animals.pens, (17, 13, 0)), Some(16));
        assert_eq!(area(&g.animals.pens, (17, 12, 0)), None);
        let mut resized = pen(1., 9, 9);
        resized[22..26].copy_from_slice(&6i32.to_be_bytes());
        g.sync_pen(2, &resized);
        assert_eq!(area(&g.animals.pens, (9, 14, 0)), Some(40));
        let mut remove = vec![1, 0];
        remove.extend(2f64.to_be_bytes());
        g.sync_pen(1, &remove);
        g.animals.pens.clear();
        g.load_pens().unwrap();
        assert_eq!(g.animals.pens.len(), 1);
        assert_eq!(area(&g.animals.pens, (17, 13, 0)), Some(16));
        assert!(!connected(&g.animals.pens, (10, 10, 0), (16, 12, 0)));
    }
    #[test]
    fn rivalry_needs_eligible_pair_in_connected_pens_and_cools_down() {
        let mut g = with_hen();
        let s = g.animals.species.get_mut("hen").unwrap();
        s.female = false;
        s.min_age_for_baby = Some(30);
        s.attack_dist = 2.;
        s.attack_damage = 0.5;
        s.rivalry.timer = 6000.;
        let mut b = g.animals.records[&1].clone();
        b.id = 2;
        b.spawn = "peer".to_string();
        b.position[0] += 4.;
        g.commit_animal(2, b, &[], vec![]).unwrap();
        assert!(!g.check_rival(1, 1));
        g.sync_pen(1, &pen(1., 9, 9));
        assert!(!g.check_rival(1, 1));
        g.sync_pen(1, &pen(2., 13, 9));
        assert!(g.check_rival(1, 1));
        assert_eq!(g.animals.idle[&1].destination, Some((14, 10)));
        g.animals.records.get_mut(&1).unwrap().position[0] += 3.;
        g.animals.records.get_mut(&2).unwrap().born = g.world_age;
        assert!(!g.check_rival(1, 1));
        g.animals.records.get_mut(&2).unwrap().born = -2400.;
        assert!(g.check_rival(1, 2));
        assert_eq!(g.animals.records[&1].health, 1.);
        assert!(g.check_rival(2, 3));
        assert!(g.check_rival(1, 602));
        assert!(!g.check_rival(2, 603));
        assert_eq!(g.animals.records[&1].health, 0.95);
        assert_eq!(g.animals.records[&2].health, 0.95);
    }
    #[test]
    fn night_return_requires_connected_open_matching_hutch_with_room() {
        let media = nec_game::find_media_dir().unwrap();
        let data = nec_game::GameData::load(&media, "Muldraugh, KY").unwrap();
        let mut game = Game::new(data.inventory(Box::new(nec_persist::MemoryStore::new()), 41));
        game.set_world(data.world.clone());
        game.load_topology(Some(&media)).unwrap();
        game.load_animals(Some(&media), &data.game_map, super::super::AnimalRules::default()).unwrap();
        let mut step = game.animal_step_checker();
        assert!(!step((10717, 9395, 0), (10717, 9396, 0)));
        assert!(step((10717, 9395, 0), (10717, 9394, 0)));
        drop(step);
        let host = (10764, 9425, 0);
        let at = (10768, 9426, 0);
        game.prepare_character(1, "keeper", 0, &[], &[], &[]).unwrap();
        game.positions.insert(1, (10764.5, 9424.5, 0.));
        let sprite = data.world.tiles().sprite_id("location_farm_accesories_01_50").unwrap();
        game.build_animal_fixture(1, host, sprite, "ChickenHutch", 100, &[], Vec::new()).unwrap();
        assert!(!game.hutch_door_open(host));
        game.hutch_change(1, host, "door").unwrap();
        let hen = game.animals.species["hen"].clone();
        game.world_age = 14.;
        game.sync_pen(1, &pen(1., 10763, 9423));
        assert_eq!(game.night_hutch(at, &hen), None);
        game.sync_pen(1, &pen(2., 10767, 9423));
        assert_eq!(game.night_hutch(at, &hen), Some(host));
        assert_eq!(game.night_hutch(at, &game.animals.species["turkeyhen"]), None);
        game.hutch_change(1, host, "door").unwrap();
        game.hutch_change(1, host, "hatch").unwrap();
        assert_eq!(game.night_hutch(at, &hen), None);
        game.hutch_change(1, host, "door").unwrap();
        game.world_age = 5.;
        assert_eq!(game.night_hutch(at, &hen), None);
        let mut forced = game.newborn_animal(70, "hen".into(), at, game.world_age);
        forced.forced_hutch = Some((host, 7.));
        assert_eq!(game.return_hutch(&forced, &hen), Some(host));
        forced.place = super::super::Place::Hutch(host);
        assert!(!game.hutch_exit_due(&forced, &hen));
        game.world_age = 7.;
        assert!(!game.hutch_exit_due(&forced, &hen));
        game.world_age += 0.001;
        assert!(game.hutch_exit_due(&forced, &hen));
        game.world_age = 14.;
        assert!(game.hutch_exit_due(&forced, &hen));
        forced.forced_hutch = None;
        assert!(!game.hutch_exit_due(&forced, &hen));
        for slot in 0..20 {
            let id = 100 + i16::from(slot);
            let mut bird = game.newborn_animal(id, "chick".into(), host, game.world_age);
            bird.place = super::super::Place::Hutch(host);
            bird.hutch_slot = Some(slot);
            game.commit_animal(id, bird, &[], Vec::new()).unwrap();
        }
        assert_eq!(game.night_hutch(at, &hen), None);
    }

    #[test]
    fn mate_selection_crosses_connected_edges_and_respects_both_cooldowns() {
        let mut game = with_hen();
        game.animals.species = super::super::populate_species(&nec_game::find_media_dir().unwrap());
        let cow = game.animals.species["cow"].clone();
        let age = 100.;
        let mut dam = super::super::Record::newborn(3, "cow".into(), (10,10,0),age);
        dam.breed = Some("angus".into());
        dam.born = age - 550. * 24.;
        game.stage_poultry_founder_genome(&mut dam);
        let mut sire = super::super::Record::newborn(4, "bull".into(), (18,10,0),age);
        sire.breed = Some("holstein".into());
        sire.born = dam.born;
        game.stage_poultry_founder_genome(&mut sire);
        assert_eq!((dam.genome.len(),sire.genome.len()),(14,14));
        game.commit_animal(4,sire.clone(),&[],Vec::new()).unwrap();
        for id in [3,4] {
            game.animals.needs.entry(id).or_default().fertility = Some(1.);
        }
        game.sync_pen(1,&pen(1.,9,9));
        game.sync_pen(1,&pen(2.,17,9));
        assert!(game.attempt_mating(&mut dam,&cow,age,21).is_none());
        game.sync_pen(1,&pen(3.,13,9));
        let mature = dam.born;
        dam.born = age - 10.;
        assert!(game.attempt_mating(&mut dam,&cow,age,21).is_none());
        dam.born = mature;
        dam.next_pregnancy = Some(age + 1.);
        assert!(game.attempt_mating(&mut dam,&cow,age,21).is_none());
        let write = game.attempt_mating(&mut dam,&cow,age+1.,21).unwrap();
        assert_eq!(dam.pregnancy.take().unwrap().father_genome,sire.genome);
        game.inventory.apply_item_edits(&[], vec![write]).unwrap();
        assert!(game.attempt_mating(&mut dam,&cow,age+24.,21).is_none());
        game.animals.needs.get_mut(&4).unwrap().sterile = true;
        assert!(game.attempt_mating(&mut dam,&cow,age+25.,21).is_some());
        assert!(dam.pregnancy.is_none());
    }

    #[test]
    fn ram_calendar_wraps_and_respects_sandbox() {
        let mut r = super::super::rivalry::Rivalry {
            start: 9,
            end: 2,
            ..Default::default()
        };
        for month in 1..=12 {
            assert_eq!(r.active(month, true), month == 1 || month >= 9);
            assert!(r.active(month, false));
        }
        r.disabled = true;
        assert!(!r.active(10, false));
    }
}
