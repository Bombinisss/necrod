//! StashSystem scans the building bounds plus one tile on every side.
//! Unlike the storage pass, the opening need not belong to the building.
use super::{Game, StashFurniture};
use crate::game::topology::{barricades::aperture_sides, Form, Object};
use nec_game::object_state;
use nec_persist::StoreWrite;
use nec_proto::{inventory::SyncIsoObject, PacketType};
use nec_world::{DoorKind, ObjectClass, WorldMap};
use std::io;

type At = (i32, i32, i32);

#[derive(Default)]
pub(in crate::game) struct Changes {
    pub(in crate::game) doors: Vec<(At, i16, Vec<u8>)>,
    windows: Vec<(At, i16, Vec<u8>)>,
    pub(super) added: Vec<(At, i32)>,
    reinforced: Vec<(At, i32)>,
    curtains: Vec<(At, i16, bool)>,
}

impl Changes {
    pub(super) fn allocate(&self, game: &Game, placed: &StashFurniture) -> io::Result<i32> {
        game.next_object_id()
            .and_then(|n| n.checked_add((placed.fixtures.len() + self.added.len()) as i32))
            .ok_or_else(|| io::Error::other("stash object ID overflow"))
    }

    pub(super) fn stage(
        &mut self,
        game: &Game,
        world: &WorldMap,
        (a, b, c, d): (i32, i32, i32, i32),
        target: (i32, i32),
        chance: u32,
        placed: &mut StashFurniture,
        writes: &mut Vec<StoreWrite>,
    ) -> io::Result<()> {
        self.scan(
            game,
            world,
            (a, b, c, d),
            target,
            chance,
            placed,
            writes,
            None,
        )
    }

    pub(in crate::game) fn siege(
        &mut self,
        game: &Game,
        world: &WorldMap,
        bounds: (i32, i32, i32, i32),
        police: bool,
        writes: &mut Vec<StoreWrite>,
    ) -> io::Result<Vec<(At, Vec<Object>)>> {
        let mut placed = StashFurniture::default();
        self.scan(
            game,
            world,
            bounds,
            (bounds.0, bounds.1),
            100,
            &mut placed,
            writes,
            Some(police),
        )?;
        Ok(placed.squares.into_iter().collect())
    }

    fn scan(
        &mut self,
        game: &Game,
        world: &WorldMap,
        (a, b, c, d): (i32, i32, i32, i32),
        target: (i32, i32),
        chance: u32,
        placed: &mut StashFurniture,
        writes: &mut Vec<StoreWrite>,
        siege: Option<bool>,
    ) -> io::Result<()> {
        let mut rng = game.aperture_rng((target.0, target.1, 0), 0x6a55);
        // Iterate populated levels only, in stock x/y/z order.
        let mut openings = Vec::new();
        for wx in (a - 1).div_euclid(8)..=(c + 1).div_euclid(8) {
            for wy in (b - 1).div_euclid(8)..=(d + 1).div_euclid(8) {
                let Some(chunk) = world.chunk(wx, wy) else {
                    continue;
                };
                for square in chunk.squares {
                    let at = (
                        wx * 8 + i32::from(square.x),
                        wy * 8 + i32::from(square.y),
                        square.z,
                    );
                    if !(a - 1..=c + 1).contains(&at.0)
                        || !(b - 1..=d + 1).contains(&at.1)
                        || !(-32..31).contains(&at.2)
                    {
                        continue;
                    }
                    for (i, sprite) in square.sprites.into_iter().enumerate() {
                        let (window, north) = match world.tiles().class_of(sprite) {
                            Some(ObjectClass::Door(t)) if t.kind == DoorKind::Plain => {
                                (false, t.north)
                            }
                            Some(ObjectClass::Window(t)) => (true, t.north),
                            _ => continue,
                        };
                        openings.push((at, window, north, square.room.is_none(), i as i16, sprite));
                    }
                }
            }
        }
        openings.sort_by_key(|row| row.0);
        for (at, window, north, outer, index, sprite) in openings {
            if rng.below(100) >= chance {
                continue;
            }
            if window && siege == Some(true) {
                if rng.below(100) > 85 {
                    continue;
                }
                if let Some(ObjectClass::Window(tile)) = world.tiles().class_of(sprite) {
                    let mut state = game.authored_window_state(at, index, tile.perma_locked);
                    if !state.destroyed && tile.authored_damage(sprite).is_none() {
                        if object_state::window_sync_of(game.inventory.store(), at, index).is_none()
                        {
                            state.locked = game.aperture_rng(at, index).below(100)
                                < crate::game::building_keys::window_lock_chance(
                                    game.sandbox.locked_houses,
                                );
                        }
                        state.destroyed = true;
                        writes.push(object_state::window_sync_write(at, index, &state));
                        self.windows.push((at, index, state.encode()));
                    }
                }
            }
            let sides = aperture_sides(at, north);
            let (outside, direction) = sides[usize::from(!outer)];
            if (!window || at.2 == 0)
                && (outer
                    || world
                        .square(outside.0, outside.1, outside.2)
                        .is_some_and(|s| s.room.is_none()))
            {
                // Both siege stories board doors indoors. Only the store boards windows outside.
                let (site, side) = if siege == Some(true) || (siege.is_some() && !window) {
                    sides[usize::from(outer)]
                } else {
                    (outside, direction)
                };
                let count = if siege.is_some() && rng.below(2) == 0 {
                    0
                } else {
                    1 + rng.below(3) as usize
                };
                self.planks(game, placed, site, side, count)?;
            } else if window && siege != Some(true) {
                self.sheet(
                    game,
                    world,
                    placed,
                    sides[usize::from(outer)].0,
                    north,
                    outer,
                    writes,
                )?;
            }
        }
        Ok(())
    }

    pub(in crate::game) fn planks(
        &mut self,
        game: &Game,
        placed: &mut StashFurniture,
        at: At,
        side: u8,
        count: usize,
    ) -> io::Result<()> {
        self.stage_barricade(game, placed, at, side, count, count == 0)
    }

    pub(in crate::game) fn raid_barricade(
        &mut self,
        game: &Game,
        placed: &mut StashFurniture,
        at: At,
        side: u8,
        count: usize,
    ) -> io::Result<()> {
        self.stage_barricade(game, placed, at, side, count, false)
    }

    fn stage_barricade(
        &mut self,
        game: &Game,
        placed: &mut StashFurniture,
        at: At,
        side: u8,
        count: usize,
        metal: bool,
    ) -> io::Result<()> {
        let id = self.allocate(game, placed)?;
        let rows = placed
            .squares
            .entry(at)
            .or_insert_with(|| game.objects_on_site(at));
        let existing = rows.iter().position(
            |row| matches!(row.form, Form::Barricade { direction, .. } if direction == side),
        );
        let slot = if let Some(slot) = existing {
            let key = (at, rows[slot].id);
            if !self.added.contains(&key) && !self.reinforced.contains(&key) {
                self.reinforced.push(key);
            }
            slot
        } else {
            rows.insert(
                0,
                Object {
                    id,
                    name: "Barricade".into(),
                    sprite: 0,
                    health: 0,
                    max_health: 4000,
                    form: Form::Barricade {
                        direction: side,
                        planks: [0; 4],
                        metal_health: 0,
                        metal_bar_health: 0,
                    },
                },
            );
            self.added.push((at, id));
            for fixture in &mut placed.fixtures {
                let (x, y, z, ref mut index) = fixture.site;
                if at == (x, y, z) {
                    *index += 1;
                }
            }
            0
        };
        let row = &mut rows[slot];
        // A raid creates the object before drawing its plank count.
        if count == 0 && !metal {
            return Ok(());
        }
        if metal {
            if let Form::Barricade {
                planks: [0, 0, 0, 0],
                metal_health,
                metal_bar_health: 0,
                ..
            } = &mut row.form
            {
                if *metal_health == 0 {
                    *metal_health = 5000;
                    row.max_health = 5000;
                    game.refresh_barricade(row);
                }
            }
            return Ok(());
        }
        if let Form::Barricade {
            planks,
            metal_health: 0,
            metal_bar_health: 0,
            ..
        } = &mut row.form
        {
            for hp in planks.iter_mut().filter(|hp| **hp == 0).take(count) {
                *hp = 1000;
            }
            game.refresh_barricade(row);
        }
        Ok(())
    }

    pub(super) fn sheet(
        &mut self,
        game: &Game,
        world: &WorldMap,
        placed: &mut StashFurniture,
        at: At,
        north: bool,
        opposite: bool,
        writes: &mut Vec<StoreWrite>,
    ) -> io::Result<()> {
        // IsoWindow.addSheet can hang a curtain in the empty space next
        // to an upper window. Empty squares have no authored sprite slots.
        let sq = world.square(at.0, at.1, at.2).unwrap_or_default();
        let edge = 2 * i32::from(north) + i32::from(opposite);
        if let Some(index) = sq.sprites.iter().position(|&id| {
            id.rem_euclid(4) == edge
                && matches!(
                    world.tiles().class_of(id),
                    Some(ObjectClass::Curtain { .. })
                )
        }) {
            let index = index as i16;
            let open = !self
                .curtains
                .iter()
                .rev()
                .find(|(pos, slot, _)| *pos == at && *slot == index)
                .map(|&(_, _, state)| state)
                .unwrap_or_else(|| object_state::curtain_of(game.inventory.store(), at, index));
            writes.push(object_state::curtain_write(at, index, open));
            self.curtains.push((at, index, open));
            return Ok(());
        }
        let id = self.allocate(game, placed)?;
        let rows = placed
            .squares
            .entry(at)
            .or_insert_with(|| game.objects_on_site(at));
        for (slot, row) in rows.iter_mut().enumerate() {
            if let Form::Sheet { open, .. } = &mut row.form {
                if row.sprite.rem_euclid(4) == edge {
                    *open = !*open;
                    self.curtains
                        .push((at, sq.dynamic_index(slot) as i16, *open));
                    return Ok(());
                }
            }
        }
        let sprite = |base: i32| {
            world
                .tiles()
                .sprite_id(&format!("fixtures_windows_curtains_01_{}", base + edge))
                .ok_or_else(|| io::Error::other("missing stash curtain sprite"))
        };
        rows.push(Object {
            id,
            name: "Curtain".into(),
            sprite: sprite(20)?,
            health: 100,
            max_health: 100,
            form: Form::Sheet {
                open: false,
                north,
                closed_sprite: sprite(16)?,
            },
        });
        self.added.push((at, id));
        Ok(())
    }

    pub(in crate::game) fn publish(self, game: &mut Game) {
        let doors = self.doors.into_iter().map(|row| (nec_proto::map_object::CLASS_DOOR, row));
        let windows = self.windows.into_iter().map(|row| (nec_proto::map_object::CLASS_WINDOW, row));
        for (class_id, (at @ (x, y, z), index, body)) in doors.chain(windows) {
            let packet = SyncIsoObject {
                class_id,
                x,
                y,
                z,
                index: index as i8,
                exist: 1,
                state: 0,
                body,
            };
            game.announce_streamed_floor_item(at, PacketType::SyncIsoObject, packet.encode());
        }
        for (at, id) in self
            .added
            .into_iter()
            .chain(self.reinforced.iter().copied())
        {
            if !game.has_streamed_recipient(at) {
                continue;
            }
            let Some(site) = game.site(at) else { continue };
            let Some((slot, row)) = game
                .object_rows(at)
                .iter()
                .enumerate()
                .find(|(_, r)| r.id == id)
            else {
                continue;
            };
            let index = site.dynamic_index(slot);
            if self.reinforced.contains(&(at, id)) {
                game.tell_barricade_state(at, index, &row.clone());
            } else {
                let payload = row
                    .body(None)
                    .to_remote(row.visible_sprite(), at, index as i32);
                game.announce_streamed_floor_item(at, PacketType::AddItemToMap, payload);
            }
        }
        for (at, index, open) in self.curtains {
            let packet = SyncIsoObject {
                class_id: nec_proto::map_object::CLASS_CURTAIN,
                x: at.0,
                y: at.1,
                z: at.2,
                index: index as i8,
                exist: 1,
                state: u8::from(open),
                body: Vec::new(),
            };
            game.announce_streamed_floor_item(at, PacketType::SyncIsoObject, packet.encode());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn raid_zero_planks_keeps_the_object_without_creating_sheet_metal() {
        let data = nec_game::GameData::load(&nec_game::find_media_dir().unwrap(), "Muldraugh, KY").unwrap();
        let mut game = Game::new(data.inventory(Box::new(nec_persist::MemoryStore::new()), 9));
        game.set_world(data.world.clone());
        let at = (13540, 3289, 0);
        let mut placed = StashFurniture::default();
        let mut changes = Changes::default();
        changes.raid_barricade(&game, &mut placed, at, 6, 0).unwrap();
        let rows = placed.squares.remove(&at).unwrap();
        game.commit_topology(at, rows, &[], vec![]).unwrap();
        let mut cold = Game::new(game.inventory);
        cold.set_world(data.world.clone());
        cold.load_topology(None).unwrap();
        let rows = cold.objects_on_site(at);
        assert!(matches!(rows[0].form, Form::Barricade {
            planks: [0,0,0,0], metal_health: 0, metal_bar_health: 0, ..
        }));
    }

    #[test]
    fn opposite_sheet_streams_in_an_unauthored_upper_square_after_reload() {
        let data = nec_game::GameData::load(&nec_game::find_media_dir().unwrap(), "Muldraugh, KY")
            .unwrap();
        let world = data.world.clone();
        let mut game =
            Game::new(data.inventory(Box::new(nec_persist::MemoryStore::new()), 52652363));
        game.set_world(world.clone());
        let at = (7090, 8381, 2);
        assert!(world.square(at.0, at.1, at.2).is_none());
        let id = world.building_id_at(7087, 8377, 0).unwrap();
        let bounds = world.building_bounds(id).unwrap();
        let mut changes = Changes::default();
        let mut writes = Vec::new();
        let squares = changes
            .siege(&game, &world, bounds, false, &mut writes)
            .unwrap();
        let rows = squares.into_iter().find(|(pos, _)| *pos == at).unwrap().1;
        assert!(matches!(
            rows[0].form,
            Form::Sheet {
                open: false,
                north: true,
                ..
            }
        ));
        game.commit_topology(at, rows, &[], writes).unwrap();
        let mut cold = Game::new(game.inventory);
        cold.set_world(world.clone());
        cold.load_topology(None).unwrap();
        assert_eq!(cold.site(at).unwrap().dynamic_index(0), 0);
        let chunk = world.chunk(at.0 / 8, at.1 / 8).unwrap();
        let stream = cold.dynamic_chunk_objects(at.0 / 8, at.1 / 8, &chunk);
        let sprite = world
            .tiles()
            .sprite_id("fixtures_windows_curtains_01_19")
            .unwrap();
        assert_eq!(
            stream
                .iter()
                .filter(|(p, s, _)| p.x == 2
                    && p.y == 5
                    && p.z == 2
                    && p.index == 0
                    && *s == sprite)
                .count(),
            1
        );
    }

    #[test]
    fn repeated_draw_reuses_the_edge_and_caps_planks() {
        let data = nec_game::GameData::load(&nec_game::find_media_dir().unwrap(), "Muldraugh, KY")
            .unwrap();
        let mut game = Game::new(data.inventory(Box::new(nec_persist::MemoryStore::new()), 82));
        game.set_world(data.world.clone());
        let at = (11992, 6951, 0);
        let mut placed = StashFurniture::default();
        let mut changes = Changes::default();
        changes.planks(&game, &mut placed, at, 6, 3).unwrap();
        changes.planks(&game, &mut placed, at, 6, 2).unwrap();
        let rows = &placed.squares[&at];
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].health, 4000);
        assert_eq!(changes.added.len(), 1);
        assert!(changes.reinforced.is_empty());
        game.commit_topology(at, rows.clone(), &[], Vec::new())
            .unwrap();
        let mut next = StashFurniture::default();
        let mut changes = Changes::default();
        changes.planks(&game, &mut next, at, 6, 1).unwrap();
        assert_eq!(next.squares[&at].len(), 1);
        assert!(changes.added.is_empty());
        assert_eq!(next.squares[&at][0].id, rows[0].id);
    }
}
