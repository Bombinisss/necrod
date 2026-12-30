//! Local region snapshots from the installed terrain and committed builds.
use super::topology::{At, Form, Object};
use super::{Game, Target};
use nec_proto::{region, PacketType};
use std::collections::BTreeSet;
use std::time::{SystemTime, UNIX_EPOCH};

// The Java reader copies the packet into a 64 KB working buffer.
const CHUNKS_PER_PACKET: usize = 16;

// The client retains region data across chunk unloads. Replaying a region
// invalidates client-generated room definitions even if no walls changed.
#[derive(Default)]
pub(super) struct SentRegions {
    flags: std::collections::HashMap<(i32, i32), Box<[u8]>>,
    order: std::collections::VecDeque<(i32, i32)>,
}

impl SentRegions {
    fn changed(&mut self, chunk: &region::Chunk) -> bool {
        let key = (chunk.x, chunk.y);
        if let Some(previous) = self.flags.get(&key) {
            if previous.as_ref() == chunk.flags.as_slice() {
                return false;
            }
        } else {
            if self.order.len() >= 4096 {
                if let Some(old) = self.order.pop_front() {
                    self.flags.remove(&old);
                }
            }
            self.order.push_back(key);
        }
        self.flags.insert(key, chunk.flags.as_slice().into());
        true
    }
}

fn stamp() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos() as i64
}

fn square_flags(properties: u16) -> u8 {
    let mut flags = properties as u8 & 0x33;
    if flags & 1 != 0 && properties & 4 != 0 {
        flags |= 4;
    }
    if properties & 64 != 0 {
        flags &= !2;
    }
    if flags & 2 != 0 && properties & 8 != 0 {
        flags |= 8;
    }
    flags
}

fn affected_chunks(at: At) -> Vec<(i32, i32)> {
    // The worker links each modified chunk to its neighbors. Send the other
    // side of a local seam even if neither client had requested it recently.
    let (x, y) = (at.0.div_euclid(8), at.1.div_euclid(8));
    let mut chunks = vec![(x, y)];
    match at.0.rem_euclid(8) {
        0 => chunks.push((x - 1, y)),
        7 => chunks.push((x + 1, y)),
        _ => {}
    }
    match at.1.rem_euclid(8) {
        0 => chunks.push((x, y - 1)),
        7 => chunks.push((x, y + 1)),
        _ => {}
    }
    chunks
}

impl Game {
    pub(super) fn region_dynamic_flags(&self, rows: &[Object]) -> u16 {
        let Some(map) = &self.map else { return 0 };
        rows.iter().fold(0, |flags, row| {
            if row.name == "BurntRubble" || (matches!(row.form, Form::Furniture { storage: None })
                && map.tiles().sprite_id(&row.name) == Some(row.sprite)) {
                return flags | map.tiles().region_properties(row.sprite);
            }
            let Form::Thumpable {
                north,
                frame,
                door,
                container: false,
                ..
            } = row.form
            else {
                return flags;
            };
            let properties = map.tiles().region_properties(row.sprite);
            let edge = if north { 1 } else { 2 };
            let opening = if north { 4 } else { 8 };
            flags | properties | edge | if frame || door { opening } else { 0 }
        })
    }

    fn region_data(&self, x: i32, y: i32, terrain: &nec_world::Chunk) -> Option<region::Chunk> {
        let map = self.map.as_ref()?;
        let height = terrain
            .squares
            .iter()
            .map(|square| square.z)
            .max()
            .unwrap_or(0)
            .clamp(0, 31);
        let mut flags = vec![0; (height as usize + 1) * 64];
        for square in &terrain.squares {
            if !(0..=height).contains(&square.z) {
                continue;
            }
            let at = (
                x * 8 + i32::from(square.x),
                y * 8 + i32::from(square.y),
                square.z,
            );
            let terrain_flags =
                square
                    .sprites
                    .iter()
                    .enumerate()
                    .fold(0, |flags, (index, sprite)| {
                        let sprite = self.fires.burnt_sprite(at, index).unwrap_or(*sprite);
                        flags | map.tiles().region_properties(sprite)
                    });
            let objects = self.objects_on_site(at);
            let index = square.z as usize * 64 + usize::from(square.y) * 8 + usize::from(square.x);
            flags[index] = square_flags(terrain_flags | self.region_dynamic_flags(&objects));
        }
        Some(region::Chunk { x, y, flags })
    }

    pub fn streamed_region(
        &mut self,
        actor: i16,
        x: i32,
        y: i32,
        terrain: &nec_world::Chunk,
    ) -> Option<Vec<u8>> {
        let chunk = self.region_data(x, y, terrain)?;
        self.topology
            .sent_regions
            .entry(actor)
            .or_default()
            .changed(&chunk)
            .then(|| region::encode(stamp(), &[chunk]))
    }

    #[cfg(test)]
    pub fn region_chunk(&self, x: i32, y: i32, terrain: &nec_world::Chunk) -> Option<Vec<u8>> {
        let chunk = self.region_data(x, y, terrain)?;
        Some(region::encode(stamp(), &[chunk]))
    }

    pub fn region_baseline(
        &mut self,
        actor: i16,
        initial_position: (f32, f32, f32),
        grid_width: u8,
    ) -> Vec<Vec<u8>> {
        let Some(map) = &self.map else {
            return Vec::new();
        };
        let now = self.now_ms();
        if self
            .topology
            .region_requests
            .get(&actor)
            .is_some_and(|last| now.saturating_sub(*last) < 5_000)
        {
            return Vec::new();
        }
        self.topology.region_requests.insert(actor, now);
        let (x, y, _) = self
            .positions
            .get(&actor)
            .copied()
            .unwrap_or(initial_position);
        let (x, y) = (
            (x.floor() as i32).div_euclid(8),
            (y.floor() as i32).div_euclid(8),
        );
        let radius = i32::from(grid_width.clamp(12, 20)) / 2 + 1;
        let mut chunks = Vec::new();
        for dy in -radius..=radius {
            for dx in -radius..=radius {
                if let Some(terrain) = map.chunk(x + dx, y + dy) {
                    if let Some(chunk) = self.region_data(x + dx, y + dy, &terrain) {
                        chunks.push(chunk);
                    }
                }
            }
        }
        // Explicit full requests always get their entire baseline.
        let sent = self.topology.sent_regions.entry(actor).or_default();
        for chunk in &chunks {
            sent.changed(chunk);
        }
        let stamp = stamp();
        chunks
            .chunks(CHUNKS_PER_PACKET)
            .map(|batch| region::encode(stamp, batch))
            .collect()
    }

    pub(super) fn publish_region_changes(&mut self, sites: &[At]) {
        let Some(map) = &self.map else { return };
        let mut chunks = BTreeSet::new();
        let mut actors = BTreeSet::new();
        for &at in sites {
            chunks.extend(affected_chunks(at));
            actors.extend(self.m8_recipients(at, 112.0));
        }
        if actors.is_empty() {
            return;
        }
        let chunks: Vec<_> = chunks
            .into_iter()
            .filter_map(|(x, y)| self.region_data(x, y, &map.chunk(x, y)?))
            .collect();
        let stamp = stamp();
        for batch in chunks.chunks(CHUNKS_PER_PACKET) {
            let payload = region::encode(stamp, batch);
            for &actor in &actors {
                let sent = self.topology.sent_regions.entry(actor).or_default();
                for chunk in batch {
                    sent.changed(chunk);
                }
                self.push(
                    Target::Player(actor),
                    PacketType::IsoRegionServerPacket,
                    payload.clone(),
                );
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn repeat_region_streams_skip_only_identical_flags_for_the_same_connection() {
        let mut game = crate::game::tests::game();
        let media = nec_game::find_media_dir().unwrap();
        let world = std::sync::Arc::new(nec_game::WorldMap::open(&media, "Muldraugh, KY").unwrap());
        game.set_world(world.clone());
        let (x, y) = (7445 / 8, 8320 / 8);
        let chunk = world.chunk(x, y).unwrap();
        assert!(game.streamed_region(1, x, y, &chunk).is_some());
        assert!(game.streamed_region(1, x, y, &chunk).is_none());
        assert!(game.streamed_region(2, x, y, &chunk).is_some());
        let mut changed = game.region_data(x, y, &chunk).unwrap();
        changed.flags[0] ^= 1;
        assert!(game
            .topology
            .sent_regions
            .get_mut(&1)
            .unwrap()
            .changed(&changed));
        assert!(game.streamed_region(1, x, y, &chunk).is_some());
        assert!(game.streamed_region(2, x, y, &chunk).is_none());
        let position = (7445., 8320., 0.);
        assert!(!game.region_baseline(1, position, 12).is_empty());
        assert!(game.streamed_region(1, x, y, &chunk).is_none());
        game.leave_topology(1);
        assert!(game.streamed_region(1, x, y, &chunk).is_some());
    }

    #[test]
    fn old_regions_can_be_sent_again_after_eviction() {
        let mut sent = SentRegions::default();
        let mut data = region::Chunk {
            x: 0,
            y: 1,
            flags: vec![16; 64],
        };
        for x in 0..=4096 {
            data.x = x;
            assert!(sent.changed(&data));
            assert!(!sent.changed(&data));
        }
        assert_eq!(sent.flags.len(), 4096);
        assert_eq!(sent.order.len(), 4096);
        data.x = 0;
        assert!(sent.changed(&data));
    }

    #[test]
    fn emits_both_sides_of_north_and_west_chunk_seams_in_stock_layout() {
        assert_eq!(affected_chunks((80, 88, 0)), [(10, 11), (9, 11), (10, 10)]);
        assert_eq!(affected_chunks((79, 87, 0)), [(9, 10), (10, 10), (9, 11)]);
        let chunks = [
            region::Chunk {
                x: 9,
                y: 11,
                flags: vec![16; 64],
            },
            region::Chunk {
                x: 10,
                y: 11,
                flags: vec![square_flags(2 | 8 | 16); 64],
            },
        ];
        let payload = region::encode(7, &chunks);
        let mut reader = nec_proto::Reader::new(&payload);
        assert_eq!(reader.i64().unwrap(), 7);
        assert_eq!(reader.i32().unwrap() as usize, payload.len() - 8);
        assert_eq!(reader.i32().unwrap(), 2);
        for (x, expected) in [(9, 16), (10, 26)] {
            for value in [92, 253, x, 11, 76, 0, 64] {
                assert_eq!(reader.i32().unwrap(), value);
            }
            for _ in 0..64 {
                assert_eq!(reader.u8().unwrap(), expected);
            }
        }
        assert_eq!(reader.remaining(), 0);
        assert_eq!(square_flags(2 | 8 | 16 | 64), 16);
    }
}
