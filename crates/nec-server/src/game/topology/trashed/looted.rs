//! RBLooted runs after the independent forced-story pass. Only inventory
//! already present when the final server cell arrives is subject to removal.
use super::*;
use nec_game::loot::Rng;
use nec_proto::{inventory::DoorSync, timed_action::ObjectRef};
use nec_world::{Room, WorldMap};

impl Game {
    pub(in crate::game) fn loot_house(
        &mut self,
        world: &WorldMap,
        rooms: &[(usize, Room)],
        (a, b, c, d): (i32, i32, i32, i32),
        records: Vec<StoreWrite>,
        rng: &mut Rng,
    ) -> io::Result<()> {
        self.loot_scene(world, rooms, (a, b, c, d), records, rng, false)
    }

    pub(super) fn loot_scene(
        &mut self,
        world: &WorldMap,
        rooms: &[(usize, Room)],
        (a, b, c, d): (i32, i32, i32, i32),
        mut records: Vec<StoreWrite>,
        rng: &mut Rng,
        raid: bool,
    ) -> io::Result<()> {
        let mut boards = crate::game::stashes::boards::Changes::default();
        let mut placed = crate::game::stashes::StashFurniture::default();
        let mut sites = Vec::new();
        let mut doors = BTreeMap::new();
        let mut destroy = BTreeSet::new();
        let mut updates = Vec::new();
        let mut edits = Vec::new();
        let mut offsets = HashMap::new();
        let mut removals = Vec::new();
        let err = |e| io::Error::other(format!("RBLooted: {e:?}"));
        for cx in (a - 1).div_euclid(8)..=(c + 1).div_euclid(8) {
            for cy in (b - 1).div_euclid(8)..=(d + 1).div_euclid(8) {
                let Some(chunk) = world.chunk(cx, cy) else {
                    continue;
                };
                for sq in &chunk.squares {
                    let x = cx * 8 + i32::from(sq.x);
                    let y = cy * 8 + i32::from(sq.y);
                    let z = sq.z;
                    let at = (x, y, z);
                    if !(a - 1..=c + 1).contains(&x)
                        || !(b - 1..=d + 1).contains(&y)
                        || !(-32..31).contains(&z)
                    {
                        continue;
                    }
                    for (i, &sprite) in sq.sprites.iter().enumerate() {
                        let index = i as i16;
                        if world.tiles().containers_of(sprite).is_some() {
                            sites.push((x, y, z, index));
                        }
                        match world.tiles().class_of(sprite) {
                            Some(ObjectClass::Window(window))
                                if (if raid {
                                    rng.below(100) <= 85
                                } else {
                                    rng.below(100) >= 85
                                }) && window.authored_damage(sprite).is_none() =>
                            {
                                // smashWindow(true,false) leaves locks and floor intact.
                                let mut state =
                                    self.authored_window_state(at, index, window.perma_locked);
                                if state.destroyed {
                                    continue;
                                }
                                if object_state::window_sync_of(self.inventory.store(), at, index)
                                    .is_none()
                                {
                                    state.locked = self.aperture_rng(at, index).below(100)
                                        < window_lock_chance(self.sandbox.locked_houses);
                                }
                                if raid && z == 0 {
                                    let sides = crate::game::topology::barricades::aperture_sides(
                                        at,
                                        window.north,
                                    );
                                    let outer = sq.room.is_none();
                                    let (outside, _) = sides[usize::from(!outer)];
                                    if world
                                        .square(outside.0, outside.1, z)
                                        .is_some_and(|s| s.room.is_none())
                                    {
                                        let (site, side) = sides[usize::from(outer)];
                                        let count = rng.below(4) as usize;
                                        boards.raid_barricade(self, &mut placed, site, side, count)?;
                                    }
                                }
                                state.destroyed = true;
                                records.push(object_state::window_sync_write(at, index, &state));
                                updates.push((at, index, state.encode()));
                            }
                            Some(ObjectClass::Door(door)) => {
                                let first = world.building_id_at(x, y, z);
                                let other = world.building_id_at(
                                    x - i32::from(!door.north),
                                    y - i32::from(door.north),
                                    z,
                                );
                                doors.insert((at, index), door.clone());
                                if (!raid && first.is_some() == other.is_some())
                                    || (if raid {
                                        rng.below(100) > 85
                                    } else {
                                        rng.below(100) < 85
                                    })
                                    || self.aperture_is_barricaded(at, door.north)
                                {
                                    continue;
                                }
                                destroy.insert((at, index));
                                let origin = ObjectRef {
                                    x,
                                    y,
                                    z: z as i8,
                                    index,
                                };
                                let parts = match door.kind {
                                    DoorKind::Garage => self.garage_door_parts(origin, door),
                                    DoorKind::Double => self
                                        .attached_double_door_panel(origin, door)
                                        .into_iter()
                                        .collect(),
                                    DoorKind::Plain => Vec::new(),
                                };
                                for (part, tile) in parts {
                                    let key = ((part.x, part.y, i32::from(part.z)), part.index);
                                    destroy.insert(key);
                                    doors.insert(key, tile);
                                }
                            }
                            _ => {}
                        }
                    }
                }
            }
        }
        let last = self.last_story_cell(rooms);
        let earlier: Vec<_> = sites
            .iter()
            .copied()
            .filter(|&(x, y, _, _)| Some((x.div_euclid(64), y.div_euclid(64))) != last)
            .collect();
        self.inventory.explore_map_storage(&earlier).map_err(err)?;
        let mut explored = Vec::new();
        for (x, y, z, index) in sites {
            let slots = self
                .inventory
                .object_containers(x, y, z, index)
                .map_err(err)?;
            for (slot, data) in slots
                .into_iter()
                .take(if raid { 1 } else { usize::MAX })
                .enumerate()
            {
                let container = ContainerId::ObjectContainer {
                    x,
                    y,
                    z: z as i8,
                    index,
                    container_index: slot as i16,
                };
                let start = edits.len();
                for item in data.items {
                    if rng.below(100) < 80 {
                        edits.push(ItemEdit {
                            container: container.clone(),
                            remove: Some(item.id()),
                            insert: None,
                        });
                    }
                }
                if raid || edits.len() != start {
                    explored.push(container)
                }
            }
        }
        // Keep pre-removal indices for the transaction and retained-client packets.
        for ((at @ (x, y, z), index), door) in doors.into_iter().rev() {
            let (open, locked, by_key, mut key) =
                object_state::door_of(self.inventory.store(), at, index)
                    .unwrap_or_else(|| self.initial_door_state(at, index, &door, false));
            if key == -1 {
                let first = world.building_id_at(x, y, z);
                let other =
                    world.building_id_at(x - i32::from(!door.north), y - i32::from(door.north), z);
                if let Some(owner) = door_building(first, other, door.force_locked) {
                    key = nec_game::building_keys::lock_id(
                        self.inventory.store_mut(),
                        owner,
                        self.zombie_seed,
                    )?;
                }
            }
            if destroy.contains(&(at, index)) {
                let site = world
                    .square(x, y, z)
                    .ok_or_else(|| io::Error::other("missing looted door"))?;
                let sprite = site.sprites[index as usize];
                let removal = self
                    .stage_authored_removal(
                        at,
                        index,
                        site.legacy_object_index(index as usize),
                        sprite,
                        &site.sprites,
                    )
                    .map_err(err)?;
                if door.kind != DoorKind::Garage {
                    let drops = self.authored_door_salvage(key, door.closed_sprite);
                    for item in &drops {
                        offsets.insert(
                            item.id(),
                            (
                                rng.below(100) as f32 / 100.,
                                rng.below(100) as f32 / 100.,
                                0.,
                            ),
                        );
                    }
                    self.append_topology_drops(at, 0, &drops, &mut edits)
                        .map_err(io::Error::other)?;
                }
                records.extend(removal.writes);
                removals.push((at, index, removal.object, removal.laundry));
            } else {
                // IsoDoor.setLocked(false) leaves lockedByKey unchanged.
                let health = object_state::door_health_of(self.inventory.store(), at, index)
                    .unwrap_or(door.health);
                records.push(object_state::door_with_sheet(
                    at,
                    index,
                    (open, false, by_key, key),
                    Some(health),
                    object_state::door_flags(self.inventory.store(), at, index),
                ));
                if locked {
                    updates.push((
                        at,
                        index,
                        DoorSync {
                            open,
                            locked: false,
                            locked_by_key: by_key,
                            was_trying_toggle_locked: false,
                            was_trying_toggle_barricaded: false,
                            health,
                            last_player: -1,
                            has_parts: false,
                        }
                        .encode(),
                    ));
                }
            }
        }
        self.commit_topology_records(
            placed.squares.into_iter().collect(),
            &edits,
            records,
            None,
            |inv, writes, _| inv.commit_debris(&explored, &edits, writes, &offsets),
        )
        .map_err(io::Error::other)?;
        boards.publish(self);
        self.publish_story_edits(&edits, &offsets);
        self.publish_stash_storage(&edits);
        for (at @ (x, y, z), index, body) in updates {
            let packet = SyncIsoObject {
                class_id: nec_proto::map_object::CLASS_DOOR,
                x,
                y,
                z,
                index: index as i8,
                exist: 1,
                state: 0,
                body,
            };
            self.announce_streamed_floor_item(at, PacketType::SyncIsoObject, packet.encode());
        }
        for (at, index, object, laundry) in removals {
            self.finish_authored_removal(object, laundry);
            self.announce_streamed_floor_item(
                at,
                PacketType::RemoveItemFromSquare,
                nec_proto::inventory::encode_remove_item_from_square(at.0, at.1, at.2 as i8, index),
            );
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::game::special_buildings::Story;

    #[test]
    fn looted_house_validates_current_sandbox_after_the_draw() {
        let media = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
        let data = nec_game::GameData::load(&media, "Muldraugh, KY").unwrap();
        let world = &data.world;
        let mut game =
            Game::new(data.inventory(Box::new(nec_persist::MemoryStore::new()), 52649515));
        game.set_world(world.clone());
        game.set_zombie_seed(52649515);
        game.sandbox.survivor_house_chance = 7;
        game.sandbox.maximum_looted = 1;
        let id = world.building_id_at(7918, 11453, 0).unwrap();
        let rooms = world.building_rooms(id);
        let bounds = world.building_bounds(id).unwrap();
        let count = rooms
            .iter()
            .filter(|(_, r)| !r.name.eq_ignore_ascii_case("emptyoutside"))
            .count() as u8;
        assert_eq!(game.house_roll(id).0, Story::Looted);
        game.positions.insert(1, (7898., 11453., 0.));
        for (marker, chance, limit) in [
            ("disabled", 0, count),
            ("oversized", 1, count - 1),
            ("allowed", 1, count),
        ] {
            game.sandbox.maximum_looted = chance;
            game.sandbox.maximum_looted_building_rooms = limit;
            game.prepare_special_building(world, id, &rooms, bounds, marker)
                .unwrap();
            assert_eq!(game.inventory.store().meta(marker).unwrap(), [0]);
            assert_eq!(
                game.inventory
                    .store()
                    .get(&Game::building_alarm_key(id))
                    .is_some(),
                marker == "allowed"
            );
        }
    }

    #[test]
    fn matched_looted_houses_keep_surviving_slots_and_clear_only_ordinary_locks() {
        let media = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
        let data = nec_game::GameData::load(&media, "Muldraugh, KY").unwrap();
        let world = &data.world;
        let mut game =
            Game::new(data.inventory(Box::new(nec_persist::MemoryStore::new()), 52649515));
        game.set_world(world.clone());
        game.set_zombie_seed(52649515);
        game.sandbox.maximum_looted = 1;
        game.sandbox.days_until_maximum_looted = 0;
        game.sandbox.survivor_house_chance = 7;
        let site = (7922, 11456, 0, 1);
        let read = |g: &mut Game| {
            g.inventory
                .object_containers(site.0, site.1, site.2, site.3)
                .unwrap()
        };
        let paper = game.inventory.catalog().lookup("Base.ToiletPaper").unwrap();
        let mut additions = Vec::new();
        for slot in 0..2 {
            for _ in 0..25 {
                let uid = game.inventory.allocate_container_id();
                additions.push(ItemEdit {
                    container: ContainerId::ObjectContainer {
                        x: site.0,
                        y: site.1,
                        z: 0,
                        index: site.3,
                        container_index: slot,
                    },
                    remove: None,
                    insert: Some(game.inventory.build_item(paper, uid).unwrap()),
                });
            }
        }
        game.inventory
            .commit_story_storage(&additions, vec![])
            .unwrap();
        let before = read(&mut game);
        let mut removed = 0;
        let mut retained_key = 0;
        let mut broken = 0;
        for (x, y) in [
            (7918, 11453),
            (8450, 11550),
            (10680, 10246),
            (10888, 9493),
            (10879, 10003),
            (9788, 7837),
        ] {
            let id = world.building_id_at(x, y, 0).unwrap();
            let (a, b, c, d) = world.building_bounds(id).unwrap();
            game.positions.insert(1, ((x - 20) as f32, y as f32, 0.));
            assert_eq!(game.house_roll(id).0, Story::Looted, "{id:?}");
            let mut doors = Vec::new();
            let mut windows = Vec::new();
            for xx in a - 1..=c + 1 {
                for yy in b - 1..=d + 1 {
                    let Some(sq) = world.square(xx, yy, 0) else {
                        continue;
                    };
                    for (i, &sprite) in sq.sprites.iter().enumerate() {
                        match world.tiles().class_of(sprite) {
                            Some(ObjectClass::Door(door)) => {
                                doors.push(((xx, yy, 0), i as i16, door.clone()))
                            }
                            Some(ObjectClass::Window(_)) => windows.push(((xx, yy, 0), i as i16)),
                            _ => {}
                        }
                    }
                }
            }
            game.prepare_trashed_building(id, (x, y, 0)).unwrap();
            let key = format!("story:trashed:{}:{}:{}", id.cell.0, id.cell.1, id.index);
            assert_eq!(game.inventory.store().meta(&key).unwrap(), [0], "{id:?}");
            assert_eq!(
                game.inventory
                    .store()
                    .get(&Game::building_alarm_key(id))
                    .unwrap(),
                [1]
            );
            for (at, i, tile) in doors {
                let Some((open, lock, by_key, _)) =
                    object_state::door_of(game.inventory.store(), at, i)
                else {
                    removed += 1;
                    continue;
                };
                let initial = game.initial_door_state(at, i, &tile, false);
                assert_eq!((open, lock, by_key), (initial.0, false, initial.2));
                retained_key += usize::from(by_key);
            }
            for (at, i) in windows {
                if object_state::window_sync_of(game.inventory.store(), at, i)
                    .is_some_and(|s| s.destroyed)
                {
                    broken += 1;
                }
            }
            let after = read(&mut game);
            for (old, new) in before.iter().zip(&after) {
                assert!(new.explored && !new.items.is_empty() && new.items.len() < old.items.len());
                assert!(new
                    .items
                    .iter()
                    .all(|i| old.items.iter().any(|o| o.id() == i.id())));
            }
            game.prepare_trashed_building(id, (x, y, 0)).unwrap();
            assert_eq!(
                after.iter().map(|s| s.encode()).collect::<Vec<_>>(),
                read(&mut game)
                    .iter()
                    .map(|s| s.encode())
                    .collect::<Vec<_>>()
            );
        }
        assert!(
            removed > 0 && retained_key > 0 && broken > 0,
            "{removed} {retained_key} {broken}"
        );
    }
}
