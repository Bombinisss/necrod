//! Grazing and chunk-load regrowth. The timestamp belongs to the whole
//! 40 by 40 GrassRegrowth zone, not to the individual bitten tile.
use super::{put_i32, put_utf, At, Game, PacketType, Record, Species, Target};
use nec_persist::{Key, StoreWrite};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

const PREFIX: &str = "m8:grass:";
const SIZE: i32 = 40;
const DIRT: &str = "blends_natural_01_87";

#[derive(Clone, Serialize, Deserialize)]
struct Zone {
    origin: At,
    stamp: i32,
    squares: BTreeSet<At>,
}

impl Zone {
    fn contains(&self, (x, y, z): At) -> bool {
        let (sx, sy, sz) = self.origin;
        z == sz && (sx..sx + SIZE).contains(&x) && (sy..sy + SIZE).contains(&y)
    }

    fn key(&self) -> Key {
        let (x, y, z) = self.origin;
        Key::Meta(format!("{PREFIX}{x}:{y}:{z}"))
    }

    fn write(&self) -> std::io::Result<StoreWrite> {
        Ok(StoreWrite::put(self.key(), serde_json::to_vec(self)?))
    }

    fn message(&self, new: bool) -> (PacketType, Vec<u8>) {
        let (x, y, z) = self.origin;
        let mut bytes = Vec::new();
        if new {
            put_utf(&mut bytes, "");
            put_utf(&mut bytes, "GrassRegrowth");
            for v in [x, y, z, SIZE, SIZE, self.stamp] {
                put_i32(&mut bytes, v);
            }
            (PacketType::RegisterZone, bytes)
        } else {
            bytes.push(0);
            for v in [x, y, z] {
                put_i32(&mut bytes, v);
            }
            put_utf(&mut bytes, "GrassRegrowth");
            put_i32(&mut bytes, self.stamp);
            (PacketType::SyncZone, bytes)
        }
    }

    fn due(&self, now: i32, hours: u16) -> bool {
        self.stamp > 0 && now.saturating_sub(self.stamp) / 3600 >= i32::from(hours)
    }
}

#[derive(Default)]
pub(super) struct Pasture {
    zones: BTreeMap<At, Zone>,
    chunks: BTreeMap<(i32, i32), BTreeSet<At>>,
}
fn chunk(at: At) -> (i32, i32) {
    (at.0.div_euclid(8), at.1.div_euclid(8))
}

impl Pasture {
    fn grazed(&self, at: At) -> bool {
        self.chunks.get(&chunk(at)).is_some_and(|s| s.contains(&at))
    }
    fn bite(&self, at: At, stamp: i32) -> Zone {
        let mut zone = self
            .zones
            .values()
            .find(|zone| zone.contains(at))
            .cloned()
            .unwrap_or_else(|| Zone {
                origin: (at.0 - SIZE / 2, at.1 - SIZE / 2, at.2),
                stamp: 0,
                squares: BTreeSet::new(),
            });
        zone.stamp = stamp;
        zone.squares.insert(at);
        zone
    }
    fn insert(&mut self, zone: Zone) {
        for &at in &zone.squares {
            self.chunks.entry(chunk(at)).or_default().insert(at);
        }
        self.zones.insert(zone.origin, zone);
    }
    fn clear(&mut self, zone: Zone) {
        if let Some(old) = self.zones.insert(zone.origin, zone) {
            for at in old.squares {
                let key = chunk(at);
                if let Some(s) = self.chunks.get_mut(&key) {
                    s.remove(&at);
                    if s.is_empty() {
                        self.chunks.remove(&key);
                    }
                }
            }
        }
    }
}

pub(super) struct Bite {
    zone: Zone,
    pub(super) floor: crate::game::topology::grass::GrazedSquare,
}

impl Game {
    pub(super) fn load_pasture(&mut self) -> std::io::Result<()> {
        self.animals.pasture = Pasture::default();
        for (_, bytes) in self.inventory.store().meta_entries(PREFIX)? {
            self.animals.pasture.insert(serde_json::from_slice(&bytes)?);
        }
        Ok(())
    }

    fn grass_seconds(&self) -> i32 {
        (Self::calendar_ms_for_month(self.world_age, self.start_month) / 1000) as i32
    }

    pub(super) fn can_graze(&self, a: &Record, species: &Species) -> bool {
        species.eat_grass && a.hunger >= species.hunger_trigger && self.uncut_grass(a.at())
    }

    pub(super) fn uncut_grass(&self, at: At) -> bool {
        if self.animals.pasture.grazed(at) {
            return false;
        }
        let Some(sq) = self.site(at) else {
            return false;
        };
        let Some(map) = self.map.as_ref() else {
            return false;
        };
        let tiles = map.tiles();
        sq.room.is_none()
            && sq.sprites.iter().any(|&s| tiles.is_grass_floor(s))
            && !sq
                .floor_overlays
                .iter()
                .chain(&sq.object_attachments)
                .any(|(_, ids)| ids.iter().any(|&id| Some(id) == tiles.sprite_id(DIRT)))
    }

    pub(super) fn stage_grazing(&self, at: At, extra: &mut Vec<StoreWrite>) -> Option<Bite> {
        let zone = self.animals.pasture.bite(at, self.grass_seconds());
        let write = zone.write().ok()?;
        let floor =
            self.stage_grazed_square(at, self.map.as_ref()?.tiles().sprite_id(DIRT)?, extra)?;
        extra.push(write);
        Some(Bite { zone, floor })
    }

    pub(super) fn finish_grazing(&mut self, at: At, bite: Bite) {
        let (kind, bytes) = bite
            .zone
            .message(!self.animals.pasture.zones.contains_key(&bite.zone.origin));
        self.animals.pasture.insert(bite.zone);
        self.publish_grazed_square(at, bite.floor);
        for actor in self.m8_recipients(at, 88.) {
            self.push(Target::Player(actor), kind, bytes.clone());
        }
    }

    // IsoChunk.CheckGrassRegrowth runs when a chunk is brought into the world.
    // Wait until both corners are available, even though the far edge is exclusive.
    pub(crate) fn pasture_chunk(
        &mut self,
        wx: i32,
        wy: i32,
        terrain: &nec_world::Chunk,
    ) -> std::io::Result<Option<nec_world::Chunk>> {
        if self.animals.pasture.chunks.is_empty() {
            return Ok(None);
        }
        let now = self.grass_seconds();
        let mut cleared = Vec::new();
        for zone in self.animals.pasture.zones.values() {
            let (x, y, z) = zone.origin;
            if !zone.due(now, self.sandbox.animal_grass_regrow_time)
                || wx * 8 + 8 <= x
                || wx * 8 >= x + SIZE
                || wy * 8 + 8 <= y
                || wy * 8 >= y + SIZE
                || !self.server_cell_loaded(x, y)
                || !self.server_cell_loaded(x + SIZE, y + SIZE)
                || self.site((x, y, z)).is_none()
                || self.site((x + SIZE, y + SIZE, z)).is_none()
            {
                continue;
            }
            cleared.push(Zone {
                origin: zone.origin,
                stamp: 0,
                squares: BTreeSet::new(),
            });
        }
        if !cleared.is_empty() {
            let writes = cleared
                .iter()
                .map(Zone::write)
                .collect::<std::io::Result<Vec<_>>>()?;
            self.inventory.store_mut().commit(&writes)?;
            for zone in cleared {
                self.animals.pasture.clear(zone);
            }
        }
        let Some(squares) = self.animals.pasture.chunks.get(&(wx, wy)) else {
            return Ok(None);
        };
        let Some(map) = self.map.as_ref() else {
            return Ok(None);
        };
        let tiles = map.tiles();
        let Some(marker) = tiles.sprite_id(DIRT) else {
            return Ok(None);
        };
        let mut projected = terrain.clone();
        for sq in &mut projected.squares {
            let at = (wx * 8 + i32::from(sq.x), wy * 8 + i32::from(sq.y), sq.z);
            if !squares.contains(&at) {
                continue;
            }
            if let Some(i) = sq.sprites.iter().position(|&id| tiles.is_grass_floor(id)) {
                let (_, ids) = sq.floor_overlays.get_or_insert_with(|| (i, Vec::new()));
                if !ids.contains(&marker) {
                    ids.push(marker);
                }
            }
        }
        Ok(Some(projected))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use nec_game::population::Sandbox;

    #[test]
    fn one_timer_covers_the_zone_and_refreshes_on_the_last_bite() {
        let mut pasture = Pasture::default();
        let a = (10711, 9388, 0);
        let b = (10711, 9392, 0);
        let first = pasture.bite(a, 1000);
        assert_eq!(first.origin, (10691, 9368, 0));
        assert!(first.contains((10730, 9407, 0)));
        assert!(!first.contains((10731, 9407, 0)));
        assert!(!first.contains((10730, 9408, 0)));
        assert!(!first.contains((10711, 9392, 1)));
        assert_eq!(first.message(true).0, PacketType::RegisterZone);
        pasture.insert(first);
        let second = pasture.bite(b, 1900);
        assert_eq!(second.message(false).0, PacketType::SyncZone);
        assert!(!second.due(4601, 1));
        assert!(!second.due(5499, 1));
        assert!(second.due(5500, 1));
        assert_eq!(second.squares.len(), 2);
        let options = Sandbox::parse("AnimalGrassRegrowTime = 1,");
        assert_eq!(options.animal_grass_regrow_time, 1);
        assert_eq!(
            Sandbox::parse("AnimalGrassRegrowTime = 0,").animal_grass_regrow_time,
            240
        );
        assert_eq!(
            Sandbox::parse("AnimalGrassRegrowTime = 9999,").animal_grass_regrow_time,
            9999
        );
    }

    #[test]
    fn grazing_survives_reload_until_both_corners_load_after_the_deadline() {
        let media = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
        let data = nec_game::GameData::load(&media, "Muldraugh, KY").unwrap();
        let mut game = Game::new(data.inventory(Box::new(nec_persist::MemoryStore::new()), 39));
        game.set_world(data.world.clone());
        game.load_topology(Some(&media)).unwrap();
        game.load_animals(Some(&media), "", Default::default())
            .unwrap();
        game.sandbox = Sandbox::parse("AnimalGrassRegrowTime = 1,");
        let at = (10711, 9388, 0);
        let (wx, wy) = chunk(at);
        let nec_world::ChunkLookup::Chunk(terrain) = data.world.lookup_chunk(wx, wy) else {
            panic!()
        };
        let (mut a, hen) = super::super::trough_test_hen(at);
        a.hunger = 0.29;
        let ewe = game.animals.species["ewe"].clone();
        assert!(!game.can_graze(&a, &hen));
        assert!(game.can_graze(&a, &ewe));
        a.hunger = 0.19;
        assert!(!game.can_graze(&a, &ewe));
        a.hunger = 0.29;
        game.world_age = 2.;
        let mut writes = Vec::new();
        let bite = game.stage_grazing(at, &mut writes).unwrap();
        assert!(game.can_graze(&a, &ewe));
        game.inventory.store_mut().commit(&writes).unwrap();
        game.finish_grazing(at, bite);
        game.load_pasture().unwrap();
        assert!(!game.can_graze(&a, &ewe));
        let near = (10691 / 64, 9368 / 64);
        let far = (10731 / 64, 9408 / 64);
        game.loaded_server_cells.insert(near);
        game.loaded_server_cells.insert(far);
        game.world_age = 2.99;
        let projected = game.pasture_chunk(wx, wy, &terrain).unwrap().unwrap();
        let marker = data.world.tiles().sprite_id(DIRT).unwrap();
        assert!(projected.squares.iter().any(|sq| sq
            .floor_overlays
            .as_ref()
            .is_some_and(|(_, v)| v.contains(&marker))));
        game.loaded_server_cells.remove(&far);
        game.world_age = 3.;
        assert!(game.pasture_chunk(wx, wy, &terrain).unwrap().is_some());
        game.loaded_server_cells.insert(far);
        assert!(game.pasture_chunk(wx, wy, &terrain).unwrap().is_none());
        game.load_pasture().unwrap();
        assert!(game.can_graze(&a, &ewe));
        assert_eq!(game.animals.pasture.zones.values().next().unwrap().stamp, 0);
    }
}
