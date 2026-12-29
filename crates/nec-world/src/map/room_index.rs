//! Candidate lists for a loaded cell. Preserve the header's first match,
//! even for overlapping rooms and rectangles crossing a cell boundary.
use super::{CellHeader, CELL_CHUNKS, CELL_SIDE};

#[derive(Default)]
pub(super) struct RoomIndex {
    chunks: Vec<Vec<usize>>,
    buildings: Vec<Option<usize>>,
}

impl RoomIndex {
    pub(super) fn new(header: &CellHeader) -> Self {
        if header.rooms.is_empty() {
            return Self::default();
        }
        let mut chunks = vec![Vec::new(); CELL_CHUNKS * CELL_CHUNKS];
        for (index, room) in header.rooms.iter().enumerate() {
            for &(x, y, w, h) in &room.rectangles {
                let right = x.saturating_add(w).min(CELL_SIDE);
                let bottom = y.saturating_add(h).min(CELL_SIDE);
                let left = x.max(0);
                let top = y.max(0);
                if left >= right || top >= bottom {
                    continue;
                }
                for cx in left / 8..=(right - 1) / 8 {
                    for cy in top / 8..=(bottom - 1) / 8 {
                        let bucket = &mut chunks[cx as usize * CELL_CHUNKS + cy as usize];
                        if bucket.last() != Some(&index) {
                            bucket.push(index);
                        }
                    }
                }
            }
        }
        let mut buildings = vec![None; header.rooms.len()];
        for (i, members) in header.buildings.iter().enumerate() {
            for &id in members {
                if let Some(slot) = buildings.get_mut(id) {
                    slot.get_or_insert(i);
                }
            }
        }
        Self { chunks, buildings }
    }

    pub(super) fn building(&self, room: usize) -> Option<usize> {
        self.buildings.get(room).copied().flatten()
    }

    pub(super) fn find(
        &self,
        header: &CellHeader,
        x: i32,
        y: i32,
        z: i32,
        outside: bool,
    ) -> Option<usize> {
        debug_assert!((0..CELL_SIDE).contains(&x) && (0..CELL_SIDE).contains(&y));
        self.chunks
            .get(x as usize / 8 * CELL_CHUNKS + y as usize / 8)?
            .iter()
            .copied()
            .find(|&id| {
                let room = &header.rooms[id];
                room.level == z
                    && room.name.eq_ignore_ascii_case("emptyoutside") == outside
                    && room.rectangles.iter().any(|&(a, b, w, h)| {
                        x >= a && x < a.saturating_add(w) && y >= b && y < b.saturating_add(h)
                    })
            })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Room;
    #[test]
    fn indexed_rooms_match_file_order_at_boundaries_and_on_other_floors() {
        let rooms = vec![
            Room {
                name: "EmptyOutside".into(),
                level: 0,
                rectangles: vec![(0, 0, 256, 256)],
            },
            Room {
                name: "kitchen".into(),
                level: 0,
                rectangles: vec![(-5, 0, 15, 12), (7, 7, 5, 4)],
            },
            Room {
                name: "hall".into(),
                level: 0,
                rectangles: vec![(8, 7, 110, 9), (249, 248, 20, 20)],
            },
            Room {
                name: "basement".into(),
                level: -1,
                rectangles: vec![(0, -2, 14, 16)],
            },
            Room {
                name: "loft".into(),
                level: 1,
                rectangles: vec![(257, 0, 8, 8), (20, 8, 0, 1)],
            },
        ];
        let header = CellHeader {
            version: 1,
            tiles: vec![],
            min_level: -1,
            max_level: 1,
            room_count: rooms.len(),
            building_count: 2,
            rooms,
            zombie_intensity: vec![],
            buildings: vec![vec![1, 3], vec![1, 2]],
        };
        let index = RoomIndex::new(&header);
        for x in 0..CELL_SIDE {
            for y in 0..CELL_SIDE {
                for z in -1..=1 {
                    for outside in [false, true] {
                        assert_eq!(
                            index.find(&header, x, y, z, outside),
                            header.room_index_at(x, y, z, outside),
                            "{x},{y},{z} outside={outside}"
                        );
                    }
                }
            }
        }
        assert_eq!(index.building(1), Some(0));
        assert_eq!(index.building(3), Some(0));
        assert_eq!(index.building(0), None);
    }
}
