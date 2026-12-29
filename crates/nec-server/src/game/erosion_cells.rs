//! A wall can only be recognized across a server-cell edge when its
//! neighbor exists during the first ErosionWorld.validateSpawn scan.
use super::Game;
use nec_persist::{Key, StoreWrite};
use std::collections::{HashMap, HashSet};
use std::io;

type Cell = (i32, i32);

#[derive(Default)]
pub(super) struct Cells {
    pending: HashMap<Cell, u8>,
    saved: HashMap<Cell, u8>,
}

fn neighbors((x, y): Cell, loaded: &HashSet<Cell>) -> u8 {
    u8::from(loaded.contains(&(x, y - 1))) | (u8::from(loaded.contains(&(x - 1, y))) << 1)
}

impl Cells {
    pub(super) fn observe(&mut self, cell: Cell, loaded: &HashSet<Cell>) {
        if !self.saved.contains_key(&cell) {
            self.pending
                .entry(cell)
                .or_insert_with(|| neighbors(cell, loaded));
        }
    }

    pub(super) fn edges(&self, x: i32, y: i32) -> [bool; 2] {
        let cell = (x.div_euclid(64), y.div_euclid(64));
        let mask = self
            .saved
            .get(&cell)
            .or_else(|| self.pending.get(&cell))
            .copied()
            .unwrap_or(3);
        [
            y.rem_euclid(64) != 0 || mask & 1 != 0,
            x.rem_euclid(64) != 0 || mask & 2 != 0,
        ]
    }
}

impl Game {
    pub(crate) fn prepare_erosion_cell(&mut self, wx: i32, wy: i32) -> io::Result<()> {
        let cell = (wx.div_euclid(8), wy.div_euclid(8));
        if self.erosion_cells.saved.contains_key(&cell) {
            return Ok(());
        }
        let key = format!("erosion/neighbors/{}/{}", cell.0, cell.1);
        let mask = if let Some(data) = self.inventory.store().try_meta(&key)? {
            match data.as_slice() {
                [n @ 0..=3] => *n,
                _ => {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        "invalid erosion neighbors",
                    ))
                }
            }
        } else {
            self.erosion_cells.observe(cell, &self.loaded_server_cells);
            let mask = self.erosion_cells.pending[&cell];
            self.inventory
                .store_mut()
                .commit(&[StoreWrite::put(Key::Meta(key), vec![mask])])?;
            mask
        };
        self.erosion_cells.pending.remove(&cell);
        self.erosion_cells.saved.insert(cell, mask);
        Ok(())
    }
}

#[test]
fn first_wall_neighbors_survive_unload_and_restart() {
    for west in [false, true] {
        let mut game = super::tests::game();
        if west {
            game.loaded_server_cells.insert((167, 147));
        }
        game.erosion_cells
            .observe((168, 147), &game.loaded_server_cells);
        game.loaded_server_cells.insert((167, 147));
        game.prepare_erosion_cell(1344, 1176).unwrap();
        assert_eq!(game.erosion_cells.edges(10752, 9412), [true, west]);
        assert_eq!(game.erosion_cells.edges(10753, 9412), [true, true]);
        assert_eq!(game.erosion_cells.edges(10752, 9408), [false, west]);
        game.erosion_cells = Cells::default();
        game.loaded_server_cells.clear();
        game.prepare_erosion_cell(1346, 1177).unwrap();
        assert_eq!(game.erosion_cells.edges(10752, 9414), [true, west]);
    }
}
