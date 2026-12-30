//! RBTrashed is independent of the survivor-house lottery. Commit the
//! building decision, map edits and ordinary floor debris before streaming.
mod bodies;
mod children;
mod litter;
mod looted;
mod storage;
use super::*;
use crate::game::building_keys::{door_building, room_visit, window_lock_chance};
use nec_game::object_state;
use nec_world::{Chunk, DoorKind, ObjectClass};

fn factor(z: i32, chance: u32) -> u32 {
    (40 + chance).min(90) / (1 + z.min(0).unsigned_abs())
}

fn destroyed(z: i32, locked: bool, chance: u32, roll: u32) -> bool {
    (z == 0 && locked) || roll <= factor(z, chance)
}

// RBTrashed forces locked exterior ground windows to break. Intact indoor
// ground windows instead lose their ordinary lock.
fn trash_window(z: i32, exterior: bool, locked: bool, chance: u32, roll: u32) -> (bool, bool) {
    let broken = destroyed(z, exterior && locked, chance, roll);
    (broken, locked && (broken || z != 0))
}

impl Game {
    pub(in crate::game) fn child_rooms(
        &self,
        world: &nec_world::WorldMap,
        id: nec_world::BuildingId,
    ) -> HashSet<usize> {
        children::exclusions(self, world, id)
    }

    pub fn prepare_trashed_apertures(&mut self, wx: i32, wy: i32, chunk: &Chunk) -> io::Result<()> {
        if self.positions.is_empty() {
            self.note_prejoin_chunk(wx, wy);
            return Ok(());
        }
        let Some(world) = self.map.clone() else {
            return Ok(());
        };
        let mut seen = HashSet::new();
        for sq in &chunk.squares {
            if sq.room.is_none() {
                continue;
            }
            let (x, y) = (wx * 8 + i32::from(sq.x), wy * 8 + i32::from(sq.y));
            let Some(id) = world.building_id_at(x, y, sq.z) else {
                continue;
            };
            if !seen.insert(id) {
                continue;
            }
            self.prepare_trashed_building(id, (x, y, sq.z))?;
        }
        Ok(())
    }

    pub(in crate::game) fn prepare_trashed_building(
        &mut self,
        id: nec_world::BuildingId,
        at: At,
    ) -> io::Result<()> {
        let Some(world) = self.map.clone() else {
            return Ok(());
        };
        let (x, y, z) = at;
        self.process_building_stashes(id, at)?;
        let marker = format!("story:trashed:{}:{}:{}", id.cell.0, id.cell.1, id.index);
        if let Some(decision) = self.inventory.store().try_meta(&marker)? {
            return self.finish_story_bodies(id, &marker, &decision);
        }
        let rooms = world.building_rooms(id);
        if !self.story_fully_loaded(&rooms) {
            return Ok(());
        }
        let Some((a, b, c, d)) = world.building_bounds_at(x, y, z) else {
            return Ok(());
        };
        // IsoChunk retires unclaimed targets after pending reads and before
        // ChunkLoaded asks the shop and other building stories for eligibility.
        self.inventory.retire_streamed_stashes((a, b, c, d))?;
        self.prepare_named_stories(&world, id, &rooms)?;
        self.prepare_looted_shop(&world, id, &rooms, (a, b, c, d))?;
        self.prepare_club(&world, id, &rooms, (a, b, c, d))?;
        let chance = self.sandbox.looted_chance(self.world_age, false);
        let selected = chance > 0
            && !self.loaded_before_join(&rooms)
            && rooms
                .iter()
                .filter(|(_, r)| !r.name.eq_ignore_ascii_case("emptyoutside"))
                .count()
                <= usize::from(self.sandbox.maximum_looted_building_rooms).min(500)
            && {
                let cutoff = self.sandbox.looted_chance(self.world_age, self.rich_at(a, b));
                // RBTrashed is both always-do and weighted. A second validation
                // has its own roll, never a second application of the scene.
                self.aperture_rng((a, b, 0), 0x6a00).below(100) <= cutoff
                    || (self.house_roll(id).0 == crate::game::special_buildings::Story::Trashed
                        && self.aperture_rng((a, b, 0), 0x6a01).below(100) <= cutoff)
            }
            && !self.is_stash_building(&world, (a, b, c, d))?
            && !self.is_registered_spawn_building(id)
            && !self.positions.values().any(|&(px, py, pz)| {
                world.building_id_at(px.floor() as i32, py.floor() as i32, pz.floor() as i32)
                    == Some(id)
            })
            && !rooms.iter().any(|(i, _)| {
                self.inventory
                    .store()
                    .meta(&room_visit(id.cell, *i))
                    .is_some()
            });
        if !selected {
            return self.prepare_special_building(&world, id, &rooms, (a, b, c, d), &marker);
        }
        // RBTrashed finishes by exploring the selected building and
        // clearing its alarm, even when the roll left no physical debris.
        let mut records = vec![StoreWrite::put(Self::building_alarm_key(id), vec![1])];
        for (index, room) in &rooms {
            if !room.name.eq_ignore_ascii_case("emptyoutside") {
                records.push(StoreWrite::put(
                    Key::Meta(room_visit(id.cell, *index)),
                    vec![1],
                ));
            }
        }
        let mut edits = Vec::new();
        let mut offsets = HashMap::new();
        let mut removals = Vec::new();
        let mut glass = BTreeMap::new();
        let mut litter = Vec::new();
        let mut exterior = Vec::new();
        let mut panes = BTreeMap::new();
        let bars = ["location_shop_mall_01_18", "location_shop_mall_01_19"]
            .map(|name| world.tiles().sprite_id(name));
        let mut first_bar = None;
        // The story scans the selected definition's rectangular footprint on
        // every level. A basement can affect another building upstairs, but
        // its contents scatter into rooms of the actual source building.
        let mut protected = HashMap::new();
        let mut storage = BTreeMap::<_, storage::Storage>::new();
        for cx in (a - 1).div_euclid(8)..=(c + 1).div_euclid(8) {
            for cy in (b - 1).div_euclid(8)..=(d + 1).div_euclid(8) {
                let Some(part) = world.chunk(cx, cy) else {
                    continue;
                };
                for site in &part.squares {
                    let at = (
                        cx * 8 + i32::from(site.x),
                        cy * 8 + i32::from(site.y),
                        site.z,
                    );
                    if !(a - 1..=c + 1).contains(&at.0)
                        || !(b - 1..=d + 1).contains(&at.1)
                        || site.room.is_none() && site.z != 0
                        || self.services.has_safehouse_at(at.0, at.1)
                    {
                        continue;
                    }
                    if site.room.is_none() && at.2 == 0 {
                        exterior.push(at);
                    }
                    if let Some(owner) = world.building_id_at(at.0, at.1, at.2) {
                        let rooms = protected
                            .entry(owner)
                            .or_insert_with(|| children::exclusions(self, &world, owner));
                        if !rooms.is_empty()
                            && world
                                .room_id_at(at.0, at.1, at.2)
                                .is_some_and(|(_, room)| rooms.contains(&room))
                        {
                            continue;
                        }
                        storage
                            .entry((owner.cell, owner.index))
                            .or_default()
                            .observe(self, &world, at, site);
                    }
                    if let Some(sprite) =
                        self.litter_candidate(&world, at, site.room.is_some(), id, chance)
                    {
                        litter.push((at, sprite));
                    }
                    for (i, &sprite) in site.sprites.iter().enumerate().rev() {
                        let index = i as i16;
                        // Stock iterates x, then y, then ascending object index.
                        // Chunk traversal and reverse removal order differ.
                        if at.2 == 0 && site.room.is_some() && bars.contains(&Some(sprite)) {
                            let candidate = (at, i);
                            if first_bar.is_none_or(|old| candidate < old) {
                                first_bar = Some(candidate);
                            }
                        }
                        if let Some(ObjectClass::Window(window)) = world.tiles().class_of(sprite) {
                            let (x, y, z) = at;
                            let other = if window.north {
                                (x, y - 1, z)
                            } else {
                                (x - 1, y, z)
                            };
                            // A neighbouring chunk may already have initialized
                            // this pane before the last story cell arrived.
                            let prior =
                                object_state::window_sync_of(self.inventory.store(), at, index);
                            if prior.is_none() && window.authored_damage(sprite).is_some() {
                                // CellLoader initializes this pane from the variant.
                                // It is already broken before the story pass.
                                continue;
                            }
                            let locked = if let Some(pane) = &prior {
                                if pane.open
                                    || pane.destroyed
                                    || pane.glass_removed
                                    || pane.health != nec_game::map_objects::WINDOW_HEALTH
                                {
                                    continue;
                                }
                                pane.locked
                            } else {
                                self.aperture_rng(at, index).below(100)
                                    < window_lock_chance(self.sandbox.locked_houses)
                            };
                            let mut rng = self.aperture_rng(at, index ^ 0x6200);
                            let (smashed, locked) = trash_window(
                                z,
                                site.room.is_none(),
                                locked,
                                chance,
                                rng.below(100),
                            );
                            if smashed {
                                let square = if rng.below(2) == 0 { at } else { other };
                                if !glass.contains_key(&square) {
                                    if let Some(next) = self
                                        .next_object_id()
                                        .and_then(|n| n.checked_add(glass.len() as i32))
                                    {
                                        if let Some(shards) =
                                            self.broken_glass_with_id(square, next)
                                        {
                                            let mut rows = self.objects_on_site(square);
                                            rows.push(shards);
                                            glass.insert(square, rows);
                                        }
                                    }
                                }
                            }
                            let state = WindowSync {
                                open: false,
                                destroyed: smashed,
                                locked,
                                perma_locked: window.perma_locked,
                                glass_removed: false,
                                health: nec_game::map_objects::WINDOW_HEALTH,
                            };
                            panes.insert((at, index), (prior, state));
                            continue;
                        }
                        let Some(ObjectClass::Door(door)) = world.tiles().class_of(sprite) else {
                            continue;
                        };
                        let garage = door.kind == DoorKind::Garage;
                        if door.kind == DoorKind::Double
                            || door.open
                            || !garage && self.aperture_is_barricaded(at, door.north)
                            || object_state::door_of(self.inventory.store(), at, index).is_some()
                        {
                            continue;
                        }
                        let (x, y, z) = at;
                        let opposite = if door.north {
                            world.building_id_at(x, y - 1, z)
                        } else {
                            world.building_id_at(x - 1, y, z)
                        };
                        let first = world.building_id_at(x, y, z);
                        let key = if let Some(building) =
                            door_building(first, opposite, door.force_locked)
                        {
                            nec_game::building_keys::lock_id(
                                self.inventory.store_mut(),
                                building,
                                self.zombie_seed,
                            )?
                        } else {
                            -1
                        };
                        let (_, locked, _, _) = self.initial_door_state(at, index, door, false);
                        let mut rng = self.aperture_rng(at, index ^ 0x6100);
                        if garage && !locked {
                            continue;
                        }
                        if !garage && !destroyed(z, locked, chance, rng.below(200)) {
                            let opened = rng.below(10) <= factor(z, chance);
                            records.push(object_state::door_with_sheet(
                                at,
                                index,
                                (opened, false, false, key),
                                Some(door.health),
                                object_state::door_flags(self.inventory.store(), at, index),
                            ));
                            continue;
                        }
                        let removal = self
                            .stage_authored_removal(
                                at,
                                index,
                                site.legacy_object_index(i),
                                sprite,
                                &site.sprites,
                            )
                            .map_err(|e| io::Error::other(format!("{e:?}")))?;
                        let drops = if garage {
                            Vec::new()
                        } else {
                            self.authored_door_salvage(key, door.closed_sprite)
                        };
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
                        records.extend(removal.writes);
                        removals.push((removal.object, removal.laundry));
                    }
                }
            }
        }
        if let Some((at, i)) = first_bar {
            let site = world
                .square(at.0, at.1, at.2)
                .ok_or_else(|| io::Error::other("missing bar square"))?;
            let removal = self
                .stage_authored_removal(
                    at,
                    i as i16,
                    site.legacy_object_index(i),
                    site.sprites[i],
                    &site.sprites,
                )
                .map_err(|e| io::Error::other(format!("{e:?}")))?;
            records.extend(removal.writes);
            removals.push((removal.object, removal.laundry));
            // Use the pre-removal index until MapStore commits. The forced
            // smash does not roll a second batch of floor glass.
            if let Some((slot, window)) =
                site.sprites.iter().enumerate().find_map(|(slot, &sprite)| {
                    match world.tiles().class_of(sprite) {
                        Some(ObjectClass::Window(w)) => Some((slot as i16, w)),
                        _ => None,
                    }
                })
            {
                let (_, pane) = panes.entry((at, slot)).or_insert_with(|| {
                    let mut prior = self.authored_window_state(at, slot, window.perma_locked);
                    if let Some(removed) = window.authored_damage(site.sprites[slot as usize]) {
                        if object_state::window_sync_of(self.inventory.store(), at, slot).is_none() {
                            prior.destroyed = true;
                            prior.glass_removed = removed;
                        }
                    }
                    (Some(prior), prior)
                });
                pane.destroyed = true;
            }
        }
        let mut changed_panes = Vec::new();
        for ((at, index), (prior, state)) in panes {
            if prior.is_some_and(|p| p != state) {
                changed_panes.push((at, index, state.encode()));
            }
            records.push(object_state::window_sync_write(at, index, &state));
        }
        let mut decision = Vec::new();
        let added = world.with_square_reads(|| self.stage_litter(&world, litter, &mut glass));
        world.with_square_reads(|| {
            let mut explored = Vec::new();
            for ((cell, index), mut group) in storage {
                let owner = nec_world::BuildingId { cell, index };
                if owner != id {
                    group.collect_destinations(self, &world, owner);
                }
                explored.extend(group.apply(self, &rooms, chance, &mut edits, &mut offsets)?);
            }
            decision = self.plan_story_bodies(id, &rooms, chance, exterior, &glass, &edits)?;
            records.push(StoreWrite::put(Key::Meta(marker.clone()), decision.clone()));
            self.commit_topology_records(
                glass.into_iter().collect(),
                &edits,
                records,
                None,
                |inventory, writes, coverage| {
                    debug_assert!(coverage.is_none());
                    inventory.commit_debris(&explored, &edits, writes, &offsets)
                },
            )
            .map_err(io::Error::other)
        })?;
        // The client keeps overlapping chunks across a position change.
        // Publish only previously initialized panes, after the durable write.
        for ((x, y, z), index, body) in changed_panes {
            let packet = SyncIsoObject {
                class_id: nec_proto::map_object::CLASS_WINDOW,
                x,
                y,
                z,
                index: index as i8,
                exist: 1,
                state: 0,
                body,
            };
            self.announce_m8_square((x, y, z), PacketType::SyncIsoObject, packet.encode());
        }
        if let Some((at, i)) = first_bar {
            self.announce_streamed_floor_item(
                at,
                PacketType::RemoveItemFromSquare,
                nec_proto::inventory::encode_remove_item_from_square(at.0, at.1, 0, i as i16),
            );
        }
        for (object, laundry) in removals {
            self.finish_authored_removal(object, laundry);
        }
        self.publish_litter(added);
        world.with_square_reads(|| self.publish_story_edits(&edits, &offsets));
        self.finish_story_bodies(id, &marker, &decision)
    }

    // Chunks already on screen won't get another baseline when the final
    // cell unlocks this story. New streams receive the committed state.
    pub(in crate::game) fn publish_story_edits(&mut self, edits: &[ItemEdit], offsets: &HashMap<i32, (f32, f32, f32)>) {
        let mut removed = BTreeMap::<_, Vec<i32>>::new();
        let mut floor = BTreeMap::<At, HashSet<i32>>::new();
        for edit in edits {
            match (&edit.container, edit.remove, &edit.insert) {
                (
                    ContainerId::ObjectContainer {
                        x,
                        y,
                        z,
                        index,
                        container_index,
                    },
                    Some(id),
                    _,
                ) => {
                    removed
                        .entry((*x, *y, *z, *index, *container_index))
                        .or_default()
                        .push(id);
                }
                (ContainerId::Floor { x, y, z, .. }, _, Some(item)) => {
                    floor
                        .entry((*x, *y, i32::from(*z)))
                        .or_default()
                        .insert(item.id());
                }
                _ => {}
            }
        }
        for ((x, y, z, index, container_index), ids) in removed {
            let at = (x, y, i32::from(z));
            let container = ContainerId::ObjectContainer {
                x,
                y,
                z,
                index,
                container_index,
            };
            self.announce_streamed_floor_item(
                at,
                PacketType::RemoveInventoryItemFromContainer,
                nec_proto::inventory::encode_remove_items(&container, &ids),
            );
        }
        for (at, added) in floor {
            let (x, y, z) = at;
            if !self.has_streamed_recipient(at) {
                continue;
            }
            let container = ContainerId::Floor {
                x,
                y,
                z: z as i8,
                squares: Vec::new(),
            };
            let Ok(items) = self.inventory.items_in(&container) else {
                continue;
            };
            let Some(prefix) = self.inventory.ground_objects(x, y, z) else {
                continue;
            };
            for (i, item) in items.into_iter().enumerate() {
                if added.contains(&item.id()) {
                    let body = crate::game::ground_add_packet(
                        self.inventory.world_hours(),
                        x,
                        y,
                        z,
                        (prefix + i) as i32,
                        offsets[&item.id()],
                        item,
                    );
                    self.announce_streamed_floor_item(at, PacketType::AddItemToMap, body);
                }
            }
        }
    }
}

#[test]
fn first_ground_bar_uses_stock_order_and_preserves_window_identity() {
    let media = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
    let data = nec_game::GameData::load(&media, "Muldraugh, KY").unwrap();
    let mut game = Game::new(data.inventory(Box::new(nec_persist::MemoryStore::new()), 82));
    let world = &data.world;
    game.set_world(world.clone());
    game.sandbox.maximum_looted = 100;
    game.sandbox.days_until_maximum_looted = 0;
    game.sandbox.maximum_looted_building_rooms = 50;
    let bars = ["location_shop_mall_01_18", "location_shop_mall_01_19"]
        .map(|s| world.tiles().sprite_id(s).unwrap());
    for (x, y, other, window) in [
        (10606, 10345, (10608, 10344), true),
        (3111, 12071, (3114, 12071), true),
        (8041, 11437, (8041, 11438), false),
    ] {
        let at = (x, y, 0);
        let id = world.building_id_at(x, y, 0).unwrap();
        game.positions
            .insert(1, ((x - 8) as f32, (y - 6) as f32, 0.));
        let before = world.square(x, y, 0).unwrap();
        let bar = before
            .sprites
            .iter()
            .position(|s| bars.contains(s))
            .unwrap();
        let pane = before
            .sprites
            .iter()
            .position(|s| matches!(world.tiles().class_of(*s), Some(ObjectClass::Window(_))));
        assert_eq!(pane.is_some(), window, "{at:?}");
        if let Some(slot) = pane {
            // Force a pane which the ordinary damage pass would preserve.
            let prior = WindowSync {
                open: false,
                locked: false,
                perma_locked: false,
                health: 7,
                destroyed: false,
                glass_removed: false,
            };
            object_state::set_window_sync(game.inventory.store_mut(), at, slot as i16, &prior)
                .unwrap();
        }
        game.animal_chunk(1, x / 8, y / 8);
        game.outbox.clear();
        game.prepare_trashed_building(id, at).unwrap();
        let after = world.square(x, y, 0).unwrap();
        let mut expected = before.sprites.clone();
        expected.remove(bar);
        assert_eq!(after.sprites, expected, "{at:?}");
        assert!(game
            .outbox
            .iter()
            .any(|m| m.kind == PacketType::RemoveItemFromSquare
                && m.payload
                    == nec_proto::inventory::encode_remove_item_from_square(x, y, 0, bar as i16)));
        if let Some(slot) = pane {
            let new = after
                .live_object_index(before.legacy_object_index(slot))
                .unwrap();
            let state =
                object_state::window_sync_of(game.inventory.store(), at, new as i16).unwrap();
            assert!(state.destroyed);
            assert_eq!(state.health, 7);
            assert_eq!(after.sprites[new], before.sprites[slot]);
        }
        game.outbox.clear();
        game.prepare_trashed_building(id, at).unwrap();
        assert!(game.outbox.is_empty());
        assert!(world
            .square(other.0, other.1, 0)
            .unwrap()
            .sprites
            .iter()
            .any(|s| bars.contains(s)));
    }
}

#[test]
fn trashed_door_lock_and_damage_thresholds() {
    assert!(destroyed(0, true, 1, 199));
    assert!(!destroyed(1, true, 1, 42));
    assert!(destroyed(0, false, 100, 90));
    assert!(!destroyed(0, false, 200, 91));
    assert!(destroyed(-1, true, 100, 45));
    assert!(!destroyed(-1, true, 100, 46));
}

#[test]
fn stable_generation_records_both_outcomes_and_preserves_debris_on_restream() {
    let media = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
    for (rate, limit, occupied, expected) in [
        (0, 50, false, false),
        (100, 0, false, false),
        (100, 50, true, false),
        (100, 50, false, true),
    ] {
        let data = nec_game::GameData::load(&media, "Muldraugh, KY").unwrap();
        let mut game = Game::new(data.inventory(Box::new(nec_persist::MemoryStore::new()), 82));
        game.set_world(data.world.clone());
        game.positions.insert(
            1,
            if occupied {
                (7090., 9095., 0.)
            } else {
                (7106., 9096., 0.)
            },
        );
        game.sandbox.maximum_looted = rate;
        game.sandbox.days_until_maximum_looted = 0;
        game.sandbox.maximum_looted_building_rooms = limit;
        let (wx, wy) = (7090 / 8, 9095 / 8);
        let chunk = data.world.chunk(wx, wy).unwrap();
        let id = data.world.building_id_at(7090, 9095, 0).unwrap();
        let key = format!("story:trashed:{}:{}:{}", id.cell.0, id.cell.1, id.index);
        game.prepare_trashed_apertures(wx, wy, &chunk).unwrap();
        assert_eq!(
            game.inventory.store().meta(&key).unwrap()[0],
            u8::from(expected)
        );
        let store = game.inventory.store();
        assert_eq!(store.get(&Game::building_alarm_key(id)).is_some(), expected);
        for (index, room) in data.world.building_rooms(id) {
            assert_eq!(
                store.meta(&room_visit(id.cell, index)).is_some(),
                expected && !room.name.eq_ignore_ascii_case("emptyoutside")
            );
        }
        let snapshot = |game: &Game| {
            (wx..=7102 / 8)
                .flat_map(|x| game.inventory.store().floor_squares(x, wy))
                .collect::<Vec<_>>()
        };
        let before = snapshot(&game);
        assert_eq!(!before.is_empty(), expected);
        game.positions.insert(1, (7106., 9096., 0.));
        game.sandbox.maximum_looted = 100;
        game.sandbox.maximum_looted_building_rooms = 50;
        game.prepare_trashed_apertures(wx, wy, &chunk).unwrap();
        assert_eq!(snapshot(&game), before);
    }
}

#[test]
fn window_damage_distinguishes_ground_locks_and_basements() {
    assert_eq!(trash_window(0, true, true, 100, 99), (true, true));
    assert_eq!(trash_window(0, false, true, 100, 99), (false, false));
    assert_eq!(trash_window(0, false, true, 100, 90), (true, true));
    assert_eq!(trash_window(0, true, false, 100, 91), (false, false));
    assert_eq!(trash_window(1, false, true, 100, 91), (false, true));
    assert_eq!(trash_window(-1, false, true, 100, 46), (false, true));
    assert_eq!(trash_window(-1, false, false, 100, 45), (true, false));
}

#[test]
fn rosewood_station_loses_garage_panels_and_keeps_distinct_glass_ids() {
    let media = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
    let data = nec_game::GameData::load(&media, "Muldraugh, KY").unwrap();
    let mut game = Game::new(data.inventory(Box::new(nec_persist::MemoryStore::new()), 82));
    game.set_world(data.world.clone());
    game.positions.insert(1, (8121., 11735., 0.));
    game.sandbox.maximum_looted = 100;
    game.sandbox.days_until_maximum_looted = 0;
    let world = &data.world;
    let (wx, wy) = (8127 / 8, 11730 / 8);
    let chunk = world.chunk(wx, wy).unwrap();
    let mut panels = Vec::new();
    for x in 8120..=8156 {
        for y in 11719..=11751 {
            let at = (x, y, 0);
            let Some(site) = game.site(at) else { continue };
            if site.sprites.iter().any(|&s|matches!(world.tiles().class_of(s),Some(ObjectClass::Door(d)) if d.kind==DoorKind::Garage)){
                panels.push(at);
            }
        }
    }
    assert_eq!(panels.len(), 16);
    game.prepare_trashed_apertures(wx, wy, &chunk).unwrap();
    for at in panels {
        assert!(!game.site(at).unwrap().sprites.iter().any(|&s| matches!(world.tiles().class_of(s),Some(ObjectClass::Door(d)) if d.kind==DoorKind::Garage)),"{at:?}");
        assert!(!game
            .inventory
            .store()
            .floor_squares(at.0 / 8, at.1 / 8)
            .iter()
            .any(|(x, y, z, _)| (*x, *y, *z as i32) == at));
    }
    let glass = |game: &Game| {
        let mut ids = BTreeSet::new();
        for x in 8120..=8152 {
            for y in 11719..=11751 {
                for o in game.object_rows((x, y, 0)) {
                    if matches!(
                        o.form,
                        Form::Fixture {
                            class: CLASS_BROKEN_GLASS,
                            ..
                        }
                    ) {
                        assert!(ids.insert(o.id));
                    }
                }
            }
        }
        ids
    };
    let ids = glass(&game);
    assert!(ids.len() > 1);
    game.prepare_trashed_apertures(wx, wy, &chunk).unwrap();
    assert_eq!(glass(&game), ids);
}

#[cfg(test)]
#[test]
fn weighted_shop_and_trashed_revalidate_only_the_selected_entry() {
    use crate::game::special_buildings::Story;
    use nec_game::population::{ZombieCount, ZombiePopulation};
    let media = nec_game::find_media_dir().unwrap();
    let data = nec_game::GameData::load(&media, "Muldraugh, KY").unwrap();
    let world = &data.world;
    // Cover both draws passing together, a first miss and a second pass,
    // the first value above the cutoff and selection of another entry.
    for (x, y, seed, maximum, stream, cutoff, first, second, selected) in [
        (7337, 8222, 17612, 0, 0x6a62, 2, 0, 1, Story::Shop),
        (7090, 9095, 58, 30, 0x6a00, 30, 21, 29, Story::Trashed),
        (7337, 8222, 562, 0, 0x6a62, 2, 13, 2, Story::Shop),
        (7337, 8222, 3283, 0, 0x6a62, 2, 51, 3, Story::Shop),
        (7337, 8222, 228, 0, 0x6a62, 2, 57, 2, Story::Bank),
        (7090, 9095, 856, 30, 0x6a00, 30, 77, 30, Story::Trashed),
        (7090, 9095, 63, 30, 0x6a00, 30, 87, 31, Story::Trashed),
        (7090, 9095, 655, 30, 0x6a00, 30, 90, 30, Story::Shop),
    ] {
        let id = world.building_id_at(x, y, 0).unwrap();
        let (a, b, _, _) = world.building_bounds(id).unwrap();
        let mut game = Game::new(data.inventory(Box::new(nec_persist::MemoryStore::new()), seed));
        game.set_world(world.clone());
        game.set_zombie_seed(seed);
        game.set_outfits(data.outfit_items.clone(), data.population.table.clone());
        game.live_population = std::sync::Arc::new(data.population.clone());
        game.sandbox.survivor_house_chance = 7;
        game.sandbox.maximum_looted = maximum;
        game.sandbox.maximum_looted_building_rooms = 50;
        game.sandbox.days_until_maximum_looted = 0;
        game.sandbox.zombies = ZombiePopulation::Stock {
            selection: ZombieCount::Normal,
            multiplier: 0.,
        };
        game.positions.insert(1, ((x - 20) as f32, y as f32, 0.));
        assert_eq!(game.house_roll(id).0, selected, "{seed}");
        assert_eq!(game.aperture_rng((a, b, 0), stream).below(100), first);
        assert_eq!(game.aperture_rng((a, b, 0), stream + 1).below(100), second);
        let shop = maximum == 0;
        let branch = if shop { Story::Shop } else { Story::Trashed };
        let expected = first <= cutoff || (second <= cutoff && selected == branch);
        let marker = format!("story:trashed:{}:{}:{}", id.cell.0, id.cell.1, id.index);
        let shop_key = format!("story:shop:{}:{}:{}", id.cell.0, id.cell.1, id.index);
        game.prepare_trashed_building(id, (x, y, 0)).unwrap();
        let store = game.inventory.store();
        assert_eq!(store.get(&Game::building_alarm_key(id)).is_some(), expected, "{seed}");
        assert_eq!(store.meta(&marker).unwrap()[0], u8::from(!shop && expected));
        assert_eq!(store.meta(&shop_key).is_some(), shop && expected);
        let count = game.zombies.len();
        if shop && expected {
            assert!((5..=9).contains(&count));
        }
        let before = game.inventory.floor_items_in_chunk(x / 8, y / 8);
        game.prepare_trashed_building(id, (x, y, 0)).unwrap();
        assert_eq!(game.zombies.len(), count);
        assert_eq!(game.inventory.floor_items_in_chunk(x / 8, y / 8), before);
    }
}
