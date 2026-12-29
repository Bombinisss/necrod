use super::*;
use crate::game::{
    stashes::{boards::Changes, encounters::actor_sites, StashFurniture},
    topology::barricades::aperture_sides,
};
use nec_world::{BuildingId, Room, WorldMap};

impl Game {
    pub(in crate::game) fn locked_bathroom(
        &mut self,
        world: &WorldMap,
        id: BuildingId,
        rooms: &[(usize, Room)],
        placed: &mut StashFurniture,
        records: &mut Vec<StoreWrite>,
    ) -> io::Result<(Vec<u8>, Changes)> {
        let mut changes = Changes::default();
        let mut pending = Vec::new();
        let Some((idx, room)) = rooms.iter().find(|(_, r)| r.name == "bathroom") else {
            return Ok((vec![0], changes));
        };
        let mut rng = self.aperture_rng((id.cell.0, id.cell.1, id.index as i32), 0x7267);
        let enabled = self.sandbox.zombies.stock_options().0 != 6;
        if enabled {
            let sites = actor_sites(self, world, room).0;
            if let Some(&at) = sites.get(rng.below(sites.len() as u32) as usize) {
                pending.push(Placement::Member(Member::ordinary(at, &mut rng)));
            }
        }
        let mut tiles = std::collections::BTreeSet::new();
        for &(a, b, w, h) in &room.rectangles {
            for x in a - 1..=a + w {
                for y in b - 1..=b + h {
                    tiles.insert((x, y, room.level));
                }
            }
        }
        let mut last = None;
        for at in tiles {
            if last == Some(at.0) {
                continue;
            }
            let Some(sq) = world.square(at.0, at.1, at.2) else {
                continue;
            };
            let Some((index, tile)) = sq.sprites.iter().enumerate().find_map(|(i, &sprite)| {
                match world.tiles().class_of(sprite) {
                    Some(ObjectClass::Door(t)) if t.kind == DoorKind::Plain => Some((i as i16, t)),
                    _ => None,
                }
            }) else {
                continue;
            };
            let sides = aperture_sides(at, tile.north);
            let inside =
                sides.map(|((x, y, z), _)| world.room_id_at(x, y, z) == Some((id.cell, *idx)));
            if inside[0] == inside[1] {
                continue;
            }
            let (outside, direction) = sides[usize::from(inside[0])];
            // 42.23 calls ToggleDoorSilent before adding the first plank.
            // Resolve the initial house roll even when the door chunk loads later.
            let initial = self.prepare_building_door(world, at, index, tile)?;
            let store = self.inventory.store();
            if let Some((open, locked, by_key, key)) =
                initial.or_else(|| object_state::door_of(store, at, index))
            {
                let close = open && !self.aperture_is_barricaded(at, tile.north);
                let health = object_state::door_health_of(store, at, index).unwrap_or(tile.health);
                if initial.is_some() || close {
                    records.push(object_state::door_with_sheet(
                        at, index, (open && !close, locked, by_key, key), Some(health),
                        object_state::door_sheet(store, at, index),
                    ));
                }
                if close {
                    let sync = nec_proto::inventory::DoorSync {
                        open: false, locked, locked_by_key: by_key, health,
                        was_trying_toggle_locked: false, was_trying_toggle_barricaded: false,
                        last_player: -1, has_parts: false,
                    };
                    changes.doors.push((at, index, sync.encode()));
                }
            }
            changes.planks(self, placed, outside, direction, 1)?;
            if enabled && self.site(outside).is_some() {
                let (offset, dir) = self.story_body_pose(outside, &mut rng);
                pending.push(Placement::Household {
                    house_at: outside,
                    doorway: true,
                    offset,
                    angle: dir as f32 * std::f32::consts::FRAC_PI_4,
                    props: vec!["Base.Pistol".into()],
                });
                break;
            }
            last = Some(at.0);
        }
        let mut bytes = decision(&pending)?;
        bytes[0] = 0;
        Ok((bytes, changes))
    }
}

#[test]
fn bathroom_closes_open_doors_before_boarding_and_syncs_only_changes() {
    let media = nec_game::find_media_dir().unwrap();
    let data = nec_game::GameData::load(&media, "Muldraugh, KY").unwrap();
    let world = &data.world;
    let mut game = Game::new(data.inventory(Box::new(nec_persist::MemoryStore::new()), 17));
    game.set_world(world.clone());
    let at = (3582, 11111, 0);
    let id = world.building_id_at(at.0, at.1, 0).unwrap();
    let sq = world.square(at.0, at.1, 0).unwrap();
    let index = sq
        .sprites
        .iter()
        .position(|&s| matches!(world.tiles().class_of(s), Some(ObjectClass::Door(_))))
        .unwrap() as i16;
    // A house can be generated from a neighbouring chunk before the door's
    // own baseline. Check the actual pre-story rolls from the live comparison.
    game.sandbox.survivor_house_chance = 2;
    game.sandbox.time_since_apocalypse = 7;
    game.zombie_seed = 52683500;
    for (site, open) in [(at, true), ((5368, 5942, 0), false), ((7703, 10147, 0), true)] {
        let square = world.square(site.0, site.1, site.2).unwrap();
        let (slot, door) = square.sprites.iter().enumerate().find_map(|(slot, &sprite)| {
            match world.tiles().class_of(sprite) {
                Some(ObjectClass::Door(door)) => Some((slot as i16, door)),
                _ => None,
            }
        }).unwrap();
        let state = game.prepare_building_door(world, site, slot, door).unwrap().unwrap();
        assert_eq!(state.0, open, "initial bathroom door at {site:?}");
    }
    let mut placed = StashFurniture::default();
    let mut records = vec![];
    game.locked_bathroom(
        world,
        id,
        &world.building_rooms(id),
        &mut placed,
        &mut records,
    )
    .unwrap();
    game.inventory.apply_item_edits(&[], records).unwrap();
    assert!(
        !object_state::door_of(game.inventory.store(), at, index)
            .unwrap()
            .0
    );

    game.positions.insert(1, (3581., 11111., 0.));
    game.animal_chunk(1, at.0 / 8, at.1 / 8);
    for open in [true, false] {
        let state = (open, false, false, -1);
        let write = object_state::door_with_sheet(at, index, state, Some(430), 0);
        game.inventory.apply_item_edits(&[], vec![write]).unwrap();
        let mut placed = StashFurniture::default();
        game.outbox.clear();
        let mut records = vec![];
        let (_, changes) = game
            .locked_bathroom(
                world,
                id,
                &world.building_rooms(id),
                &mut placed,
                &mut records,
            )
            .unwrap();
        assert!(placed.squares.contains_key(&(3581, 11111, 0)));
        assert_eq!(records.len(), usize::from(open));
        game.inventory.apply_item_edits(&[], records).unwrap();
        changes.publish(&mut game);
        assert_eq!(object_state::door_of(game.inventory.store(), at, index),
            Some((false, false, false, -1)));
        assert_eq!(object_state::door_health_of(game.inventory.store(), at, index), Some(430));
        assert_eq!(game.outbox.iter()
            .filter(|m| m.kind == nec_proto::PacketType::SyncIsoObject).count(), usize::from(open));
    }
}

#[test]
fn bathroom_board_and_body_are_on_the_hall_side() {
    let media = nec_game::find_media_dir().unwrap();
    let data = nec_game::GameData::load(&media, "Muldraugh, KY").unwrap();
    let world = &data.world;
    let mut game = Game::new(data.inventory(Box::new(nec_persist::MemoryStore::new()), 17));
    game.set_world(world.clone());
    game.set_outfits(data.outfit_items.clone(), data.population.table.clone());
    game.live_population = std::sync::Arc::new(data.population.clone());
    let mut seen = 0;
    for (x, y) in [(6714, 5491), (8794, 11601), (12134, 2979), (12263, 3269)] {
        let id = world.building_id_at(x, y, 0).unwrap();
        let rooms = world.building_rooms(id);
        let mut placed = StashFurniture::default();
        let (bytes, _) = game
            .locked_bathroom(world, id, &rooms, &mut placed, &mut vec![])
            .unwrap();
        if placed.squares.is_empty() {
            continue;
        }
        let pending: Vec<Placement> = serde_json::from_slice(&bytes[1..]).unwrap();
        let Some(Placement::Household { house_at: at, .. }) = pending.last() else {
            panic!()
        };
        assert!(placed.squares[at].iter().any(|o| matches!(
            o.form,
            Form::Barricade {
                planks: [1000, 0, 0, 0],
                ..
            }
        )));
        assert_ne!(
            world.square(at.0, at.1, at.2).unwrap().room.as_deref(),
            Some("bathroom")
        );
        let start = game.next_zombie_id;
        game.finish_story_bodies(id, "bath-test", &bytes).unwrap();
        assert_eq!(game.inventory.corpses_on(at.0, at.1, at.2), 1);
        assert_eq!(game.next_zombie_id, start + 1);
        let actor = game.zombies.packet(start + 1).unwrap();
        assert_eq!(
            world
                .square(actor.x as i32, actor.y as i32, actor.z.unwrap_or(0) as i32)
                .unwrap()
                .room
                .as_deref(),
            Some("bathroom")
        );
        seen += 1;
    }
    assert!(seen >= 2);
}
