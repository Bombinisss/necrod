//! Stock LootRespawn checks every loaded server cell at the interval
//! boundary and checks unloaded chunks when they return.
use super::{Game, Target};
use nec_game::foraging::biomes::BiomeZone;
use nec_proto::{
    inventory::{encode_add_items, ContainerId},
    PacketType,
};
use std::{
    collections::{HashMap, HashSet},
    io,
};

#[derive(Default)]
pub(super) struct Schedule {
    hour: Option<i32>,
    checked: HashSet<(i32, i32)>,
    observers: HashMap<i16, super::topology::At>,
    // Only immutable map candidates. Never cache sight through doors or walls.
    rooms: HashMap<(i32, i32), HashMap<String, Vec<super::topology::At>>>,
}

fn zone_key(zone: &BiomeZone) -> String {
    zone_record(&zone.name, [zone.x, zone.y, zone.width.into(), zone.height.into()])
}

pub(super) fn zone_record(name: &str, [x, y, w, h]: [i32; 4]) -> String {
    format!("loot:zone:{name}:{x}:{y}:{w}:{h}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stock_street_walk_marks_rooms_in_view_instead_of_the_pavement() {
        let assets = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
        let data = nec_game::GameData::load(&assets, "Muldraugh, KY").unwrap();
        let mut game = Game::new(data.inventory(Box::new(nec_persist::MemoryStore::new()), 19));
        game.load_foraging(Some(&assets), &data.game_map, "", 19)
            .unwrap();
        game.set_world(data.world.clone());
        let east = "loot:zone:TownZone:10768:9400:24:56:seen";
        let west = "loot:zone:TownZone:10736:9392:16:80:seen";
        let street = "loot:zone:TownZone:10752:9392:16:80:seen";
        let mut sample = |x: f32, y: f32, angle: f32, hour: i32| {
            let writes = game
                .visible_loot_zones((x as i32, y as i32, 0), (x, y), Some(angle), 0.2, hour)
                .unwrap();
            game.inventory.store_mut().commit(&writes).unwrap();
            [east, west, street].map(|key| {
                game.inventory
                    .store()
                    .meta(key)
                    .map_or(0, |v| i32::from_be_bytes(v.try_into().unwrap()))
            })
        };
        use std::f32::consts::{FRAC_PI_2, PI};
        assert_eq!(sample(10767.035, 9424.531, 0., 3), [3, 0, 0]);
        assert_eq!(sample(10772.031, 9424.531, 0., 4), [4, 0, 0]);
        assert_eq!(sample(10770.367, 9424.633, PI, 5), [4, 5, 0]);
        assert_eq!(sample(10765.505, 9427.756, FRAC_PI_2, 6), [4, 6, 0]);
    }

    #[test]
    fn visits_before_enabling_respawn_protect_looted_shelves_until_window_expires() {
        let assets = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
        let data = nec_game::GameData::load(&assets, "Muldraugh, KY").unwrap();
        let mut game = Game::new(data.inventory(Box::new(nec_persist::MemoryStore::new()), 19));
        game.load_foraging(Some(&assets), &data.game_map, "", 19).unwrap();
        game.set_world(data.world.clone());
        game.prepare_character(1, "visitor", 0, &[], &[], &[]).unwrap();
        game.positions.insert(1, (10779.5, 9423.5, 0.));
        let shelf = ContainerId::ObjectContainer {
            x: 10779, y: 9423, z: 0, index: 2, container_index: 0,
        };
        let original = game.inventory.open_container(&shelf).unwrap();
        assert!(!original.is_empty());
        game.inventory.apply(&[nec_game::inventory::Move {
            item_id: original[0].id(), source: shelf.clone(),
            destination: ContainerId::PlayerInventory { player: 1 }, offset: None,
        }], &[], true).unwrap();
        let before = game.inventory.open_container(&shelf).unwrap();
        assert_eq!(before.len() + 1, original.len());
        game.world_age = 2.1;
        assert_eq!(game.sandbox.loot_respawn.interval, 0);
        game.tick_replenishment();
        game.positions.remove(&1);
        assert_eq!(game.inventory.loot_respawn_hour(1347, 1177).unwrap(), -1);
        game.sandbox.loot_respawn.interval = 1;
        game.sandbox.loot_respawn.seen_hours = 2;
        game.sandbox.loot_respawn.max_items = 50;
        game.loaded_server_cells.insert((168, 147));
        for age in [3.1, 4.] {
            game.world_age = age;
            game.tick_replenishment();
            assert_eq!(game.inventory.open_container(&shelf).unwrap().len(), before.len(), "{age}");
        }
        // Exactly two hours still excludes. Reload the chunk after the next
        // boundary and verify that the old items survive the first refill.
        game.loaded_server_cells.clear();
        game.world_age = 5.1;
        game.tick_replenishment();
        assert_eq!(game.prepare_loot_hour(1347, 1177).unwrap(), 12);
        let after = game.inventory.open_container(&shelf).unwrap();
        assert!(after.len() > before.len());
        assert_eq!(&after[..before.len()], &before);
    }

    #[test]
    fn loot_zone_and_loaded_cell_follow_the_native_closet_fixture() {
        let assets = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
        let data = nec_game::GameData::load(&assets, "Muldraugh, KY").unwrap();
        let mut game = Game::new(data.inventory(Box::new(nec_persist::MemoryStore::new()), 19));
        game.load_foraging(Some(&assets), &data.game_map, "", 19)
            .unwrap();
        let map = game.foraging.as_mut().unwrap();
        let key = zone_key(map.ground_zone(10779, 9423).unwrap().unwrap());
        assert_eq!(key, "loot:zone:TownZone:10768:9400:24:56");
        game.set_world(data.world.clone());
        game.positions.insert(1, (10779.5, 9423.5, 0.));
        game.sandbox.loot_respawn.interval = 1;
        game.sandbox.loot_respawn.seen_hours = 1;
        game.loaded_server_cells.insert((168, 147));
        game.world_age = 2.1;
        game.tick_replenishment();
        assert_eq!(game.inventory.loot_respawn_hour(1347, 1177).unwrap(), 9);
        assert_eq!(game.inventory.loot_respawn_hour(1352, 1177).unwrap(), -1);
        game.world_age = 3.1;
        game.tick_replenishment();
        assert_eq!(game.inventory.loot_respawn_hour(1347, 1177).unwrap(), 10);
        assert_eq!(
            game.inventory.store().meta(&format!("{key}:seen")),
            Some(2_i32.to_be_bytes().to_vec())
        );
        let packet = [10768_i32, 9400, 0].map(i32::to_be_bytes).concat();
        game.on_constructed_zone(1, &packet[..11]);
        assert_eq!(game.inventory.store().meta(&format!("{key}:built")), None);
        game.on_constructed_zone(1, &packet);
        assert_eq!(
            game.inventory.store().meta(&format!("{key}:built")),
            Some(vec![1])
        );
    }
}

impl Game {
    /// Send saved slots on the authored object itself. Class-specific
    /// appliances and built objects keep their own serializers.
    pub(crate) fn prepare_storage(
        &mut self,
        player: i16,
        wx: i32,
        wy: i32,
        chunk: &nec_world::Chunk,
        dynamic: &mut Vec<super::topology::DynamicChunkObject>,
    ) -> io::Result<()> {
        use nec_proto::{chunk::ObjectPos, map_object::ObjectBody};
        let Some(world) = self.map.as_ref() else {
            return Ok(());
        };
        let mut sites = Vec::new();
        let mut details = HashMap::new();
        for sq in &chunk.squares {
            let (x, y, z) = (wx * 8 + i32::from(sq.x), wy * 8 + i32::from(sq.y), sq.z);
            for (index, &sprite) in sq.sprites.iter().enumerate() {
                use nec_proto::map_object::{
                    CLASS_CLOTHING_DRYER, CLASS_CLOTHING_WASHER, CLASS_COMBINATION_WASHER_DRYER,
                    CLASS_BARBECUE, CLASS_LIGHT_SWITCH, CLASS_STOVE,
                };
                if world.tiles().containers_of(sprite).is_none() {
                    continue;
                }
                let existing = dynamic.iter().position(|(pos, _, _)| {
                    (pos.x, pos.y, pos.z, pos.index) == (sq.x, sq.y, z, index)
                });
                if let Some(i) = existing {
                    if dynamic[i].1 != sprite
                        || !matches!(
                            dynamic[i].2.class_id(),
                            CLASS_CLOTHING_DRYER
                                | CLASS_CLOTHING_WASHER
                                | CLASS_COMBINATION_WASHER_DRYER
                                | CLASS_STOVE
                                | CLASS_BARBECUE
                                | CLASS_LIGHT_SWITCH
                        )
                    {
                        continue;
                    }
                } else if world.tiles().class_of(sprite).is_some()
                    || world.tiles().water_source(sprite).is_some()
                {
                    continue;
                }
                let id = ContainerId::ObjectContainer {
                    x,
                    y,
                    z: z as i8,
                    index: index as i16,
                    container_index: 0,
                };
                if !self.services.storage_snapshot_allowed(player, &id)
                    || !self.topology.container_allowed(&id, self.map.as_deref())
                {
                    continue;
                }
                let site = (x, y, z, index as i16);
                sites.push(site);
                details.insert(
                    site,
                    (
                        ObjectPos {
                            x: sq.x,
                            y: sq.y,
                            z,
                            index,
                        },
                        sprite,
                        sq.room.as_deref(),
                        sq.legacy_object_index(index),
                        existing,
                    ),
                );
            }
        }
        if sites.is_empty() {
            return Ok(());
        }
        self.sample_carried_food_clock();
        let rows = self.explore_storage_with_cars(&sites)
            .map_err(|e| io::Error::other(format!("loading chunk storage: {e:?}")))?;
        for (site, slots) in rows {
            let (pos, sprite, room, legacy, existing) = details[&site];
            let labels = self.storage_labels((site.0, site.1, i32::from(site.2)), legacy, sprite);
            if let Some(i) = existing {
                // Keep the fixture-specific save tail and plumbing. The
                // generic overlay body alone would turn it into an IsoObject.
                let appliance = &mut dynamic[i].2;
                if let ObjectBody::Custom {
                    class: nec_proto::map_object::CLASS_STOVE
                        | nec_proto::map_object::CLASS_BARBECUE
                        | nec_proto::map_object::CLASS_LIGHT_SWITCH,
                    header,
                    body,
                    ..
                } = appliance
                {
                    if let ObjectBody::Custom {
                        header: flags,
                        body: mut prefix,
                        ..
                    } = ObjectBody::storage_with_labels(&slots, None, labels)
                    {
                        *header = flags;
                        prefix.append(body);
                        *body = prefix;
                    }
                } else if let Some(body) =
                    self.laundry_snapshot((site.0, site.1, site.2), pos.index, sprite, Some(&slots))
                {
                    *appliance = body;
                }
                continue;
            }
            let overlay = self.storage_overlays.name(
                sprite,
                room,
                (site.0, site.1, site.2),
                slots[0].items.len(),
            );
            let mut storage = ObjectBody::storage_with_labels(&slots, overlay, labels);
            if matches!(slots[0].kind.as_str(), "fridge" | "freezer")
                && self.inventory.appliance_unplugged([site.0, site.1, i32::from(site.2)], legacy as i16, sprite)
            {
                if let ObjectBody::Custom { body, .. } = &mut storage {
                    // IsoObject.save, extended bit 16384, no additional payload.
                    body[0] |= 0x40;
                }
            }
            dynamic.push((pos, sprite, storage));
        }
        Ok(())
    }

    // ISInventoryPage removes each old item separately, clears exploration,
    // requests the contents via 134, then asks for the server's overlay.
    pub(super) fn on_container_refill(
        &mut self, actor: i16, command: &nec_proto::table::Command,
    ) -> Option<()> {
        let x = command.integer("x")?;
        let y = command.integer("y")?;
        let z = i8::try_from(command.integer("z")?).ok()?;
        let index = i16::try_from(command.integer("index")?).ok()?;
        let slot = i16::try_from(command.integer("containerIndex")?).ok()?;
        let at = (x, y, i32::from(z));
        if index < 0 || slot < -1 || !self.near_site(actor, at, 2.5) {
            return None;
        }
        let container = ContainerId::ObjectContainer {
            x, y, z, index, container_index: slot.max(0),
        };
        if !self.services.house_container_allowed(actor, &container)
            || !self.topology.container_allowed(&container, self.map.as_deref())
            || !self.trough_container_allowed(&container)
            || !self.laundry_container_allowed(&container)
        {
            return None;
        }
        match command.verb.as_str() {
            "clearContainerExplore" if self.has_capability(actor, "AddItem") => {
                self.inventory.clear_container_explore(&container).ok()?;
            }
            "updateOverlaySprite" if self.inventory.is_explored(&container).ok()? => {
                // Never accept a sprite or an item count from the client.
                self.storage_overlay(&container, None);
            }
            _ => return None,
        }
        Some(())
    }

    pub(super) fn update_storage_overlay(&mut self, id: &ContainerId, delta: isize) {
        self.storage_overlay(id, Some(delta));
    }

    fn storage_overlay(&mut self, id: &ContainerId, delta: Option<isize>) {
        let ContainerId::ObjectContainer {
            x,
            y,
            z,
            index,
            container_index: 0,
        } = *id
        else {
            return;
        };
        let z = i32::from(z);
        let Some(count) = self.inventory.primary_item_count((x, y, z, index)) else {
            return;
        };
        let Some(sq) = self.map.as_ref().and_then(|map| map.square(x, y, z)) else {
            return;
        };
        let Some(&sprite) = sq.sprites.get(index as usize) else {
            return;
        };
        let name = |n| {
            self.storage_overlays
                .name(sprite, sq.room.as_deref(), (x, y, z), n)
        };
        let current = name(count);
        if !self.storage_overlays.has(sprite)
            || delta.is_some_and(|delta| current == name(count.saturating_add_signed(-delta)))
        {
            return;
        }
        let packet =
            super::drying::overlay_packet((x, y, z), index as usize, current.unwrap_or(""));
        self.announce_m8_square((x, y, z), PacketType::UpdateOverlaySprite, packet);
    }

    pub(crate) fn on_constructed_zone(&mut self, player: i16, bytes: &[u8]) {
        let Some(&(px, py, _)) = self.positions.get(&player) else {
            return;
        };
        if bytes.len() != 12 || bytes[8..] != [0; 4] {
            return;
        }
        let x = i32::from_be_bytes(bytes[..4].try_into().unwrap());
        let y = i32::from_be_bytes(bytes[4..8].try_into().unwrap());
        let range = i32::from(self.player_relevant_range(player)) * 8;
        let Some(map) = self.foraging.as_mut() else {
            return;
        };
        let Ok(Some(zone)) = map.ground_zone(x, y) else {
            return;
        };
        if !zone.near(px, py, range) {
            return;
        }
        let key = format!("{}:built", zone_key(zone));
        if let Err(e) = self.inventory.store_mut().set_meta(&key, &[1]) {
            eprintln!("saving construction in loot zone: {e}");
        }
    }

    // IsoGameCharacter.calculateVisibilityData, expressed as the minimum
    // forward dot product from player to square (stock uses the reverse ray).
    pub(super) fn loot_min_dot(&self, id: i16) -> f32 {
        use nec_game::condition;
        use nec_proto::health::{FATIGUE, INTOXICATION, PANIC};
        if self.seated_position(id).is_some() {
            return -1.0;
        }
        let Some(body) = self.bodies.get(&id) else {
            return 0.2;
        };
        let stats = &body.condition.stats;
        let fatigue = (stats[FATIGUE] - 0.6).max(0.0) * 2.5;
        let mut min = 0.2 + fatigue;
        if fatigue >= 1.0 {
            min += 0.2;
        }
        if stats[INTOXICATION] > 30.0 {
            min += stats[INTOXICATION] * 0.002;
        }
        if condition::panic_level(stats[PANIC]) == 4 {
            min += 0.2;
        }
        if condition::has_trait(&body.condition, "eagleeyed") {
            min -= 0.2;
        }
        min
    }

    fn visible_loot_zones(
        &mut self,
        at: super::topology::At,
        (x, y): (f32, f32),
        facing: Option<f32>,
        min_dot: f32,
        hour: i32,
    ) -> io::Result<Vec<nec_persist::StoreWrite>> {
        let (Some(world), Some(map)) = (&self.map, &mut self.foraging) else {
            return Ok(Vec::new());
        };
        let (px, py, _) = at;
        // Only ground-floor rooms can mark ground-floor loot zones. ServerLOS
        // does not submit open pavement to Meta, even under the player.
        let direction = facing.map(f32::sin_cos);
        let mut zones = HashMap::<&str, Vec<_>>::new();
        // Keep a bounded, shared index of authored rooms. ServerLOS visits
        // new squares even when the sandbox has loot respawn turned off.
        let cache = &mut self.replenishment.rooms;
        if cache.len() > 512 {
            cache.clear();
        }
        for cy in (py - 48).div_euclid(64)..=(py + 47).div_euclid(64) {
            for cx in (px - 48).div_euclid(64)..=(px + 47).div_euclid(64) {
                if cache.contains_key(&(cx, cy)) {
                    continue;
                }
                let mut groups = HashMap::<String, Vec<_>>::new();
                let mut chunks = HashMap::<_, Vec<_>>::new();
                for (tx, ty) in world.room_tiles_in([cx * 64, cy * 64, cx * 64 + 64, cy * 64 + 64], 0) {
                    chunks.entry((tx.div_euclid(8), ty.div_euclid(8)))
                        .or_default().push((tx, ty, 0));
                }
                for tiles in chunks.into_values() {
                    let (tx, ty, _) = tiles[0];
                    if let Some(zone) = map.ground_zone(tx, ty)? {
                        if matches!(zone.name.as_ref(), "TownZone" | "TownZones" | "TrailerPark") {
                            groups.entry(format!("{}:seen", zone_key(zone))).or_default().extend(tiles);
                        }
                    }
                }
                cache.insert((cx, cy), groups);
            }
        }
        let cache = &self.replenishment.rooms;
        for cy in (py - 48).div_euclid(64)..=(py + 47).div_euclid(64) {
            for cx in (px - 48).div_euclid(64)..=(px + 47).div_euclid(64) {
                for (name, tiles) in &cache[&(cx, cy)] {
                    if self.inventory.store().try_meta(name)?.as_deref() == Some(&hour.to_be_bytes()[..]) {
                        continue;
                    }
                    zones.entry(name).or_default().extend(tiles.iter().copied().filter(|&(tx, ty, _)| {
                        if !(px - 48..px + 48).contains(&tx) || !(py - 48..py + 48).contains(&ty) {
                            return false;
                        }
                        if (tx, ty, 0) == at {
                            return min_dot <= 1.0;
                        }
                        let (dx, dy) = (tx as f32 + 0.5 - x, ty as f32 + 0.5 - y);
                        min_dot <= -1.0 || direction.is_some_and(|(sin, cos)| {
                            dx * cos + dy * sin >= min_dot * (dx * dx + dy * dy).sqrt()
                        })
                    }));
                }
            }
        }
        let mut writes = Vec::new();
        let mut clear = self.zombie_sight_checker(at);
        for (name, mut tiles) in zones {
            tiles.sort_unstable_by_key(|&(tx, ty, _)| (tx - px).pow(2) + (ty - py).pow(2));
            if tiles.into_iter().any(&mut clear) {
                writes.push(nec_persist::StoreWrite::put(
                    nec_persist::Key::Meta(name.to_owned()),
                    hour.to_be_bytes().to_vec(),
                ));
            }
        }
        Ok(writes)
    }

    fn observe_loot_zones(&mut self) -> io::Result<()> {
        self.replenishment
            .observers
            .retain(|p, _| self.positions.contains_key(p));
        let hour = self.world_age as i32;
        for id in self.positions.keys().copied().collect::<Vec<_>>() {
            let (x, y, z) = self.positions[&id];
            let [x, y, z] = self.seated_position(id).unwrap_or([x, y, z]);
            let Some(at) = super::topology::position_square([x, y, z])
                .filter(|at| at.2.abs() < 8 && !self.dead.contains(&id))
            else {
                self.replenishment.observers.remove(&id);
                continue;
            };
            if self.replenishment.observers.get(&id) == Some(&at) {
                continue;
            }
            let facing = self
                .latest_player_motion
                .get(&id)
                .and_then(|motion| nec_proto::zombie::PlayerPosition::facing_angle(motion).ok());
            let writes =
                self.visible_loot_zones(at, (x, y), facing, self.loot_min_dot(id), hour)?;
            if !writes.is_empty() {
                self.inventory.store_mut().commit(&writes)?;
            }
            self.replenishment.observers.insert(id, at);
        }
        Ok(())
    }
    pub(super) fn tick_replenishment(&mut self) {
        let rules = self.sandbox.loot_respawn;
        if let Err(e) = self.observe_loot_zones() {
            eprintln!("observing loot zones: {e}");
            return;
        }
        let hour = rules.marker(self.world_age);
        if self.replenishment.hour != hour {
            self.replenishment.hour = hour;
            self.replenishment.checked.clear();
        }
        let Some(hour) = hour else { return };
        self.replenishment
            .checked
            .retain(|cell| self.loaded_server_cells.contains(cell));
        let pending: Vec<_> = self
            .loaded_server_cells
            .difference(&self.replenishment.checked)
            .copied()
            .collect();
        for (cx, cy) in pending {
            if let Err(e) = self.check_loot_cell(cx, cy, hour) {
                eprintln!("loot cell {cx},{cy}: {e}");
            } else {
                self.replenishment.checked.insert((cx, cy));
            }
        }
    }

    fn check_loot_cell(&mut self, cx: i32, cy: i32, hour: i32) -> io::Result<()> {
        let mut empty = Vec::new();
        for wx in cx * 8..cx * 8 + 8 {
            for wy in cy * 8..cy * 8 + 8 {
                let slots = self.inventory.store().object_container_slots(wx, wy)?;
                let rooms = self.loot_rooms(wx, wy);
                if slots.is_empty() && rooms.is_empty() {
                    empty.push(nec_game::inventory::Inventory::loot_stamp(wx, wy, hour));
                } else {
                    self.refill_saved_chunk(wx, wy, hour, slots, rooms)?;
                }
            }
        }
        if !empty.is_empty() {
            self.inventory.store_mut().commit(&empty)?;
        }
        Ok(())
    }

    pub(crate) fn prepare_loot_hour(&mut self, wx: i32, wy: i32) -> io::Result<i32> {
        let Some(hour) = self.sandbox.loot_respawn.marker(self.world_age) else {
            return self
                .inventory
                .loot_respawn_hour(wx, wy)
                .map_err(|e| io::Error::other(format!("{e:?}")));
        };
        if self.replenishment.hour != Some(hour)
            || !self
                .replenishment
                .checked
                .contains(&(wx.div_euclid(8), wy.div_euclid(8)))
        {
            let slots = self.inventory.store().object_container_slots(wx, wy)?;
            self.refill_saved_chunk(wx, wy, hour, slots, self.loot_rooms(wx, wy))?;
        }
        Ok(hour)
    }

    fn loot_rooms(&self, wx: i32, wy: i32) -> Vec<(i32, i32)> {
        self.map.as_ref().map_or_else(Vec::new, |map| {
            map.room_tiles_in([wx * 8, wy * 8, wx * 8 + 8, wy * 8 + 8], 0)
        })
    }

    fn refill_saved_chunk(
        &mut self,
        wx: i32,
        wy: i32,
        hour: i32,
        slots: Vec<nec_persist::Key>,
        rooms: Vec<(i32, i32)>,
    ) -> io::Result<()> {
        let rules = self.sandbox.loot_respawn;
        let protect = self.protect_safehouse_loot();
        let mut allowed = HashSet::new();
        let mut zones = HashMap::new();
        let sites = slots.into_iter().filter_map(|slot| match slot {
            nec_persist::Key::ObjectContainer { x, y, .. } => Some((x, y)),
            _ => None,
        });
        for (x, y) in sites.chain(rooms.iter().copied()) {
            if protect && self.services.has_safehouse_at(x, y) {
                continue;
            }
            let Some(map) = self.foraging.as_mut() else {
                continue;
            };
            let Some(zone) = map.ground_zone(x, y)? else {
                continue;
            };
            let key = zone_key(zone);
            if let Some(&eligible) = zones.get(&key) {
                if eligible {
                    allowed.insert((x, y));
                }
                continue;
            }
            let store = self.inventory.store();
            let built =
                rules.construction_prevents && store.try_meta(&format!("{key}:built"))?.is_some();
            let seen = if rules.seen_hours > 0 {
                match store.try_meta(&format!("{key}:seen"))? {
                    Some(b) => i32::from_be_bytes(
                        b.try_into()
                            .map_err(|_| io::Error::other("invalid zone time"))?,
                    ),
                    None => 0,
                }
            } else {
                0
            };
            let eligible =
                rules.eligible_zone(&zone.name, built, self.world_age as f32 - seen as f32);
            zones.insert(key, eligible);
            if eligible {
                allowed.insert((x, y));
            }
        }
        let age = self.world_age as i32;
        let changes = self.with_loot_cars(|inv, pick, _| {
            inv.replenish_with_cars(
                wx,
                wy,
                hour,
                rules.max_items,
                (age, &rooms),
                |x, y| allowed.contains(&(x, y)),
                pick,
            )
        })
            .map_err(|e| io::Error::other(format!("{e:?}")))?;
        for (id, new) in changes {
            self.update_storage_overlay(&id, new.len() as isize);
            let ContainerId::ObjectContainer { x, y, .. } = id else {
                continue;
            };
            let body = encode_add_items(&id, &new);
            let mut owners = HashSet::new();
            for (&actor, &(px, py, _)) in &self.positions {
                let range = f32::from(self.player_relevant_range(actor)) * 8.;
                if (px - x as f32).abs() <= range
                    && (py - y as f32).abs() <= range
                    && self.services.house_container_allowed(actor, &id)
                {
                    owners.insert(self.connection_owner(actor));
                }
            }
            for owner in owners {
                self.push(
                    Target::Player(owner),
                    PacketType::AddInventoryItemToContainer,
                    body.clone(),
                );
            }
        }
        Ok(())
    }
}

#[test]
fn station_appliance_saves_include_exploration_before_first_open() {
    let media = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
    let data = nec_game::GameData::load(&media, "Muldraugh, KY").unwrap();
    let mut game = Game::new(data.inventory(Box::new(nec_persist::MemoryStore::new()), 82));
    game.set_world(data.world.clone());
    game.positions.insert(1, (8121., 11735., 0.));
    for (x, y, kind) in [
        (8138, 11729, "clothingwasher"),
        (8136, 11729, "clothingdryer"),
        (8160, 11559, "microwave"),
        (10889, 9478, "barbecue"),
    ] {
        let (wx, wy) = (x / 8, y / 8);
        let chunk = data.world.chunk(wx, wy).unwrap();
        let mut dynamic = game.dynamic_chunk_objects(wx, wy, &chunk);
        game.prepare_storage(1, wx, wy, &chunk, &mut dynamic)
            .unwrap();
        let site = game.site((x, y, 0)).unwrap();
        let index = site
            .sprites
            .iter()
            .position(|&s| {
                data.world
                    .tiles()
                    .containers_of(s)
                    .and_then(|t| t.primary.as_deref())
                    == Some(kind)
            })
            .unwrap();
        let (_, _, body) = dynamic
            .iter()
            .find(|(pos, _, _)| {
                i32::from(pos.x) == x % 8
                    && i32::from(pos.y) == y % 8
                    && pos.z == 0
                    && pos.index == index
            })
            .unwrap();
        let nec_proto::map_object::ObjectBody::Custom { class, body, .. } = body else {
            panic!("{kind} {body:?}")
        };
        assert_eq!(body[5 + kind.len()], 1, "{kind} class={class} {body:?}");
    }
}
