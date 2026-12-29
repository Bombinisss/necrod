//! StashSystem.prepareBuildingStash and the exploration gate that runs
//! before randomized buildings. Unread targets have no effects.
use super::{building_keys::room_visit, Game};
use nec_game::inventory::{ItemEdit, Reject};
use nec_persist::{Key, StoreWrite};
use nec_proto::{
    inventory::ContainerId,
    item::ItemRecord,
    timed_action::{arguments, Argument, TimedRequest},
    Reader,
};
use nec_world::BuildingId;
use std::collections::HashMap;
use std::io;

pub(super) mod boards;
mod safehouse;
pub(super) mod encounters;
mod named;

#[derive(Default)]
pub(super) struct StashFurniture {
    pub(super) squares: std::collections::BTreeMap<(i32, i32, i32), Vec<super::topology::Object>>,
    pub(super) fixtures: Vec<nec_game::inventory::StashFixture>,
}

const PREFIX: &str = "stash:read:";
const PENDING: u8 = 0;
const EXPLORED: u8 = 1;
const VISITED: u8 = 2;

pub(super) fn visit(id: BuildingId) -> String {
    format!("stash:visited:{}:{}:{}", id.cell.0, id.cell.1, id.index)
}

impl Game {
    pub(super) fn is_stash_building(&self, world: &nec_world::WorldMap, (a,b,c,d): (i32,i32,i32,i32)) -> io::Result<bool> {
        for (name, stash) in world.stashes() {
            let (x,y) = stash.target;
            if a < x && x <= c && b < y && y <= d
                && (self.inventory.possible_stash_at(x,y)?
                    || self.pending_stashes.as_ref().is_some_and(|set| set.contains(name))) {
                return Ok(true);
            }
        }
        Ok(false)
    }

    pub(super) fn note_stash_visit(&mut self, id: BuildingId) -> io::Result<()> {
        let key = visit(id);
        if self.inventory.store().try_meta(&key)?.is_none() {
            self.inventory.store_mut().set_meta(&key, &[1])?;
        }
        Ok(())
    }

    fn owned_map(&mut self, actor: i16, container: &ContainerId, id: i32) -> Option<ItemRecord> {
        let item = self.own_inventory_item(actor, container, id)?;
        (self
            .inventory
            .catalog()
            .info(item.registry_id())?
            .script
            .kind
            == "map")
            .then_some(item)
    }

    pub(super) fn prepare_map_read(
        &mut self,
        actor: i16,
        request: &TimedRequest,
    ) -> Result<(ContainerId, i32), &'static str> {
        let args = arguments(&request.arguments).map_err(|_| "invalid read arguments")?;
        let Some(Argument::Item(container, id)) = Argument::named(&args, "item") else {
            return Err("missing map");
        };
        let mut container = container.clone();
        self.resolve_container_player(actor, &mut container);
        self.owned_map(actor, &container, *id)
            .ok_or("map not owned")?;
        Ok((container, *id))
    }

    pub(super) fn complete_map_read(
        &mut self,
        actor: i16,
        container: &ContainerId,
        id: i32,
    ) -> Result<(), Reject> {
        let item = self
            .owned_map(actor, container, id)
            .ok_or(Reject::NotInSource)?;
        if let Some(name) = item.stash_map() {
            self.queue_stash(&name)
                .map_err(|e| Reject::Storage(e.to_string()))?;
        }
        Ok(())
    }

    pub fn on_read_annotated_map(&mut self, payload: &[u8]) -> io::Result<()> {
        let mut reader = Reader::new(payload);
        if let Ok(name) = reader.utf() {
            self.queue_stash(&name)?;
        }
        Ok(())
    }

    fn queue_stash(&mut self, name: &str) -> io::Result<()> {
        let Some(world) = self.map.clone() else {
            return Ok(());
        };
        let Some((x, y)) = world.stashes().get(name).map(|s| s.target) else {
            return Ok(());
        };
        let key = format!("{PREFIX}{name}");
        match self.inventory.store().try_meta(&key)?.as_deref() {
            None => self.inventory.store_mut().set_meta(&key, &[PENDING])?,
            Some([PENDING]) => (),
            _ => return Ok(()),
        }
        if let Some(pending) = &mut self.pending_stashes {
            pending.insert(name.to_owned());
        }
        if let Some(id) = world.building_id_at(x, y, 0) {
            // Reading while the surface room is already loaded invokes its
            // definition immediately, before any chunk traversal.
            self.dispatch_stashes(id, (x, y, 0), true)?;
        }
        Ok(())
    }

    fn stash_site(
        &self,
        rooms: &[(usize, nec_world::Room)],
        container: &nec_world::stashes::Container,
        rng: &mut nec_game::loot::Rng,
    ) -> Option<(i32, i32, i32)> {
        let world = self.map.as_ref()?;
        let tiles = world.tiles();
        let wanted = container.room.as_deref().unwrap_or("all");
        if wanted == "all" {
            if let Some([x, y, z]) = container.at.filter(|at| at.iter().all(|n| *n >= 0)) {
                return world.square(x, y, z).map(|_| (x, y, z));
            }
        }
        let mut candidates: Vec<_> = rooms
            .iter()
            .map(|(_, r)| r)
            .filter(|r| {
                !r.name.eq_ignore_ascii_case("emptyoutside")
                    && (wanted == "all" || wanted == r.name)
            })
            .collect();
        // Named containers choose the room first. Unrestricted ones sample
        // all free tiles across the building, weighting larger rooms more.
        if wanted != "all" && !candidates.is_empty() {
            let room = candidates[rng.below(candidates.len() as u32) as usize];
            candidates = vec![room];
        }
        let mut free = Vec::new();
        for room in candidates {
            let z = room.level;
            for &(a, b, w, h) in &room.rectangles {
                for x in a..a + w {
                    for y in b..b + h {
                        let at = (x, y, z);
                        let Some(site) = world.square(x, y, z) else {
                            continue;
                        };
                        let sprites = site
                            .sprites
                            .iter()
                            .copied()
                            .chain(self.object_rows(at).iter().map(|o| o.sprite));
                        if sprites.clone().any(|id| tiles.is_stair(id))
                            || (sprites.clone().any(|id| tiles.is_floor(id))
                                && !sprites.into_iter().any(|id| tiles.blocks_foot_traffic(id)))
                        {
                            free.push(at);
                        }
                    }
                }
            }
        }
        free.get(rng.below(free.len() as u32) as usize).copied()
    }

    fn stash_furniture(
        &self,
        rooms: &[(usize, nec_world::Room)],
        stash: &nec_world::stashes::Stash,
        placed: &mut StashFurniture,
    ) -> io::Result<()> {
        let Some(world) = self.map.as_ref() else {
            return Ok(());
        };
        let mut rng = self.aperture_rng((stash.target.0, stash.target.1, 0), 0x6a54);
        for c in stash.containers.iter().filter(|c| c.item.is_none()) {
            let (Some(kind), Some(sprite)) = (
                &c.kind,
                c.sprite.as_deref().and_then(|s| world.tiles().sprite_id(s)),
            ) else {
                continue;
            };
            let Some(at) = self.stash_site(rooms, c, &mut rng) else {
                continue;
            };
            self.stage_storage_fixture(at, sprite, kind, false, placed)?;
        }
        Ok(())
    }

    pub(super) fn stage_storage_fixture(
        &self,
        at @ (x, y, z): (i32, i32, i32),
        sprite: i32,
        kind: &str,
        fill_on_open: bool,
        placed: &mut StashFurniture,
    ) -> io::Result<()> {
        use super::topology::{Form, Object};
        let Some(sq) = self.site(at) else { return Ok(()) };
        let id = self
            .next_object_id()
            .and_then(|n| n.checked_add(placed.fixtures.len() as i32))
            .ok_or_else(|| io::Error::other("stash object ID overflow"))?;
        let rows = placed
            .squares
            .entry(at)
            .or_insert_with(|| self.objects_on_site(at));
        let index = sq.dynamic_index(rows.len()) as i16;
        rows.push(Object {
            id,
            name: "Thumpable".into(),
            sprite,
            health: 500,
            max_health: 500,
            form: Form::StashStorage { kind: kind.into() },
        });
        placed.fixtures.push(nec_game::inventory::StashFixture {
            durable: id,
            site: (x, y, z, index),
            kind: kind.into(),
            capacity: nec_game::inventory::DEFAULT_CAPACITY,
            fill_on_open,
        });
        Ok(())
    }

    pub(super) fn publish_stash_furniture(&mut self, fixtures: &[nec_game::inventory::StashFixture]) {
        for fixture in fixtures {
            let (x, y, z, index) = fixture.site;
            let at = (x, y, z);
            if !self.has_streamed_recipient(at) {
                continue;
            }
            let contents = self.inventory.built_contents(fixture.durable);
            let Some(row) = self
                .object_rows(at)
                .iter()
                .find(|r| r.id == fixture.durable)
            else {
                continue;
            };
            let payload = row
                .body(contents.as_ref())
                .to_remote(row.sprite, at, i32::from(index));
            self.announce_streamed_floor_item(at, nec_proto::PacketType::AddItemToMap, payload);
        }
    }

    fn stash_bags(
        &mut self,
        rooms: &[(usize, nec_world::Room)],
        stash: &nec_world::stashes::Stash,
        edits: &mut Vec<ItemEdit>,
        offsets: &mut HashMap<i32, (f32, f32, f32)>,
    ) -> io::Result<()> {
        let Some(table) = stash.spawn_table.as_deref() else {
            return Ok(());
        };
        let (a, b) = stash.target;
        let mut rng = self.aperture_rng((a, b, 0), 0x6a53);
        for container in &stash.containers {
            let Some(name) = container.item.as_deref() else {
                continue;
            };
            let Some((x, y, z)) = self.stash_site(rooms, container, &mut rng) else {
                continue;
            };
            let item = self
                .inventory
                .build_stash_bag(
                    name,
                    table,
                    container.kind.as_deref(),
                    [x as f32, y as f32, z as f32],
                )
                .map_err(|e| io::Error::other(format!("stash bag {name}: {e:?}")))?;
            offsets.insert(
                item.id(),
                (
                    rng.below(1000) as f32 / 1000.,
                    rng.below(1000) as f32 / 1000.,
                    0.,
                ),
            );
            edits.push(ItemEdit {
                container: ContainerId::Floor {
                    x,
                    y,
                    z: z as i8,
                    squares: Vec::new(),
                },
                remove: None,
                insert: Some(item),
            });
        }
        Ok(())
    }

    // Only the owning building and primary object container participate.
    fn stash_storage_sites(
        &mut self,
        world: &nec_world::WorldMap,
        id: BuildingId,
        rooms: &[(usize, nec_world::Room)],
        tables: &[&str],
    ) -> io::Result<Vec<(i32, i32, i32, i16)>> {
        let mut sites = std::collections::BTreeSet::new();
        if tables.is_empty() {
            return Ok(Vec::new());
        }
        for (_, room) in rooms {
            if room.name.eq_ignore_ascii_case("emptyoutside") {
                continue;
            }
            let z = room.level;
            for &(a, b, w, h) in &room.rectangles {
                for x in a..a + w {
                    for y in b..b + h {
                        if world.building_id_at(x, y, z) != Some(id) {
                            continue;
                        }
                        let Some(site) = world.square(x, y, z) else {
                            continue;
                        };
                        for (i, sprite) in site.sprites.into_iter().enumerate() {
                            let Some(kind) = world
                                .tiles()
                                .containers_of(sprite)
                                .and_then(|spec| spec.primary.as_deref())
                            else {
                                continue;
                            };
                            if self.inventory.stash_matches(tables, kind) {
                                sites.insert((x, y, z, i as i16));
                            }
                        }
                    }
                }
            }
        }
        // Earlier cells have already received LoadGridsquare's ordinary
        // fill. In the last cell it can still follow the stash fill.
        let last = self.last_story_cell(rooms);
        let earlier: Vec<_> = sites
            .iter()
            .copied()
            .filter(|&(x, y, _, _)| Some((x.div_euclid(64), y.div_euclid(64))) != last)
            .collect();
        self.inventory
            .explore_map_storage(&earlier)
            .map_err(|e| io::Error::other(format!("stash earlier cells: {e:?}")))?;
        Ok(sites.into_iter().collect())
    }

    pub(super) fn publish_stash_storage(&mut self, edits: &[ItemEdit]) {
        let mut updates = std::collections::BTreeMap::new();
        for edit in edits {
            let ContainerId::ObjectContainer {
                x,
                y,
                z,
                index,
                container_index,
            } = edit.container
            else {
                continue;
            };
            let at = (x, y, i32::from(z));
            if !self.has_streamed_recipient(at) {
                continue;
            }
            let (items, delta) = updates
                .entry((x, y, z, index, container_index))
                .or_insert((Vec::new(), 0isize));
            if edit.remove.is_some() {
                *delta -= 1;
            }
            if let Some(item) = &edit.insert {
                items.push(item.clone());
                *delta += 1;
            }
        }
        for ((x, y, z, index, container_index), (items, delta)) in updates {
            let id = ContainerId::ObjectContainer {
                x,
                y,
                z,
                index,
                container_index,
            };
            if !items.is_empty() {
                self.announce_streamed_floor_item(
                    (x, y, i32::from(z)),
                    nec_proto::PacketType::AddInventoryItemToContainer,
                    nec_proto::inventory::encode_add_items(&id, &items),
                );
            }
            self.update_storage_overlay(&id, delta);
        }
    }

    pub(super) fn process_building_stashes(
        &mut self,
        id: BuildingId,
        at: (i32, i32, i32),
    ) -> io::Result<()> {
        self.dispatch_stashes(id, at, false)
    }

    fn dispatch_stashes(
        &mut self,
        id: BuildingId,
        at: (i32, i32, i32),
        immediate: bool,
    ) -> io::Result<()> {
        if self.pending_stashes.is_none() {
            self.pending_stashes = Some(
                self.inventory
                    .store()
                    .meta_entries(PREFIX)?
                    .into_iter()
                    .filter(|(_, status)| status == &[PENDING])
                    .filter_map(|(key, _)| key.strip_prefix(PREFIX).map(String::from))
                    .collect(),
            );
        }
        let pending = self.pending_stashes.as_mut().unwrap();
        if pending.is_empty() {
            return Ok(());
        }
        let Some(world) = self.map.clone() else {
            return Ok(());
        };
        let Some((a, b, c, d)) = world.building_bounds_at(at.0, at.1, at.2) else {
            return Ok(());
        };
        // Stock uses strict comparisons against exclusive x2/y2. WorldMap returns inclusive maxima.
        let names: Vec<_> = pending
            .iter()
            .filter(|name| {
                world
                    .stashes()
                    .get(*name)
                    .map(|s| s.target)
                    .is_some_and(|(x, y)| a < x && x <= c && b < y && y <= d)
            })
            .cloned()
            .collect();
        if names.is_empty() {
            return Ok(());
        }
        if !self.story_fully_loaded(&world.building_rooms(id)) {
            return Ok(());
        }
        let mut batches: Vec<(BuildingId, Vec<String>)> = Vec::new();
        for name in names {
            let owner = if immediate {
                id
            } else {
                self.first_stash_building(&world, world.stashes()[&name].target)
                    .unwrap_or(id)
            };
            if let Some((_, batch)) = batches.iter_mut().find(|(other, _)| *other == owner) {
                batch.push(name);
            } else {
                batches.push((owner, vec![name]));
            }
        }
        for (owner, names) in batches {
            self.activate_stashes(&world, owner, names)?;
        }
        Ok(())
    }

    // ServerCell.RecalcAll2 traverses chunks x first, then y. IsoChunk
    // queries a one-square halo, with meta chunks in y/x order. A client
    // terrain request or sight update need not arrive in that order.
    fn first_stash_building(
        &self,
        world: &nec_world::WorldMap,
        (x, y): (i32, i32),
    ) -> Option<BuildingId> {
        world
            .buildings_enclosing(x, y)
            .into_iter()
            .filter_map(|id| {
                let (a, b, _, _) = world.building_bounds(id)?;
                if x <= a || y <= b {
                    return None;
                }
                let rooms = world.building_rooms(id);
                if !self.story_fully_loaded(&rooms) {
                    return None;
                }
                let (cx, cy) = self.last_story_cell(&rooms)?;
                let mut first = None;
                for (index, room) in rooms {
                    for (left, top, w, h) in room.rectangles {
                        let wx = (left - 1).div_euclid(8).max(cx * 8);
                        let wy = (top - 1).div_euclid(8).max(cy * 8);
                        if wx >= cx * 8 + 8
                            || wy >= cy * 8 + 8
                            || wx * 8 - 1 >= left + w
                            || wy * 8 - 1 >= top + h
                        {
                            continue;
                        }
                        let rank = (wx, wy, top.div_euclid(8), left.div_euclid(8), index);
                        first = Some(first.map_or(rank, |old| std::cmp::min(old, rank)));
                    }
                }
                Some(((self.story_arrival((cx, cy)), first?), id))
            })
            .min_by_key(|(rank, _)| *rank)
            .map(|(_, id)| id)
    }

    fn activate_stashes(
        &mut self,
        world: &nec_world::WorldMap,
        id: BuildingId,
        names: Vec<String>,
    ) -> io::Result<()> {
        let (a, b, c, d) = world
            .building_bounds(id)
            .ok_or_else(|| io::Error::other("missing stash bounds"))?;
        let rooms = world.building_rooms(id);
        let mut writes = Vec::new();
        let mut edits = Vec::new();
        let mut offsets = HashMap::new();
        let mut sites = Vec::new();
        let mut tables = Vec::new();
        let mut placed = StashFurniture::default();
        let mut boards = boards::Changes::default();
        let status = if self.inventory.store().try_meta(&visit(id))?.is_some() {
            VISITED
        } else {
            self.sample_carried_food_clock();
            tables.extend(
                names
                    .iter()
                    .filter_map(|n| world.stashes()[n].spawn_table.as_deref()),
            );
            sites = world
                .with_square_reads(|| self.stash_storage_sites(world, id, &rooms, &tables))?;
            for name in &names {
                world.with_square_reads(|| {
                    self.stash_furniture(&rooms, &world.stashes()[name], &mut placed)?;
                    self.stash_bags(&rooms, &world.stashes()[name], &mut edits, &mut offsets)
                })?;
            }
            for name in &names {
                let stash = &world.stashes()[name];
                if stash.barricades > 0 {
                    world.with_square_reads(|| {
                        boards.stage(self, world, (a, b, c, d), stash.target, stash.barricades, &mut placed, &mut writes)
                    })?;
                }
            }
            for (index, room) in &rooms {
                if !room.name.eq_ignore_ascii_case("emptyoutside") {
                    writes.push(StoreWrite::put(
                        Key::Meta(room_visit(id.cell, *index)),
                        vec![1],
                    ));
                }
            }
            EXPLORED
        };
        for name in &names {
            writes.push(StoreWrite::put(
                Key::Meta(format!("{PREFIX}{name}")),
                vec![status],
            ));
        }
        let (packets, cursor) = if status == EXPLORED {
            world.with_square_reads(|| self.stash_encounters(world, &rooms, &names))
        } else {
            (Vec::new(), self.next_zombie_id)
        };
        if !packets.is_empty() {
            writes.push(StoreWrite::put(Self::building_alarm_key(id), vec![1]));
            for zed in &packets {
                self.assign_zombie_key(zed);
            }
        }
        let changes = self
            .commit_population_with(packets, writes, |game, writes| {
                if edits.is_empty() && sites.is_empty() && placed.squares.is_empty() {
                    game.inventory
                        .store_mut()
                        .commit(&writes)
                        .map_err(|_| "stash save failed")?;
                    return Ok(None);
                }
                game.commit_topology_records(
                    placed.squares.into_iter().collect(),
                    &[],
                    writes,
                    None,
                    |inventory, records, _| {
                        inventory.commit_stash_storage(
                            &sites,
                            &tables,
                            &placed.fixtures,
                            edits,
                            records,
                            &offsets,
                        )
                    },
                )
                .map(Some)
            })
            .map_err(io::Error::other)?;
        self.next_zombie_id = cursor;
        boards.publish(self);
        if let Some(edits) = changes {
            self.publish_stash_furniture(&placed.fixtures);
            self.publish_story_edits(&edits, &offsets);
            self.publish_stash_storage(&edits);
        }
        let pending = self.pending_stashes.as_mut().unwrap();
        for name in names {
            pending.remove(&name);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use nec_proto::{
        inventory::TransactionState as State,
        services::{put_i32, put_utf},
        timed_action::NetTimedAction,
        PacketType,
    };

    const NAME: &str = "RosewoodStashMap1";
    const AT: (i32, i32, i32) = (8238, 11555, 0);

    fn game() -> Game {
        let data = nec_game::GameData::load(&nec_game::find_media_dir().unwrap(), "Muldraugh, KY")
            .unwrap();
        let mut game = Game::new(data.inventory(Box::new(nec_persist::MemoryStore::new()), 82));
        game.set_world(data.world.clone());
        game.sandbox.maximum_looted = 100;
        game.sandbox.days_until_maximum_looted = 0;
        game.sandbox.maximum_looted_building_rooms = 50;
        game
    }

    #[test]
    fn west_point_pending_map_selects_the_first_intersecting_basement() {
        let mut game = game();
        let world = game.map.clone().unwrap();
        let media = nec_game::find_media_dir().unwrap();
        let map = &world.authored_maps()[0];
        let library = nec_world::basements::Library::load(&media, map, world.tiles()).unwrap();
        world
            .install_basements(&library, &library.select(map, "evhTnMzYvFoUKCDl").unwrap())
            .unwrap();
        let (x, y) = (11981, 6943);
        let office = world.building_id_at(x, y, 0).unwrap();
        let basement = world.building_id_at(11987, 6949, -1).unwrap();
        game.queue_stash("WpStashMap12").unwrap();
        game.positions.insert(1, (x as f32, y as f32, 0.));
        assert_eq!(
            game.first_stash_building(&world, (x, y)),
            Some(basement),
            "{:?} vs {:?}",
            world.building_bounds(office),
            world.building_bounds(basement)
        );
        game.process_building_stashes(office, (x, y, 0)).unwrap();
        let ids = game.zombies.ordinary_ids();
        assert!(!ids.is_empty());
        for id in ids {
            assert_eq!(game.zombies.packet(id).unwrap().z, Some(-1));
        }
    }

    #[test]
    fn west_point_stash_boards_and_sheets_survive_repeat_and_cold_load() {
        use super::super::topology::Form;
        let mut game = game();
        let world = game.map.clone().unwrap();
        let at = (11981, 6943, 0);
        let id = world.building_id_at(at.0, at.1, 0).unwrap();
        let bounds = world.building_bounds_at(at.0, at.1, 0).unwrap();
        let (a, b, c, d) = bounds;
        game.queue_stash("WpStashMap12").unwrap();
        game.positions.insert(1, (11981., 6943., 0.));
        for wx in (a - 1) / 8..=(c + 1) / 8 {
            for wy in (b - 1) / 8..=(d + 1) / 8 {
                game.animal_chunk(1, wx, wy);
            }
        }
        game.outbox.clear();
        game.process_building_stashes(id, at).unwrap();
        let mut saved = Vec::new();
        let (mut boards, mut sheets) = (0, 0);
        for x in a - 1..=c + 1 {
            for y in b - 1..=d + 1 {
                for z in -32..31 {
                    let pos = (x, y, z);
                    for (slot, row) in game.object_rows(pos).iter().enumerate() {
                        match &row.form {
                            Form::Barricade { planks, .. } => {
                                assert!(world.square(x, y, z).unwrap().room.is_none());
                                let count = planks.iter().filter(|&&hp| hp == 1000).count();
                                assert!((1..=3).contains(&count));
                                assert_eq!(row.health, 1000 * count as i32);
                                boards += 1;
                            }
                            Form::Sheet { open, .. } => {
                                assert!(!open);
                                sheets += 1;
                            }
                            _ => continue,
                        }
                        let index = game.site(pos).unwrap().dynamic_index(slot);
                        let payload =
                            row.body(None)
                                .to_remote(row.visible_sprite(), pos, index as i32);
                        assert_eq!(
                            game.outbox
                                .iter()
                                .filter(
                                    |p| p.kind == PacketType::AddItemToMap && p.payload == payload
                                )
                                .count(),
                            1,
                            "{pos:?}"
                        );
                        saved.push((pos, row.id, serde_json::to_vec(row).unwrap()));
                    }
                }
            }
        }
        assert!(boards > 0 && sheets > 0);
        assert_eq!(
            game.outbox
                .iter()
                .filter(|p| p.kind == PacketType::AddItemToMap)
                .count(),
            saved.len()
        );
        game.outbox.clear();
        game.queue_stash("WpStashMap12").unwrap();
        game.process_building_stashes(id, at).unwrap();
        assert!(game.outbox.is_empty());
        let next = game.next_object_id();
        let mut fresh = Game::new(game.inventory);
        fresh.set_world(world);
        fresh.load_topology(None).unwrap();
        assert_eq!(fresh.next_object_id(), next);
        for (pos, id, bytes) in saved {
            let row = fresh
                .object_rows(pos)
                .iter()
                .find(|row| row.id == id)
                .unwrap();
            assert_eq!(serde_json::to_vec(row).unwrap(), bytes);
        }
    }

    #[test]
    fn installed_stash_furniture_templates() {
        let game = game();
        let world = game.map.as_ref().unwrap();
        let mut count = 0;
        for (name, stash) in world.stashes() {
            for c in stash.containers.iter().filter(|c| c.item.is_none()) {
                count += 1;
                assert!(
                    c.kind.is_some()
                        && c.sprite
                            .as_deref()
                            .and_then(|s| world.tiles().sprite_id(s))
                            .is_some(),
                    "{name}: {c:?}"
                );
            }
        }
        assert_eq!(count, 29);
    }

    #[test]
    fn stash_crate_streams_once_and_reloads_with_same_inventory() {
        let mut game = game();
        let world = game.map.clone().unwrap();
        let at = (12643, 3228, 0);
        let id = world.building_id_at(12643, 3226, 0).unwrap();
        game.queue_stash("LouisvilleStashMap2").unwrap();
        game.positions.insert(1, (12643., 3226., 0.));
        game.animal_chunk(1, 12643 / 8, 3228 / 8);
        game.outbox.clear();
        for _ in 0..2 {
            game.process_building_stashes(id, (12643, 3226, 0)).unwrap();
        }
        assert_eq!(
            game.outbox
                .iter()
                .filter(|p| p.kind == PacketType::AddItemToMap)
                .count(),
            1
        );
        let row = game
            .object_rows(at)
            .iter()
            .find(|r| matches!(r.form, super::super::topology::Form::StashStorage { .. }))
            .unwrap();
        assert_eq!(row.container(), Some(("SurvivorCrate".to_owned(), 50)));
        let durable = row.id;
        let contents = game.inventory.built_contents(durable).unwrap();
        assert!(contents.explored && !contents.items.is_empty());
        let mut fresh = Game::new(game.inventory);
        fresh.set_world(world);
        fresh.load_topology(None).unwrap();
        assert_eq!(
            fresh
                .object_rows(at)
                .iter()
                .filter(|r| r.id == durable)
                .count(),
            1
        );
        assert_eq!(fresh.inventory.built_contents(durable).unwrap(), contents);
    }

    #[test]
    fn installed_cache_bag_sites_and_nested_inventory() {
        let mut game = game();
        let world = game.map.clone().unwrap();
        let mut counts = [0; 3];
        let mut found = [0; 3];
        let mut ids = std::collections::HashSet::new();
        for (name, stash) in world.stashes() {
            let (x, y) = stash.target;
            for container in stash.containers.iter().filter(|c| c.item.is_some()) {
                let n = if container.room.is_some() {
                    1
                } else if container.at.is_some() {
                    2
                } else {
                    0
                };
                counts[n] += 1;
                let bag = game
                    .inventory
                    .build_stash_bag(
                        container.item.as_deref().unwrap(),
                        stash.spawn_table.as_deref().unwrap(),
                        container.kind.as_deref(),
                        [x as f32, y as f32, 0.],
                    )
                    .unwrap_or_else(|e| panic!("{name}: {e:?}"));
                assert!(ids.insert(bag.id()));
                let contents = bag.bag().unwrap().contents;
                assert!(contents.items.iter().all(|i| ids.insert(i.id())));
                let Some(id) = world.building_id_at(x, y, 0) else {
                    continue;
                };
                let rooms = world.building_rooms(id);
                let mut rng = game.aperture_rng((x, y, 0), 0x6a53);
                let Some(at) =
                    world.with_square_reads(|| game.stash_site(&rooms, container, &mut rng))
                else {
                    continue;
                };
                found[n] += 1;
                if let Some([a, b, c]) = container.at {
                    assert_eq!(at, (a, b, c));
                }
                if let Some(room) = &container.room {
                    assert!(rooms.iter().any(|(_, r)| &r.name == room
                        && r.level == at.2
                        && r.rectangles
                            .iter()
                            .any(|&(a, b, w, h)| (a..a + w).contains(&at.0)
                                && (b..b + h).contains(&at.1))));
                }
            }
        }
        assert_eq!(counts, [17, 11, 2]);
        assert_eq!(found, counts);
    }

    #[test]
    fn retained_kitchen_gets_committed_counter_additions_only_once() {
        let mut game = game();
        let at = (12841, 3593, 0);
        let id = game
            .map
            .as_ref()
            .unwrap()
            .building_id_at(at.0, at.1, 0)
            .unwrap();
        let sites = [
            (12837, 3597, 0, 2),
            (12839, 3597, 0, 1),
            (12840, 3597, 0, 1),
            (12841, 3597, 0, 1),
        ];
        let before = game.inventory.explore_map_storage(&sites).unwrap();
        game.queue_stash("LouisvilleStashMap1").unwrap();
        game.positions.insert(1, (12841., 3593., 0.));
        for (x, y, _, _) in sites {
            game.animal_chunk(1, x / 8, y / 8);
        }
        game.outbox.clear();
        game.process_building_stashes(id, at).unwrap();
        let after = game.inventory.explore_map_storage(&sites).unwrap();
        let mut expected = Vec::new();
        for ((site, old), (_, new)) in before.iter().zip(&after) {
            let retained = &old[0].items;
            let stored = &new[0].items;
            assert!(stored.starts_with(retained));
            let added = &stored[retained.len()..];
            if added.is_empty() {
                continue;
            }
            let (x, y, z, index) = *site;
            expected.push(nec_proto::inventory::encode_add_items(
                &ContainerId::ObjectContainer {
                    x,
                    y,
                    z: z as i8,
                    index,
                    container_index: 0,
                },
                added,
            ));
        }
        assert!(!expected.is_empty());
        game.process_building_stashes(id, at).unwrap();
        assert_eq!(
            game.outbox
                .iter()
                .filter(|p| p.kind == PacketType::AddInventoryItemToContainer)
                .map(|p| p.payload.clone())
                .collect::<Vec<_>>(),
            expected
        );
        assert_eq!(game.inventory.explore_map_storage(&sites).unwrap(), after);
    }

    #[test]
    fn louisville_read_places_one_persistent_populated_bag() {
        let mut game = game();
        let world = game.map.clone().unwrap();
        let name = "LouisvilleStashMap1";
        let at = (12841, 3593, 0);
        let id = world.building_id_at(at.0, at.1, at.2).unwrap();
        game.queue_stash(name).unwrap();
        game.positions.insert(1, (12841., 3593., 0.));
        let bags = |game: &Game| {
            let mut rows = Vec::new();
            for wx in 1602..=1608 {
                for wy in 446..=452 {
                    for ((x, y, z), items) in game.inventory.floor_items_in_chunk(wx, wy) {
                        let (x, y) = (wx * 8 + i32::from(x), wy * 8 + i32::from(y));
                        if world.building_id_at(x, y, z) != Some(id) {
                            continue;
                        }
                        for item in items {
                            assert!(item.ignore_remove_sandbox);
                            assert_eq!(item.offset.2, 0.);
                            let bag = item.record.bag().unwrap();
                            assert!(!bag.contents.items.is_empty());
                            let mut unique = std::collections::HashSet::from([item.record.id()]);
                            assert!(bag.contents.items.iter().all(|i| unique.insert(i.id())));
                            assert_eq!(
                                game.inventory
                                    .catalog()
                                    .info(item.record.registry_id())
                                    .unwrap()
                                    .full_type,
                                "Base.Bag_DuffelBagTINT"
                            );
                            rows.push((x, y, z, item.record));
                        }
                    }
                }
            }
            rows
        };
        game.process_building_stashes(id, at).unwrap();
        let first = bags(&game);
        assert_eq!(first.len(), 1);
        assert_eq!(
            game.inventory.store().meta(&format!("{PREFIX}{name}")),
            Some(vec![EXPLORED])
        );
        let mut fresh = Game::new(game.inventory);
        fresh.set_world(world.clone());
        fresh.positions.insert(1, (12841., 3593., 0.));
        fresh.queue_stash(name).unwrap();
        fresh.process_building_stashes(id, at).unwrap();
        assert_eq!(bags(&fresh), first);
    }

    #[test]
    fn queued_before_arrival_excludes_story_only_once() {
        let mut game = game();
        let world = game.map.clone().unwrap();
        let id = world.building_id_at(AT.0, AT.1, 0).unwrap();
        let key = format!("{PREFIX}{NAME}");
        let marker = format!("story:trashed:{}:{}:{}", id.cell.0, id.cell.1, id.index);
        game.on_read_annotated_map(&[0, 8, b'x']).unwrap();
        game.queue_stash("not a stock name").unwrap();
        assert!(game
            .inventory
            .store()
            .meta_entries(PREFIX)
            .unwrap()
            .is_empty());
        let mut bytes = Vec::new();
        put_utf(&mut bytes, NAME);
        game.on_read_annotated_map(&bytes).unwrap();
        game.on_read_annotated_map(&bytes).unwrap();
        assert_eq!(game.inventory.store().meta(&key), Some(vec![PENDING]));
        assert!(game.inventory.store().meta(&marker).is_none());
        game.pending_stashes = None;
        game.positions.insert(1, (8246., 11568., 0.));
        game.prepare_trashed_building(id, AT).unwrap();
        assert_eq!(game.inventory.store().meta(&key), Some(vec![EXPLORED]));
        assert_eq!(game.inventory.store().meta(&marker), Some(vec![0]));
        for (i, room) in world.building_rooms(id) {
            if !room.name.eq_ignore_ascii_case("emptyoutside") {
                assert!(game
                    .inventory
                    .store()
                    .meta(&room_visit(id.cell, i))
                    .is_some());
            }
        }
        game.mark_visited_room(AT.0, AT.1, 0);
        game.queue_stash(NAME).unwrap();
        assert_eq!(game.inventory.store().meta(&key), Some(vec![EXPLORED]));
    }

    #[test]
    fn visited_target_consumes_read_without_exploring_remaining_rooms() {
        let mut game = game();
        game.positions.insert(1, (8246., 11568., 0.));
        game.mark_visited_room(AT.0, AT.1, 0);
        let before = game
            .inventory
            .store()
            .meta_entries("room-visited/")
            .unwrap();
        assert_eq!(before.len(), 1);
        game.queue_stash(NAME).unwrap();
        assert_eq!(
            game.inventory.store().meta(&format!("{PREFIX}{NAME}")),
            Some(vec![VISITED])
        );
        assert_eq!(
            game.inventory
                .store()
                .meta_entries("room-visited/")
                .unwrap(),
            before
        );
    }

    #[test]
    fn activated_house_and_overlapping_basement_have_separate_decisions() {
        let mut game = game();
        let world = game.map.clone().unwrap();
        let media = nec_game::find_media_dir().unwrap();
        let map = &world.authored_maps()[0];
        let library = nec_world::basements::Library::load(&media, map, world.tiles()).unwrap();
        let placements = library.select(map, "evhTnMzYvFoUKCDl").unwrap();
        world.install_basements(&library, &placements).unwrap();
        let house = world.building_id_at(AT.0, AT.1, 0).unwrap();
        let basement = world.building_id_at(8236, 11552, -1).unwrap();
        assert_ne!(house, basement);
        let marker =
            |id: BuildingId| format!("story:trashed:{}:{}:{}", id.cell.0, id.cell.1, id.index);
        let bounds = world.building_bounds_at(8236, 11552, -1).unwrap();
        game.set_zombie_seed(52649515);
        assert!(
            bounds.0 - 1 <= 8236 && 8236 <= bounds.2 && bounds.1 - 1 <= 11551 && 11551 <= bounds.3
        );
        game.positions.insert(1, (8246., 11568., 0.));
        game.queue_stash(NAME).unwrap();
        game.prepare_trashed_building(house, AT).unwrap();
        assert_eq!(game.inventory.store().meta(&marker(house)), Some(vec![0]));
        let before = world.square(8236, 11551, 0).unwrap();
        let door = before.sprites[3];
        assert!(matches!(
            world.tiles().class_of(door),
            Some(nec_world::ObjectClass::Door(_))
        ));
        game.prepare_trashed_building(basement, (8236, 11552, -1))
            .unwrap();
        assert!(!world
            .square(8236, 11551, 0)
            .unwrap()
            .sprites
            .contains(&door));
        assert_eq!(
            game.inventory.store().meta(&marker(basement)),
            Some(vec![1])
        );
    }

    #[test]
    fn timed_map_read_uses_owned_item_only_at_completion() {
        let mut game = game();
        game.prepare_character(7, "reader", 0, &[], &[], &[])
            .unwrap();
        game.positions.insert(7, (10755., 9413., 0.));
        let registry = game.inventory.catalog().lookup("Base.RosewoodMap").unwrap();
        let map = game.inventory.build_item(registry, 301).unwrap();
        assert!(map.stash_map().is_none());
        let map = map.with_stash_map(NAME, "Annotated Map", &[]).unwrap();
        assert_eq!(map.item_stats_fields().unwrap().wet_cooldown, Some(0.0));
        assert_eq!(map.stash_map().as_deref(), Some(NAME));
        let inv = ContainerId::PlayerInventory { player: 7 };
        game.inventory.insert_item(&inv, map.clone()).unwrap();
        assert!(game.complete_map_read(7, &inv, 302).is_err());
        let mut wire = vec![3, State::Request as u8, 0, 0];
        put_utf(&mut wire, "ISReadMapItem");
        put_utf(&mut wire, "");
        put_i32(&mut wire, 1);
        wire.push(1);
        put_utf(&mut wire, "item");
        wire.push(6);
        wire.extend(inv.encode());
        put_i32(&mut wire, 301);
        game.on_net_timed_action("127.0.0.1:62231".parse().unwrap(), 7, &wire);
        let response = |g: &Game| {
            NetTimedAction::decode(
                &g.outbox
                    .iter()
                    .rev()
                    .find(|p| p.kind == PacketType::NetTimedAction)
                    .unwrap()
                    .payload,
            )
            .unwrap()
        };
        let start = response(&game);
        assert_eq!(start.state, State::Accept);
        let key = format!("{PREFIX}{NAME}");
        assert!(game.inventory.store().meta(&key).is_none());
        game.skew_ms += start.duration.unwrap() as u64 + 1;
        game.tick();
        assert_eq!(response(&game).state, State::Done);
        assert_eq!(game.inventory.store().meta(&key), Some(vec![PENDING]));
        assert_eq!(game.own_inventory_item(7, &inv, 301), Some(map));
    }
}
