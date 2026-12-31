//! Building-wide RBBasic floor items, selected once across all streamed floors.
use super::*;
use nec_world::{Room, WorldMap};

type Site = (i32, i32, i32);
const EXTRAS: [&str; 6] = [
    "Base.CatFoodBag",
    "Base.CatTreats",
    "Base.DogChew",
    "Base.DogFoodBag",
    "Base.Leash",
    "Base.DogTag_Pet",
];
const TOOLS: [&str; 3] = ["Base.Tongs", "Base.Bellows", "Base.FireplacePoker"];

fn pet_room<'a>(rooms: &'a [(usize, Room)], rng: &mut Rng) -> Option<&'a Room> {
    let find = |name: &str| {
        rooms
            .iter()
            .find(|(_, r)| r.name.eq_ignore_ascii_case(name))
            .map(|(_, r)| r)
    };
    let kitchen = find("kitchen");
    let hall = find("hall");
    // Stock tests for a missing room, then tries hall before kitchen.
    if (kitchen.is_some() && hall.is_some()) || rng.below(20) != 0 {
        return None;
    }
    if rng.below(2) == 0 {
        hall.or(kitchen)
    } else {
        kitchen
    }
}

fn pet_items(sites: &[Site], rng: &mut Rng, items: &mut Vec<(Site, &'static str)>) {
    if sites.is_empty() {
        return;
    }
    let pick = |rng: &mut Rng| sites[rng.below(sites.len() as u32) as usize];
    items.push((pick(rng), "Base.WaterDish"));
    if rng.below(3) == 0 {
        items.push((pick(rng), EXTRAS[rng.below(6) as usize]));
    }
}

fn hearth_items(sites: &mut [Site], rng: &mut Rng, items: &mut Vec<(Site, &'static str)>) {
    sites.sort_unstable();
    for &site in sites.iter() {
        let before = items.len();
        for tool in TOOLS {
            if rng.below(4) == 0 {
                items.push((site, tool));
            }
        }
        if items.len() != before {
            break;
        }
    }
}

fn plank_sprites(world: &WorldMap) -> HashMap<i32, i32> {
    let tile = |n: i32| {
        world
            .tiles()
            .sprite_id(&format!("floors_interior_tilesandwood_01_{n}"))
    };
    (40..=47)
        .chain([52])
        .filter_map(|n| Some((tile(n)?, tile(n + 16)?)))
        .collect()
}

impl Game {
    fn pet_sites(&self, world: &WorldMap, room: &Room) -> Vec<Site> {
        let mut sites = Vec::new();
        let tiles = world.tiles();
        for &(a, b, w, h) in &room.rectangles {
            for x in a..a + w {
                for y in b..b + h {
                    let at = (x, y, room.level);
                    let Some(sq) = world.square(x, y, room.level) else {
                        continue;
                    };
                    let [sprite] = sq.sprites.as_slice() else {
                        continue;
                    };
                    if self.object_rows(at).is_empty()
                        && self.fires.burnt_sprite(at, 0).is_none()
                        && tiles.is_floor(*sprite)
                        && !tiles.is_stair(*sprite)
                        && !tiles.blocks_foot_traffic(*sprite)
                    {
                        sites.push(at);
                    }
                }
            }
        }
        sites
    }

    pub(in crate::game) fn basic_floor_story(
        &mut self,
        world: &WorldMap,
        id: nec_world::BuildingId,
        rooms: &[(usize, Room)],
        (a, b, c, d): (i32, i32, i32, i32),
        marker: &str,
        rng: &mut Rng,
    ) -> io::Result<()> {
        let mut items = Vec::new();
        if let Some(room) = pet_room(rooms, rng) {
            let sites = world.with_square_reads(|| self.pet_sites(world, room));
            pet_items(&sites, rng, &mut items);
        }
        let mut hearths = Vec::new();
        let mut stoves = Vec::new();
        let mut records = Vec::new();
        let mut drops = Vec::new();
        use crate::game::special_buildings::survivors::Scene;
        let (mut decision, scene) =
            self.survivor_plan(world, id, rooms, (a, b), &mut records, &mut drops)?;
        let refill = (scene == Some(Scene::BandPractice)).then_some("BandPractice");
        let mut storage_sites = Vec::new();
        let mut refill_rng = self.aperture_rng((a, b, 0), 0x7265);
        let mut plank = None;
        let mut fixtures = crate::game::stashes::StashFurniture::default();
        let mut storage_rng = self.aperture_rng((a, b, 0), 0x6a58);
        let plank_sprites = if storage_rng.below(100) == 0 {
            plank_sprites(world)
        } else {
            HashMap::new()
        };
        let ovens = self.sandbox.survivor_house_chance != 1 && !self.clutter.oven_food.is_empty();
        for cx in (a - 1).div_euclid(8)..=(c + 1).div_euclid(8) {
            for cy in (b - 1).div_euclid(8)..=(d + 1).div_euclid(8) {
                let Some(chunk) = world.chunk(cx, cy) else {
                    continue;
                };
                for sq in chunk.squares {
                    let at = (cx * 8 + i32::from(sq.x), cy * 8 + i32::from(sq.y), sq.z);
                    if !(a - 1..=c + 1).contains(&at.0)
                        || !(b - 1..=d + 1).contains(&at.1)
                        || !(-32..31).contains(&at.2)
                    {
                        continue;
                    }
                    // Stock scans x, then y, then z. Chunk iteration has a different order.
                    if !plank_sprites.is_empty() && plank.is_none_or(|(site, _)| at < site) {
                        if let Some((i, floor)) = sq
                            .sprites
                            .iter()
                            .enumerate()
                            .find(|(_, s)| world.tiles().is_floor(**s))
                        {
                            if let Some(&sprite) = plank_sprites.get(floor) {
                                if self.fires.burnt_sprite(at, i).is_none() {
                                    plank = Some((at, sprite));
                                }
                            }
                        }
                    }
                    let mut fireplace = false;
                    for (i, &sprite) in sq.sprites.iter().enumerate() {
                        let Some(kind) = world
                            .tiles()
                            .containers_of(sprite)
                            .and_then(|spec| spec.primary.as_deref())
                        else {
                            continue;
                        };
                        if self.fires.burnt_sprite(at, i).is_some() {
                            continue;
                        }
                        if let Some(table) = refill {
                            if sq.room.is_some()
                                && self.inventory.stash_matches(&[table], kind)
                                && refill_rng.below(100) <= 90
                            {
                                storage_sites.push((at.0, at.1, at.2, i as i16));
                            }
                        }
                        match kind {
                            "fireplace" => fireplace = true,
                            "stove" if ovens => stoves.push((at, i as i16)),
                            _ => {}
                        }
                    }
                    if fireplace {
                        hearths.push(at);
                    }
                }
            }
        }
        if let Some((at, sprite)) = plank {
            // Earlier cells have already run doOverlaySprite. The late
            // object stays unexplored until RequestItemsForContainer.
            let cell = (at.0.div_euclid(64), at.1.div_euclid(64));
            let lazy = self.last_story_cell(rooms) != Some(cell)
                || world
                    .square(at.0, at.1, at.2)
                    .is_none_or(|sq| sq.room.is_none());
            self.stage_storage_fixture(at, sprite, "plankstash", lazy, &mut fixtures)?;
        }
        let mut bathroom = None;
        if scene == Some(Scene::ZombieLockedBathroom) {
            let (bytes, changes) =
                self.locked_bathroom(world, id, rooms, &mut fixtures, &mut records)?;
            decision = bytes;
            bathroom = Some(changes);
        }
        let stash_count = fixtures.fixtures.len();
        let added = if scene == Some(Scene::ResourceGarage) {
            self.stage_resource_garage(
                world,
                rooms,
                &mut fixtures,
                &mut self.aperture_rng((a, b, 0), 0x7266),
            )?
        } else {
            Vec::new()
        };
        hearth_items(&mut hearths, rng, &mut items);
        let mut edits = Vec::new();
        let mut offsets = HashMap::new();
        let mut fills = HashMap::new();
        for ((x, y, z), name, survivor_drop) in items
            .into_iter()
            .map(|(at, name)| (at, name, false))
            .chain(drops.iter().map(|(at, name)| (*at, name.as_str(), true)))
        {
            if !self.inventory.story_item_allowed(&self.sandbox, name) {
                continue;
            }
            let uid = self.inventory.allocate_container_id();
            let household = survivor_drop
                && matches!(
                    scene,
                    Some(Scene::Bleach | Scene::DeadDrunk | Scene::SuicidePact)
                );
            let prop = if household {
                self.inventory.household_prop(name, uid)
            } else {
                self.inventory.story_prop(name, uid)
            };
            let Some(item) = prop else {
                continue;
            };
            let pos = [x as f32, y as f32, z as f32];
            let item = if name == "Base.Bag_DoctorBag"
                && matches!(scene, Some(Scene::SkeletonPsycho | Scene::CorpsePsycho))
            {
                self.inventory
                    .fill_story_bag_from(item, pos, "Bag_BurglarBag")
            } else {
                item
            };
            if item.bag().is_some() {
                fills.insert(uid, nec_game::inventory::SceneBag::Ground(pos));
            }
            let mut offset = || {
                if household {
                    0.5 + rng.below(500) as f32 / 1000.
                } else if survivor_drop && refill.is_some() {
                    rng.below(500) as f32 / 1000.
                } else {
                    0.2 + rng.below(600) as f32 / 1000.
                }
            };
            offsets.insert(uid, (offset(), offset(), 0.));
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
        stoves.sort_unstable();
        for ((x, y, z), index) in stoves {
            if storage_rng.below(100) >= 15 {
                continue;
            }
            let name = pick(&self.clutter.oven_food, &mut storage_rng);
            let Some(reg) = self.inventory.catalog().lookup(name) else {
                continue;
            };
            let uid = self.inventory.allocate_container_id();
            // The unpowered stove and ordinary floor use ambient auto-age.
            let Some(item) = self.inventory.build_table_item(reg, uid) else {
                continue;
            };
            let cooked = self
                .inventory
                .catalog()
                .info(reg)
                .unwrap()
                .prepared_food(item, false);
            edits.push(ItemEdit {
                container: ContainerId::ObjectContainer {
                    x,
                    y,
                    z: z as i8,
                    index,
                    container_index: 0,
                },
                remove: None,
                insert: Some(cooked),
            });
        }
        records.push(StoreWrite::put(
            Key::Meta(marker.to_owned()),
            decision.clone(),
        ));
        if fixtures.squares.is_empty() && edits.is_empty() && storage_sites.is_empty() {
            self.inventory.store_mut().commit(&records)?;
            return self.finish_story_bodies(id, marker, &decision);
        }
        let edits = self
            .commit_cache_topology(
                fixtures.squares.into_iter().collect(),
                records,
                |inventory, mut records, pick| {
                    inventory.fill_scene_bags(&mut edits, &fills, &mut records, pick)?;
                    inventory.commit_household_storage(
                        &storage_sites,
                        refill,
                        &fixtures.fixtures,
                        edits,
                        records,
                        &offsets,
                        pick,
                    )
                },
            )
            .map_err(io::Error::other)?;
        // Garage storage is filled in the same commit, then published once with its scene.
        self.publish_stash_furniture(&fixtures.fixtures[..stash_count]);
        self.publish_garage(added);
        if let Some(changes) = bathroom {
            changes.publish(self);
        }
        self.publish_story_edits(&edits, &offsets);
        self.publish_stash_storage(&edits);
        self.finish_story_bodies(id, marker, &decision)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn dish_and_extra_draws_and_first_successful_hearth() {
        let a = (1, 2, 0);
        let b = (3, 2, 0);
        let mut extras = std::collections::BTreeSet::new();
        let mut combinations = std::collections::BTreeSet::new();
        let mut dish_only = false;
        let mut second = false;
        for seed in 1..=4096 {
            let mut rng = Rng::new(seed);
            let mut items = vec![];
            pet_items(&[], &mut rng, &mut items);
            assert!(items.is_empty());
            pet_items(&[a], &mut rng, &mut items);
            assert_eq!(items[0], (a, "Base.WaterDish"));
            if items.len() == 1 {
                dish_only = true;
            } else {
                assert_eq!(items.len(), 2);
                assert_eq!(items[1].0, a);
                extras.insert(items[1].1);
            }
            let start = items.len();
            hearth_items(&mut [b, a], &mut rng, &mut items);
            let mut mask = 0;
            for &(at, name) in &items[start..] {
                assert_eq!(at, items[start].0);
                second |= at == b;
                let bit = 1 << TOOLS.iter().position(|&s| s == name).unwrap();
                assert_eq!(mask & bit, 0);
                mask |= bit;
            }
            combinations.insert(mask);
        }
        assert!(dish_only && second);
        assert_eq!(extras, EXTRAS.into_iter().collect());
        assert_eq!(combinations.len(), 8);
    }

    #[test]
    fn kitchen_dish_retries_atomically_and_survives_reload() {
        let media = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
        let data = nec_game::GameData::load(&media, "Muldraugh, KY").unwrap();
        let world = &data.world;
        let (store, fail) = nec_game::fixtures::store_with_failure_injection(Box::new(
            nec_persist::MemoryStore::new(),
        ));
        let mut game = Game::new(data.inventory(store, 82));
        game.set_world(world.clone());
        game.set_zombie_seed(52649526);
        game.sandbox.survivor_house_chance = 2;
        game.sandbox.maximum_looted = 0;
        game.positions.insert(1, (13408., 1616., 0.));
        for name in EXTRAS.into_iter().chain(TOOLS).chain(["Base.WaterDish"]) {
            let reg = game.inventory.catalog().lookup(name).unwrap();
            assert!(game.inventory.build_table_item(reg, 42).is_some(), "{name}");
        }
        let at = (13384, 1619, 0);
        let id = world.building_id_at(at.0, at.1, 0).unwrap();
        let rooms = world.building_rooms(id);
        let kitchen = rooms
            .iter()
            .find(|(_, r)| r.name == "kitchen")
            .unwrap()
            .clone();
        let mut hall = kitchen.clone();
        hall.1.name = "hall".into();
        let both = [kitchen, hall];
        let mut counts = [0; 2];
        for seed in 1..=4096 {
            assert!(pet_room(&both, &mut Rng::new(seed)).is_none());
            counts[0] += usize::from(pet_room(&both[..1], &mut Rng::new(seed)).is_some());
            counts[1] += usize::from(pet_room(&both[1..], &mut Rng::new(seed)).is_some());
        }
        assert!(counts[0] > counts[1] && counts[1] > 0);
        let bounds = world.building_bounds(id).unwrap();
        let marker = format!("story:trashed:{}:{}:{}", id.cell.0, id.cell.1, id.index);
        assert!(game.basic_house(world, id).unwrap());
        let floor = |game: &Game| game.inventory.floor_items_in_chunk(at.0 / 8, at.1 / 8);
        fail();
        assert!(game
            .prepare_special_building(world, id, &rooms, bounds, &marker)
            .is_err());
        assert!(floor(&game).is_empty());
        assert!(game.inventory.store().meta(&marker).is_none());
        game.prepare_special_building(world, id, &rooms, bounds, &marker)
            .unwrap();
        let saved = floor(&game);
        let dish = game.inventory.catalog().lookup("Base.WaterDish").unwrap();
        assert!(saved.iter().any(|(pos, items)| *pos == (0, 3, 0)
            && items.iter().any(|it| {
                let (x, y, z) = it.offset;
                it.record.registry_id() == dish
                    && (0.2..0.8).contains(&x)
                    && (0.2..0.8).contains(&y)
                    && z == 0.
            })));
        game.prepare_trashed_building(id, at).unwrap();
        assert_eq!(floor(&game), saved);
        let mut cold = Game::new(game.inventory);
        cold.set_world(world.clone());
        cold.prepare_trashed_building(id, at).unwrap();
        assert_eq!(floor(&cold), saved);
    }

    #[test]
    fn plank_and_cooked_stove_save_together_once() {
        let media = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
        let data = nec_game::GameData::load(&media, "Muldraugh, KY").unwrap();
        let world = &data.world;
        assert_eq!(plank_sprites(world).len(), 9);
        let (store, fail) = nec_game::fixtures::store_with_failure_injection(Box::new(
            nec_persist::MemoryStore::new(),
        ));
        let mut game = Game::new(data.inventory(store, 82));
        game.set_world(world.clone());
        game.clutter = Clutter::load(&media).unwrap();
        assert_eq!(game.clutter.oven_food.len(), 9);
        for name in &game.clutter.oven_food {
            let reg = game.inventory.catalog().lookup(name).unwrap();
            assert!(
                game.inventory
                    .build_table_item(reg, 42)
                    .unwrap()
                    .food()
                    .is_some(),
                "{name}"
            );
        }
        game.set_zombie_seed(52649553);
        game.sandbox.survivor_house_chance = 2;
        game.sandbox.maximum_looted = 0;
        game.positions.insert(1, (13808., 2480., 0.));
        let at = (13781, 2460, 0);
        let id = world.building_id_at(at.0, at.1, 0).unwrap();
        let rooms = world.building_rooms(id);
        let bounds = world.building_bounds(id).unwrap();
        assert_eq!((bounds.0, bounds.1), (at.0, at.1));
        let stove = world
            .square(13781, 2466, 0)
            .unwrap()
            .sprites
            .iter()
            .position(|&s| {
                world
                    .tiles()
                    .containers_of(s)
                    .and_then(|p| p.primary.as_deref())
                    == Some("stove")
            })
            .unwrap() as i16;
        let food = |game: &mut Game| {
            game.inventory
                .object_containers(13781, 2466, 0, stove)
                .unwrap()[0]
                .items
                .clone()
        };
        let marker = format!("story:trashed:{}:{}:{}", id.cell.0, id.cell.1, id.index);
        assert!(game.basic_house(world, id).unwrap());
        fail();
        assert!(game
            .prepare_special_building(world, id, &rooms, bounds, &marker)
            .is_err());
        assert!(game.object_rows(at).is_empty());
        assert!(game.inventory.store().meta(&marker).is_none());
        assert!(food(&mut game).is_empty());
        game.prepare_special_building(world, id, &rooms, bounds, &marker)
            .unwrap();
        let saved = food(&mut game);
        assert_eq!(saved.len(), 1);
        assert!(saved[0].food().unwrap().cooked);
        let rows = game.object_rows(at);
        assert_eq!(rows.len(), 1);
        assert_eq!(
            rows[0].sprite,
            world
                .tiles()
                .sprite_id("floors_interior_tilesandwood_01_58")
                .unwrap()
        );
        assert_eq!(rows[0].container(), Some(("plankstash".to_owned(), 50)));
        let durable = rows[0].id;
        let stash = game.inventory.built_contents(durable).unwrap();
        assert!(stash.explored);
        let mut cold = Game::new(game.inventory);
        cold.set_world(world.clone());
        cold.load_topology(None).unwrap();
        cold.prepare_trashed_building(id, at).unwrap();
        assert_eq!(cold.object_rows(at).len(), 1);
        assert_eq!(
            cold.inventory.built_contents(durable).unwrap().items,
            stash.items
        );
        assert_eq!(food(&mut cold), saved);
    }

    #[test]
    fn earlier_cell_plank_fills_on_first_open_only() {
        let media = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
        let data = nec_game::GameData::load(&media, "Muldraugh, KY").unwrap();
        let world = &data.world;
        let (store, fail) = nec_game::fixtures::store_with_failure_injection(Box::new(
            nec_persist::MemoryStore::new(),
        ));
        let mut game = Game::new(data.inventory(store, 82));
        game.set_world(world.clone());
        game.set_zombie_seed(52663997);
        game.sandbox.survivor_house_chance = 2;
        game.sandbox.maximum_looted = 0;
        game.positions.insert(1, (13232., 1504., 0.));
        let at = (13240, 1533, 0);
        let id = world.building_id_at(at.0, at.1, 0).unwrap();
        let rooms = world.building_rooms(id);
        let bounds = world.building_bounds(id).unwrap();
        let marker = format!("story:trashed:{}:{}:{}", id.cell.0, id.cell.1, id.index);
        assert!(game.basic_house(world, id).unwrap());
        game.prepare_special_building(world, id, &rooms, bounds, &marker)
            .unwrap();
        let row = &game.object_rows(at)[0];
        let uid = row.id;
        let before = game.inventory.built_contents(uid).unwrap();
        assert!(!before.explored && before.items.is_empty());
        let index = world.square(at.0, at.1, 0).unwrap().sprites.len() as i16;
        let con = ContainerId::ObjectContainer {
            x: at.0,
            y: at.1,
            z: 0,
            index,
            container_index: 0,
        };
        fail();
        assert!(game.inventory.open_container(&con).is_err());
        assert!(!game.inventory.is_explored(&con).unwrap());
        let items = game.inventory.open_container(&con).unwrap();
        assert!(game.inventory.is_explored(&con).unwrap());
        assert!(!items.is_empty());
        let mut cold = Game::new(game.inventory);
        cold.set_world(world.clone());
        cold.load_topology(None).unwrap();
        assert_eq!(cold.inventory.open_container(&con).unwrap(), items);
    }
}
