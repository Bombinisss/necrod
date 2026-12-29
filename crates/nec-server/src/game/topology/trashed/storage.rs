//! RBTrashed visits the contents that already exist. ServerMap loads one
//! 64-square cell at a time. In the last cell the building story precedes
//! LoadGridsquare's normal fill, so empty shelves must stay explored.
use super::*;
use nec_game::loot::Rng;

type Cell = (i32, i32);
type Site = (i32, i32, i32, i16);

#[derive(Default)]
pub(super) struct Storage {
    sites: Vec<(Site, usize, bool)>,
    free: BTreeMap<usize, Vec<At>>,
}
pub(super) fn cell(at: At) -> Cell {
    (at.0.div_euclid(64), at.1.div_euclid(64))
}

fn choose<T: Copy>(options: &[T], rng: &mut Rng) -> Option<T> {
    options
        .get(rng.below(options.len() as u32) as usize)
        .copied()
}

#[derive(PartialEq, Debug)]
enum Outcome {
    Keep,
    Remove,
    Scatter,
}
fn outcome(secondary: bool, kind: &str, home: bool, amount: u32, rng: &mut Rng) -> Outcome {
    if secondary {
        return if rng.below(100) < 80 {
            Outcome::Remove
        } else {
            Outcome::Keep
        };
    }
    if rng.below(200) < amount && !home {
        Outcome::Remove
    } else if rng.below(100) < amount && kind != "moveable" {
        Outcome::Scatter
    } else {
        Outcome::Keep
    }
}

impl Storage {
    pub(super) fn observe(
        &mut self,
        game: &Game,
        world: &nec_world::WorldMap,
        at: At,
        site: &nec_world::ChunkSquare,
    ) {
        let Some((_, room)) = world.room_id_at(at.0, at.1, at.2) else {
            return;
        };
        self.observe_free(game, world, room, at, site);
        let tiles = world.tiles();
        for (i, &sprite) in site.sprites.iter().enumerate() {
            let Some(spec) = tiles.containers_of(sprite) else {
                continue;
            };
            if spec.is_trash_can && !spec.freezer {
                continue;
            }
            self.sites
                .push(((at.0, at.1, at.2, i as i16), room, spec.is_trash_can));
        }
    }

    fn observe_free(
        &mut self,
        game: &Game,
        world: &nec_world::WorldMap,
        room: usize,
        at: At,
        site: &nec_world::ChunkSquare,
    ) {
        let tiles = world.tiles();
        if site.sprites.len() == 1
            && tiles.supports_standing(&site.sprites)
            && !tiles.is_stair(site.sprites[0])
            && !tiles.blocks_foot_traffic(site.sprites[0])
            && game.object_rows(at).is_empty()
        {
            self.free.entry(room).or_default().push(at);
        }
    }

    // Only the source squares within the scan can lose items. Random-room
    // destinations may lie outside that rectangle in the same IsoBuilding.
    pub(super) fn collect_destinations(
        &mut self,
        game: &Game,
        world: &nec_world::WorldMap,
        owner: nec_world::BuildingId,
    ) {
        if self.sites.is_empty() {
            return;
        }
        self.free.clear();
        let mut chunks = BTreeSet::new();
        for (room, r) in world.building_rooms(owner) {
            if r.name.eq_ignore_ascii_case("emptyoutside") {
                continue;
            }
            self.free.entry(room).or_default();
            for (x, y, w, h) in r.rectangles {
                for wx in x.div_euclid(8)..=(x + w - 1).div_euclid(8) {
                    for wy in y.div_euclid(8)..=(y + h - 1).div_euclid(8) {
                        if game.server_cell_loaded(wx * 8, wy * 8) {
                            chunks.insert((wx, wy));
                        }
                    }
                }
            }
        }
        for (wx, wy) in chunks {
            let Some(chunk) = world.chunk(wx, wy) else {
                continue;
            };
            for site in &chunk.squares {
                if site.room.is_none() || site.sprites.len() != 1 {
                    continue;
                }
                let at = (
                    wx * 8 + i32::from(site.x),
                    wy * 8 + i32::from(site.y),
                    site.z,
                );
                if game.services.has_safehouse_at(at.0, at.1) {
                    continue;
                }
                let Some((cell, room)) = world.room_id_at(at.0, at.1, at.2) else {
                    continue;
                };
                if cell == owner.cell && self.free.contains_key(&room) {
                    self.observe_free(game, world, room, at, site);
                }
            }
        }
    }

    fn destination(&self, room: usize, at: At, rng: &mut Rng, used: bool) -> Option<At> {
        let same = self.free.get(&room).map(Vec::as_slice).unwrap_or_default();
        let adjacent = || {
            same.iter()
                .copied()
                .filter(|p| p.0.abs_diff(at.0) <= 1 && p.1.abs_diff(at.1) <= 1 && *p != at)
                .collect::<Vec<_>>()
        };
        let other = |rng: &mut Rng| {
            let list = self
                .free
                .values()
                .nth(rng.below(self.free.len() as u32) as usize)?;
            choose(list, rng)
        };
        if used {
            let mut sq = choose(&adjacent(), rng);
            if sq.is_none() || rng.below(3) == 0 {
                sq = choose(same, rng)
            }
            if sq.is_none() || rng.below(5) == 0 {
                sq = other(rng)
            }
            sq
        } else if rng.below(3) != 0 {
            choose(&adjacent(), rng)
        } else if rng.below(5) != 0 {
            other(rng)
        } else {
            choose(same, rng)
        }
    }

    pub(super) fn apply(
        &self,
        game: &mut Game,
        rooms: &[(usize, nec_world::Room)],
        chance: u32,
        edits: &mut Vec<ItemEdit>,
        offsets: &mut HashMap<i32, (f32, f32, f32)>,
    ) -> io::Result<Vec<ContainerId>> {
        let mut explored = Vec::new();
        if self.sites.is_empty() {
            return Ok(explored);
        }
        let last = game.last_story_cell(rooms);
        let earlier: Vec<_> = self
            .sites
            .iter()
            .filter_map(|&(site, _, trash)| {
                let (x, y, z, _) = site;
                (!trash && Some(cell((x, y, z))) != last).then_some(site)
            })
            .collect();
        game.sample_carried_food_clock();
        game.inventory
            .explore_map_storage(&earlier)
            .map_err(storage_error)?;
        for &((x, y, z, index), room, trash) in &self.sites {
            let at = (x, y, z);
            let slots = match game.inventory.object_containers(x, y, z, index) {
                Ok(s) => s,
                Err(Reject::NoSuchContainer(_)) => continue,
                Err(e) => return Err(storage_error(e)),
            };
            for (slot, data) in slots.into_iter().enumerate().take(2) {
                if slot == 0 && trash {
                    continue;
                }
                let id = ContainerId::ObjectContainer {
                    x,
                    y,
                    z: z as i8,
                    index,
                    container_index: slot as i16,
                };
                let mut rng =
                    game.aperture_rng(at, index ^ if slot == 0 { 0x6500 } else { 0x6600 });
                for mut item in data.items {
                    let Some(info) = game.inventory.catalog().info(item.registry_id()) else {
                        continue;
                    };
                    let script = &info.script;
                    let decision = outcome(
                        slot == 1,
                        &script.kind,
                        info.full_type == "Base.VHS_Home",
                        factor(z, chance),
                        &mut rng,
                    );
                    if decision == Outcome::Keep {
                        continue;
                    }
                    let removed = ItemEdit {
                        container: id.clone(),
                        remove: Some(item.id()),
                        insert: None,
                    };
                    let target = if decision == Outcome::Remove {
                        edits.push(removed);
                        if slot != 0 {
                            continue;
                        }
                        let replacement = script.replace_on_use.as_ref().or_else(|| {
                            script
                                .replace_on_deplete
                                .as_ref()
                                .filter(|_| script.kind == "drainable")
                        });
                        let Some(name) = replacement else { continue };
                        let Some(reg) =
                            game.inventory.catalog().lookup(name).or_else(|| {
                                game.inventory.catalog().lookup(&format!("Base.{name}"))
                            })
                        else {
                            continue;
                        };
                        let Some(to) =
                            self.destination(room, at, &mut rng, script.replace_on_use.is_some())
                        else {
                            continue;
                        };
                        let new_id = game.inventory.allocate_container_id();
                        let Some(new) = game.inventory.build_item(reg, new_id) else {
                            continue;
                        };
                        item = new;
                        to
                    } else {
                        let Some(to) = self.destination(room, at, &mut rng, false) else {
                            continue;
                        };
                        distress(game, &mut item, &mut rng);
                        edits.push(removed);
                        to
                    };
                    if let Some(spawn) = game.inventory.catalog().info(item.registry_id()) {
                        if !game
                            .inventory
                            .story_item_allowed(&game.sandbox, &spawn.full_type)
                        {
                            continue;
                        }
                    }
                    let mut offset = || 0.2 + rng.below(6000) as f32 / 10000.;
                    offsets.insert(item.id(), (offset(), offset(), 0.));
                    edits.push(ItemEdit {
                        container: ContainerId::Floor {
                            x: target.0,
                            y: target.1,
                            z: target.2 as i8,
                            squares: Vec::new(),
                        },
                        remove: None,
                        insert: Some(item),
                    });
                }
                explored.push(id);
            }
        }
        Ok(explored)
    }
}

fn storage_error(err: Reject) -> io::Error {
    io::Error::other(format!("trashed storage: {err:?}"))
}

impl Game {
    // When multiple cells enter the server view at once, use distance to the
    // nearest player as a deterministic tie breaker for the load order.
    pub(in crate::game) fn last_story_cell(
        &self,
        rooms: &[(usize, nec_world::Room)],
    ) -> Option<Cell> {
        let mut cells = BTreeSet::new();
        for (_, room) in rooms {
            for &(x, y, w, h) in &room.rectangles {
                for cx in (x - 1).div_euclid(64)..=(x + w).div_euclid(64) {
                    for cy in (y - 1).div_euclid(64)..=(y + h).div_euclid(64) {
                        cells.insert((cx, cy));
                    }
                }
            }
        }
        cells
            .into_iter()
            .max_by_key(|&cell| self.story_cell_rank(cell))
    }

    pub(in crate::game) fn story_cell_rank(&self, (cx, cy): Cell) -> (u64, u32) {
        let distance = self
            .positions
            .values()
            .map(|&(x, y, _)| {
                // ServerMap.DistToCellComparator measures the closest
                // point on the cell, including the far edge.
                let (left, top) = ((cx * 64) as f32, (cy * 64) as f32);
                let dx = x - x.clamp(left, left + 64.);
                let dy = y - y.clamp(top, top + 64.);
                (dx * dx + dy * dy).to_bits()
            })
            .min()
            .unwrap_or(0);
        (self.story_arrival((cx, cy)), distance)
    }
}

// ItemPickerJava.trashItemLooted rolls the item and head before using
// their updated values to bound the floating-point attribute.
fn distress_condition(
    item: &mut ItemRecord,
    script: &nec_game::scripts::ItemScript,
    show_condition: bool,
    rng: &mut Rng,
) {
    use crate::game::medical::crafting::{attribute_value, max_sharpness, weapon_attributes};

    if (show_condition || (script.kind == "weapon" && script.weapon.physics_object.is_none()))
        && rng.below(100) < 50
    {
        item.set_condition(1);
    }
    let Some(mut attrs) = weapon_attributes(item, script) else {
        return;
    };
    let max = attribute_value(&attrs, 2).unwrap_or(i32::from(script.condition_max));
    let mut changed = false;
    if let Some((_, value)) = attrs.iter_mut().find(|(id, _)| *id == 1) {
        let condition = 1 + rng.below((max.max(1) - 1) as u32) as i32;
        *value = condition.to_be_bytes();
        changed = true;
    }
    if let Some(index) = attrs.iter().position(|(id, _)| *id == 0) {
        let fraction = rng.below(1 << 24) as f32 / (1 << 24) as f32;
        attrs[index].1 = (fraction * max_sharpness(item, script, &attrs)).to_be_bytes();
        changed = true;
    }
    if changed {
        if let Some(updated) = item.with_weapon_attributes(&attrs) {
            *item = updated;
        }
    }
}

fn distress(game: &Game, item: &mut ItemRecord, rng: &mut Rng) {
    distress_item(game, item, rng, false)
}

pub(super) fn distress_item(game: &Game, item: &mut ItemRecord, rng: &mut Rng, rats: bool) {
    let catalog = game.inventory.catalog();
    let Some(info) = catalog.info(item.registry_id()) else {
        return;
    };
    let script = &info.script;
    let tagged = |tag: &str| {
        script.tags.iter().any(|name| {
            name.rsplit(':')
                .next()
                .is_some_and(|s| s.eq_ignore_ascii_case(tag))
        })
    };
    if !rats {
        distress_condition(item, script, tagged("showcondition"), rng);
    } else if tagged("showcondition") && rng.below(100) < 75 {
        let max = u32::from(script.condition_max);
        let loss = if rng.below(4) == 0 {
            0
        } else {
            rng.below(max).min(rng.below(max)).min(rng.below(max))
        };
        item.set_condition(1 + loss as u8);
    }
    if script.kind == "drainable" {
        let uses = if rng.below(100) < 75 {
            1
        } else {
            let max = nec_game::item_build::full_uses(script.use_delta) as u32;
            let roll = rng.below(max);
            1 + if tagged("lessfull") {
                roll.min(rng.below(max))
            } else {
                roll
            } as i32
        };
        if let Some(new) = catalog.with_item_uses(item, uses) {
            *item = new;
        }
    }
    if !script.cosmetic && matches!(script.kind.as_str(), "clothing" | "alarmclockclothing") {
        wear_garment(game, item, script, rng, if rats { [25,95,10,95] } else { [10,50,10,50] });
    }
    if let Some(mut food) = item.food() {
        if script.loot.canned && script.food.cant_eat
            || !rats
                && (tagged("vermin")
                    || food.dangerous_uncooked && !food.cooked
                    || rng.below(100) >= 75)
        {
            return;
        }
        let base = food.base_hunger.unwrap_or(script.food.hunger_change / 100.);
        let hunger = (-100. * base).min(-100. * food.hunger_change.unwrap_or(base)) + 0.1;
        let portion = if hunger >= 4. {
            match rng.below(8) {
                0 => 0.75,
                1 | 2 => 0.5,
                _ => 0.25,
            }
        } else if hunger >= 2. {
            0.5
        } else {
            return;
        };
        crate::game::medical::consumption::scale_food_remainder(&mut food, portion);
        if let Some(new) = item.with_food(&food) {
            *item = new;
        }
    }
}

impl Game {
    pub(in crate::game) fn wear_story_clothing(&self, item: &mut ItemRecord, rng: &mut Rng, chances: [u32; 4]) {
        let Some(info) = self.inventory.catalog().info(item.registry_id()) else { return };
        let script = &info.script;
        if !script.cosmetic && matches!(script.kind.as_str(), "clothing" | "alarmclockclothing") {
            wear_garment(self, item, script, rng, chances);
        }
    }
}

// Clothing.randomizeCondition. Stains are sampled with
// replacement. Hitting a part with an existing hole costs no more condition.
fn wear_garment(
    game: &Game,
    item: &mut ItemRecord,
    script: &nec_game::scripts::ItemScript,
    rng: &mut Rng,
    [wet, dirt, blood, holes]: [u32; 4],
) {
    let Some(mut tail) = item
        .clothing()
        .or_else(|| item.alarm_clothing().map(|a| a.clothing))
    else {
        return;
    };
    if rng.below(100) < wet {
        tail.wetness = Some(rng.below(100) as f32);
    }
    let mut parts = Vec::new();
    for name in &script.blood_location {
        if matches!(name.as_str(), "Back" | "Bag") {
            parts.push(17);
        }
        parts.extend(
            nec_game::body_damage::coverage(name)
                .into_iter()
                .map(|p| p as usize),
        );
    }
    if let Some(mut v) = game
        .inventory
        .item_visual(item)
        .filter(|_| !parts.is_empty())
    {
        for (layer, chance) in [(1, dirt), (0, blood)] {
            if rng.below(100) >= chance {
                continue;
            }
            let marks = &mut v.arrays[layer];
            marks.resize(18, 0);
            for _ in &parts {
                let part = parts[rng.below(parts.len() as u32) as usize];
                marks[part] = ((1 + rng.below(100)) * 255 / 100) as u8;
            }
            let level = parts.iter().map(|&p| marks[p] as f32 / 255.).sum::<f32>() * 100.
                / parts.len() as f32;
            if layer == 1 {
                tail.dirtyness = Some(level)
            } else {
                tail.blood_level = Some(level)
            }
        }
        if rng.below(100) < holes {
            let mut condition = item.condition().unwrap_or(script.condition_max);
            if script.can_have_holes {
                let loss = (script.condition_max / parts.len() as u8).max(1);
                for _ in 0..rng.below(parts.len() as u32 + 1) {
                    let part = parts[rng.below(parts.len() as u32) as usize];
                    v.arrays[2].resize(18, 0);
                    if v.arrays[2][part] == 0 {
                        v.arrays[2][part] = 255;
                        condition = condition.saturating_sub(loss);
                    }
                }
            } else if condition > 0 {
                condition = 1 + rng.below(condition.into()) as u8;
            }
            item.set_condition(condition);
        }
        item.set_visual(&v);
    }
    item.set_clothing_tail(&tail);
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn scattered_attributes_use_saved_limits_and_keep_other_fields() {
        let mut script = nec_game::scripts::ItemScript::default();
        script.kind = "weapon".into();
        script.condition_max = 20;
        script.head_condition = Some(10);
        script.head_condition_max = Some(10);
        script.sharpness = Some(1.);
        let original = ItemRecord::fresh(1, 123)
            .with_weapon_attributes(&[(2, 8i32.to_be_bytes()), (4, 3i32.to_be_bytes())])
            .unwrap();
        let mut rng = Rng::new(67);
        let mut seen = [false; 7];
        let mut ordinary = [false; 2];
        for _ in 0..256 {
            let mut item = original.clone();
            distress_condition(&mut item, &script, false, &mut rng);
            assert_eq!(item.id(), original.id());
            let attrs = item.weapon_attributes().unwrap();
            let read = |key| attrs.iter().find(|a| a.0 == key).unwrap().1;
            let head = i32::from_be_bytes(read(1));
            assert!((1..8).contains(&head));
            seen[head as usize - 1] = true;
            assert_eq!(i32::from_be_bytes(read(2)), 8);
            assert_eq!(i32::from_be_bytes(read(4)), 3);
            let value = f32::from_be_bytes(read(0));
            assert!((0.0..head as f32 / 8.).contains(&value));
            assert!(matches!(item.condition(), None | Some(1)));
            ordinary[usize::from(item.condition().is_some())] = true;
        }
        assert_eq!(seen, [true; 7]);
        assert_eq!(ordinary, [true; 2]);

        script.head_condition = None;
        script.head_condition_max = None;
        script.weapon.physics_object = Some("fixture".into());
        for _ in 0..64 {
            let mut item = ItemRecord::fresh(1, 123);
            item.set_condition(5).unwrap();
            distress_condition(&mut item, &script, false, &mut rng);
            assert_eq!(item.condition(), Some(5));
            let attrs = item.weapon_attributes().unwrap();
            assert_eq!(attrs.len(), 1);
            assert!((0.0..0.25).contains(&f32::from_be_bytes(attrs[0].1)));
        }
        script.sharpness = None;
        let mut plain = ItemRecord::fresh(1, 123);
        let before = plain.clone();
        distress_condition(&mut plain, &script, false, &mut rng);
        assert_eq!(plain, before);
    }

    #[test]
    fn scattered_catalog_attributes_survive_saved_item_decoding() {
        use crate::game::medical::crafting::{attribute_value, max_sharpness};

        let media = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
        let data = nec_game::GameData::load(&media, "Muldraugh, KY").unwrap();
        let game = Game::new(data.inventory(Box::new(nec_persist::MemoryStore::new()), 82));
        let catalog = game.inventory.catalog();
        let mut rng = Rng::new(89);
        let mut counts = [0; 3];
        for id in 0..catalog.len() as i16 {
            let script = &catalog.info(id).unwrap().script;
            if script.head_condition.is_none() && script.sharpness.is_none() {
                continue;
            }
            counts[0] += 1;
            let mut item = game
                .inventory
                .build_item(id, 123)
                .unwrap_or_else(|| panic!("missing registry {id}"));
            distress(&game, &mut item, &mut rng);
            let saved = ItemRecord::from_bytes(item.into_bytes()).unwrap();
            assert_eq!((saved.registry_id(), saved.id()), (id, 123));
            let attrs = saved.weapon_attributes().unwrap();
            if script.head_condition.is_some() {
                let max = attribute_value(&attrs, 2).unwrap_or(i32::from(script.condition_max));
                let head = attribute_value(&attrs, 1).unwrap();
                assert!((1..max.max(2)).contains(&head), "registry {id}");
                counts[1] += 1;
            }
            if script.sharpness.is_some() {
                let value = f32::from_be_bytes(attrs.iter().find(|a| a.0 == 0).unwrap().1);
                assert!((0.0..=max_sharpness(&saved, script, &attrs)).contains(&value));
                counts[2] += 1;
            }
        }
        println!("attribute scripts, decoded heads, decoded floats = {counts:?}");
        assert!(counts.into_iter().all(|n| n > 0));
    }

    #[test]
    fn scattered_food_and_garments_retain_identity_and_saved_changes() {
        let media = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
        let data = nec_game::GameData::load(&media, "Muldraugh, KY").unwrap();
        let game = Game::new(data.inventory(Box::new(nec_persist::MemoryStore::new()), 82));
        let build = |name: &str| {
            game.inventory
                .build_item(game.inventory.catalog().lookup(name).unwrap(), 123)
                .unwrap()
        };
        let shirt = build("Base.Shirt_CamoDesert");
        let apple = build("Base.Apple");
        let mut flags = [false; 5];
        let mut rng = Rng::new(67);
        for _ in 0..100 {
            let mut item = shirt.clone();
            distress(&game, &mut item, &mut rng);
            assert_eq!(item.id(), shirt.id());
            let garment = item.clothing().unwrap();
            flags[0] |= garment.dirtyness.is_some_and(|v| v > 0.);
            flags[1] |= garment.blood_level.is_some_and(|v| v > 0.);
            flags[2] |= garment.wetness.is_some_and(|v| v > 0.);
            flags[3] |= item.visual().is_some_and(|v| v.arrays[2].contains(&255));
            let mut food = apple.clone();
            distress(&game, &mut food, &mut rng);
            flags[4] |= food.food().unwrap().hunger_change > apple.food().unwrap().hunger_change;
            assert_eq!(food.id(), apple.id());
        }
        assert_eq!(flags, [true; 5]);
    }

    #[test]
    fn scattered_supplies_keep_identity_and_removed_supplies_leave_new_empties() {
        let media = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
        let data = nec_game::GameData::load(&media, "Muldraugh, KY").unwrap();
        let mut game = Game::new(data.inventory(Box::new(nec_persist::MemoryStore::new()), 82));
        let world = &data.world;
        game.set_world(world.clone());
        let mut storage = Storage::default();
        for x in 8127..=8144 {
            for y in 11727..=11748 {
                let at = (x, y, 0);
                if let Some(site) = game.site(at) {
                    storage.observe(&game, world, at, &site);
                }
            }
        }
        let &((x, y, z, index), room, _) = storage
            .sites
            .iter()
            .find(|&&(site, room, trash)| {
                !trash
                    && storage.free.get(&room).is_some_and(|tiles| {
                        tiles
                            .iter()
                            .any(|t| t.0.abs_diff(site.0) + t.1.abs_diff(site.1) == 1)
                    })
            })
            .unwrap();
        storage.sites = vec![((x, y, z, index), room, false)];
        storage.free.retain(|&k, _| k == room);
        let source = ContainerId::ObjectContainer {
            x,
            y,
            z: 0,
            index,
            container_index: 0,
        };
        let lookup = |name| data.items.lookup(name).unwrap();
        let mayo = lookup("Base.MayonnaiseFull");
        let spray = lookup("Base.GardeningSprayMilk");
        let bulb = lookup("Base.LightBulbRed");
        let jar = lookup("Base.MayonnaiseEmpty");
        let bottle = lookup("Base.GardeningSprayEmpty");
        let mut initial = HashMap::new();
        let mut seed = Vec::new();
        for reg in [mayo, spray, bulb].into_iter().cycle().take(120) {
            let id = game.inventory.allocate_container_id();
            let mut item = game.inventory.build_item(reg, id).unwrap();
            item.set_condition(10);
            initial.insert(id, reg);
            seed.push(ItemEdit {
                container: source.clone(),
                remove: None,
                insert: Some(item),
            });
        }
        let mut edits = Vec::new();
        let mut offsets = HashMap::new();
        world.with_square_reads(|| {
            game.inventory
                .commit_debris(
                    &[source.clone()],
                    &seed,
                    vec![],
                    &initial.keys().map(|&id| (id, (0., 0., 0.))).collect(),
                )
                .unwrap();
            // No valid floor: removal still consumes the original. A
            // failed scatter must leave it in place, without a new ID.
            let blocked = Storage {
                sites: storage.sites.clone(),
                free: BTreeMap::new(),
            };
            let mut rng = game.aperture_rng((x, y, z), index ^ 0x6500);
            let mut expected = Vec::new();
            let mut scatters = 0;
            for item in game.inventory.items_in(&source).unwrap() {
                let info = data.items.info(item.registry_id()).unwrap();
                match outcome(false, &info.script.kind, false, 90, &mut rng) {
                    Outcome::Remove => {
                        expected.push(item.id());
                        if item.registry_id() == mayo || item.registry_id() == spray {
                            assert!(blocked
                                .destination(room, (x, y, z), &mut rng, item.registry_id() == mayo)
                                .is_none());
                        }
                    }
                    Outcome::Scatter => {
                        scatters += 1;
                        assert!(blocked
                            .destination(room, (x, y, z), &mut rng, false)
                            .is_none());
                    }
                    Outcome::Keep => {}
                }
            }
            assert!(scatters > 0 && !expected.is_empty());
            let mut blocked_edits = Vec::new();
            blocked
                .apply(&mut game, &[], 100, &mut blocked_edits, &mut offsets)
                .unwrap();
            assert!(offsets.is_empty() && blocked_edits.iter().all(|e| e.insert.is_none()));
            assert_eq!(
                blocked_edits
                    .iter()
                    .filter_map(|e| e.remove)
                    .collect::<Vec<_>>(),
                expected
            );
            let explored = storage
                .apply(&mut game, &[], 100, &mut edits, &mut offsets)
                .unwrap();
            game.inventory
                .commit_debris(&explored, &edits, vec![], &offsets)
                .unwrap();
        });
        let mut seen = HashSet::new();
        let mut flags = [false; 6];
        for item in edits.iter().filter_map(|e| e.insert.as_ref()) {
            assert!(seen.insert(item.id()));
            let reg = item.registry_id();
            if reg == jar || reg == bottle {
                assert!(!initial.contains_key(&item.id()));
                flags[usize::from(reg == bottle)] = true;
            } else {
                assert_eq!(initial[&item.id()], reg);
                if reg == spray {
                    let uses = item.base_fields().unwrap().uses.unwrap_or(1);
                    assert!((1..=10).contains(&uses));
                    flags[2 + usize::from(uses > 1)] = true;
                } else if reg == bulb {
                    let condition = item.condition().unwrap();
                    assert!(matches!(condition, 1 | 10));
                    flags[4 + usize::from(condition == 10)] = true;
                }
            }
        }
        assert_eq!(flags, [true; 6]);
        assert!(game
            .inventory
            .items_in(&source)
            .unwrap()
            .iter()
            .all(|i| !seen.contains(&i.id())));
    }

    #[test]
    fn secondary_removal_and_primary_exceptions_use_separate_rolls() {
        let mut rng = Rng::new(827);
        let mut secondary = 0;
        for _ in 0..1000 {
            assert_ne!(
                outcome(false, "normal", true, 90, &mut rng),
                Outcome::Remove
            );
            assert_ne!(
                outcome(false, "moveable", false, 90, &mut rng),
                Outcome::Scatter
            );
            match outcome(true, "normal", true, 0, &mut rng) {
                Outcome::Scatter => panic!("secondary items are never scattered"),
                Outcome::Remove => secondary += 1,
                Outcome::Keep => {}
            }
        }
        assert!((740..860).contains(&secondary));
    }

    #[test]
    fn station_scatter_preserves_identity_and_empty_storage_survives_retry() {
        let media = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
        let data = nec_game::GameData::load(&media, "Muldraugh, KY").unwrap();
        let (store, fail) = nec_game::fixtures::store_with_failure_injection(Box::new(
            nec_persist::MemoryStore::new(),
        ));
        let mut game = Game::new(data.inventory(store, 82));
        game.set_world(data.world.clone());
        game.positions.insert(1, (8121., 11735., 0.));
        game.sandbox.maximum_looted = 100;
        game.sandbox.days_until_maximum_looted = 0;
        let world = &data.world;
        let id = world.building_id_at(8127, 11741, 0).unwrap();
        let rooms = world.building_rooms(id);
        let mut storage = Storage::default();
        for x in 8127..=8144 {
            for y in 11727..=11748 {
                if world.building_id_at(x, y, 0) != Some(id) {
                    continue;
                }
                let at = (x, y, 0);
                let site = game.site(at).unwrap();
                storage.observe(&game, world, at, &site);
            }
        }
        assert!(storage
            .sites
            .iter()
            .all(|&((x, y, _, _), _, _)| (x, y) != (8127, 11737)));
        let mut edits = Vec::new();
        let mut offsets = HashMap::new();
        let explored = storage
            .apply(&mut game, &rooms, 100, &mut edits, &mut offsets)
            .unwrap();
        let removed: HashSet<_> = edits.iter().filter_map(|e| e.remove).collect();
        let moved: Vec<_> = edits
            .iter()
            .filter_map(|e| e.insert.as_ref().map(|i| (i.id(), e.container.clone())))
            .filter(|(id, _)| removed.contains(id))
            .collect();
        assert!(!moved.is_empty());
        assert!(removed.len() > moved.len());
        let blank = explored
            .iter()
            .find(|id| matches!(id,ContainerId::ObjectContainer{x,..} if *x>=8128))
            .unwrap();
        assert!(!game.inventory.is_explored(blank).unwrap());
        fail();
        assert!(game
            .inventory
            .commit_debris(&explored, &edits, vec![], &offsets)
            .is_err());
        assert!(!game.inventory.is_explored(blank).unwrap());
        game.inventory
            .commit_debris(&explored, &edits, vec![], &offsets)
            .unwrap();
        assert!(game.inventory.is_explored(blank).unwrap());
        assert!(game.inventory.open_container(blank).unwrap().is_empty());
        for (id, location) in moved {
            assert_eq!(
                game.inventory
                    .items_in(&location)
                    .unwrap()
                    .iter()
                    .filter(|i| i.id() == id)
                    .count(),
                1
            );
            assert!(explored.iter().all(|c| game
                .inventory
                .items_in(c)
                .unwrap()
                .iter()
                .all(|i| i.id() != id)));
            let &(x, y, z) = offsets.get(&id).unwrap();
            assert!((0.2..0.8).contains(&x) && (0.2..0.8).contains(&y) && z == 0.);
        }
    }
}

#[cfg(test)]
mod overlap_tests {
    use super::*;
    #[test]
    fn arrival_precedes_stock_edge_distance_and_forgets_unloaded_cells() {
        let media = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
        let data = nec_game::GameData::load(&media, "Muldraugh, KY").unwrap();
        let mut game = Game::new(data.inventory(Box::new(nec_persist::MemoryStore::new()), 82));
        let rooms = [(
            0,
            nec_world::Room {
                name: "office".into(),
                level: 0,
                rectangles: vec![(67, 3, 2, 2), (-5, 70, 2, 2)],
            },
        )];
        game.positions.insert(1, (4., 5., 0.));
        // Squared distances to the near edges are 3600 and 3497.
        // Using cell centers would reverse them.
        assert_eq!(game.last_story_cell(&rooms), Some((1, 0)));
        game.note_story_arrivals(&[(1, 0)]);
        game.loaded_server_cells.insert((1, 0));
        game.note_story_arrivals(&[(-1, 1)]);
        game.loaded_server_cells.insert((-1, 1));
        assert_eq!(game.last_story_cell(&rooms), Some((-1, 1)));
        game.loaded_server_cells.remove(&(1, 0));
        game.note_story_arrivals(&[]);
        game.note_story_arrivals(&[(1, 0)]);
        game.loaded_server_cells.insert((1, 0));
        assert_eq!(game.last_story_cell(&rooms), Some((1, 0)));
    }

    #[test]
    fn rosewood_basement_scatters_upstairs_loot_only_inside_source_building() {
        let media = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
        let data = nec_game::GameData::load(&media, "Muldraugh, KY").unwrap();
        let mut game = Game::new(data.inventory(Box::new(nec_persist::MemoryStore::new()), 82));
        let world = &data.world;
        game.set_world(world.clone());
        game.positions.insert(1, (8089., 11545., 0.));
        game.sandbox.maximum_looted = 100;
        game.sandbox.days_until_maximum_looted = 0;
        game.sandbox.maximum_looted_building_rooms = 14;
        let basement = world.building_id_at(8082, 11550, -1).unwrap();
        let above = world.building_id_at(8082, 11550, 0).unwrap();
        assert_ne!(above, basement);
        assert_eq!(world.building_rooms(basement).len(), 14);
        assert_eq!(
            world
                .building_rooms(above)
                .iter()
                .filter(|(_, r)| r.name != "emptyoutside")
                .count(),
            128
        );
        game.prepare_trashed_building(above, (8082, 11550, 0))
            .unwrap();
        let mut group = Storage::default();
        for x in 8073..=8096 {
            for y in 11548..=11569 {
                if world.building_id_at(x, y, 0) == Some(above) {
                    let site = game.site((x, y, 0)).unwrap();
                    group.observe(&game, world, (x, y, 0), &site);
                }
            }
        }
        let sites: Vec<_> = group.sites.iter().map(|t| t.0).collect();
        let contents = |game: &mut Game| {
            game.inventory
                .explore_map_storage(&sites)
                .unwrap()
                .into_iter()
                .flat_map(|(_, bins)| {
                    bins.into_iter()
                        .flat_map(|b| b.items.into_iter().map(|item| item.id()))
                })
                .collect::<HashSet<_>>()
        };
        // The eastern fringe streams before the basement in the live route.
        let pane = |y| {
            world
                .square(8096, y, 0)
                .unwrap()
                .sprites
                .iter()
                .position(|&s| matches!(world.tiles().class_of(s), Some(ObjectClass::Window(_))))
                .unwrap() as i16
        };
        let health = nec_game::map_objects::WINDOW_HEALTH;
        for y in [11549, 11550, 11552] {
            object_state::set_window_sync(
                game.inventory.store_mut(),
                (8096, y, 0),
                pane(y),
                &WindowSync {
                    open: y == 11550,
                    locked: y != 11550,
                    destroyed: false,
                    glass_removed: false,
                    perma_locked: false,
                    health: if y == 11552 { health - 1 } else { health },
                },
            )
            .unwrap();
        }
        game.positions.insert(2, (8089., 11545., 0.));
        for wx in 8072 / 8..=8096 / 8 {
            for wy in 11522 / 8..=11569 / 8 {
                game.animal_chunk(1, wx, wy);
            }
        }
        game.outbox.clear();
        let before = contents(&mut game);
        assert!(!before.is_empty());
        game.prepare_trashed_building(basement, (8082, 11550, -1))
            .unwrap();
        let state = |y| {
            object_state::window_sync_of(game.inventory.store(), (8096, y, 0), pane(y)).unwrap()
        };
        assert!(state(11549).destroyed);
        let panes = game
            .outbox
            .iter()
            .filter(|m| m.kind == PacketType::SyncIsoObject && m.target == Target::Player(1))
            .map(|m| SyncIsoObject::decode(&m.payload).unwrap())
            .collect::<Vec<_>>();
        assert_eq!(panes.len(), 1);
        let sent = &panes[0];
        assert_eq!(
            (sent.x, sent.y, sent.z, sent.index),
            (8096, 11549, 0, pane(11549) as i8)
        );
        assert_eq!(sent.body, state(11549).encode());
        assert!(state(11550).open && !state(11550).destroyed);
        assert_eq!(state(11552).health, health - 1);
        assert!(!state(11552).destroyed);
        let after = contents(&mut game);
        assert!(after.len() < before.len());
        let snapshot = |game: &Game| {
            let mut moved = HashSet::new();
            for wx in 8072 / 8..=8096 / 8 {
                for wy in 11522 / 8..=11569 / 8 {
                    for ((x, y, z), items) in game.inventory.floor_items_in_chunk(wx, wy) {
                        for item in items {
                            let id = item.record.id();
                            if before.contains(&id) {
                                assert_eq!(
                                    world.building_id_at(
                                        wx * 8 + x as i32,
                                        wy * 8 + y as i32,
                                        z as i32
                                    ),
                                    Some(above)
                                );
                                assert!(moved.insert(id) && !after.contains(&id));
                            }
                        }
                    }
                }
            }
            moved
        };
        let moved = snapshot(&game);
        assert!(!moved.is_empty());
        let mut delivered = HashSet::new();
        let mut removals = 0;
        for message in &game.outbox {
            match message.kind {
                PacketType::AddItemToMap => {
                    assert!(message.target == Target::Player(1));
                    if message.payload.last() == Some(&0) {
                        // Plain floor clutter shares AddItemToMap with inventory drops.
                        assert!(message
                            .payload
                            .starts_with(&[1, nec_proto::map_object::CLASS_OBJECT]));
                        let sprite = i32::from_be_bytes(message.payload[2..6].try_into().unwrap());
                        assert!((0..=62)
                            .any(|i| world.tiles().sprite_id(&format!("trash_01_{i}"))
                                == Some(sprite)));
                        continue;
                    }
                    let packet =
                        nec_proto::world_item::AddItemToMap::decode(&message.payload).unwrap();
                    assert!(delivered.insert(packet.object.item.id()));
                }
                PacketType::RemoveInventoryItemFromContainer => {
                    assert!(message.target == Target::Player(1));
                    removals += 1;
                }
                _ => {}
            }
        }
        assert!(removals > 0);
        // The visibility range extends two floors above the player.
        assert!(!moved.is_disjoint(&delivered));
        game.outbox.clear();
        game.prepare_trashed_building(basement, (8082, 11550, -1))
            .unwrap();
        assert!(game.outbox.is_empty());
        assert_eq!(moved, snapshot(&game));
        assert_eq!(after, contents(&mut game));
    }
}
