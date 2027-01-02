//! nec-game â€” game data the server derives from the installed game's `media`
//! directory (see necrod/docs/ARCHITECTURE.md Â§4).
//!
//! Everything here is read once at start-up and held in [`GameData`], so the
//! ids the world dictionary assigns are the same for every packet the server
//! sends.

pub mod body_damage;
pub mod building_keys;
pub mod commands;
pub mod content;
pub mod dictionary;
pub mod electricity;
pub mod falling;
pub mod fences;
pub mod firearm_aim;
pub mod inventory;
pub mod item_build;
mod printouts;
mod subject_books;
pub mod loot;
pub mod lua_table;
pub mod tile_overlays;
pub mod erosion;
pub mod town_plants;
pub mod world_random;
pub mod map_scripts;
pub mod map_objects;
mod map_store;
pub mod object_state;
pub mod outfit_items;
pub mod outfit_table;
pub mod population;
pub mod scripts;
pub mod spawn_points;
mod spawn_regions;
pub mod thermal;
pub mod thrown;
pub mod transaction;
pub mod zombie_owner;
pub mod zombies;

#[cfg(test)]
mod class_tests;
#[cfg(test)]
#[path = "../tests/support/oracles.rs"]
mod oracles;
/// A fake world for tests, here and in `nec-server`.
#[doc(hidden)]
pub mod fixtures;
#[cfg(test)]
mod inventory_tests;

use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use nec_proto::SpawnPoints;
pub use nec_world::WorldMap;

/// One selectable spawn region with its parsed points.
#[derive(Debug, Clone, PartialEq)]
pub struct SpawnRegionData {
    pub name: String,
    /// Path as the client knows it. An inline region has no point-file path.
    pub file: String,
    pub points: SpawnPoints,
}

/// Where a chunk's content came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChunkSource {
    /// Squares read from the map's `.lotheader` and `.lotpack`.
    Map,
    /// The map covers the chunk but neither `(0,0,0)` nor `(7,7,0)` had a sprite: the real
    /// squares are served and the ground tile is added at `(0,0,0)` (`M5-ZOMBIES.md` 6c5).
    MapWithGround,
    /// The flat placeholder: **no map covers the chunk** (open water, outside every map).
    Placeholder,
    /// The flat placeholder served because a map covers the chunk and **reading it failed**
    /// (twice in a row): a bug, reported by the caller, and not remembered, so the next
    /// request for the chunk reads it again.
    Failed,
}

pub mod build_content;
pub mod painting;
pub mod craft_content;
pub mod condition;
pub mod experience;
pub mod fitness;
pub mod foraging;
pub mod land_traps;
pub mod crops;
pub mod language;
pub mod radio;
pub mod vehicle_content;

/// What the server loads from the game's media directory once at startup.
pub struct GameData {
    pub spawn_regions: Vec<SpawnRegionData>,
    /// The effective terrain map list advertised in `ConnectionDetails`.
    pub game_map: String,
    /// The map files the terrain is read from.
    pub world: Arc<WorldMap>,
    pub tile_overlays: tile_overlays::TileOverlays,
    /// Every item script, by name and registry id.
    pub items: inventory::ItemCatalog,
    /// The container loot tables from `media/lua/server/Items`.
    pub loot: loot::LootTables,
    /// What spawning reads: the sandbox preset and the zone outfits (`M5-ZOMBIES.md` 6b).
    pub population: population::Population,
    pub condition: condition::Rules,
    pub vehicles: Arc<vehicle_content::VehicleContent>,
    /// What each outfit's zombies wear (`M5-ZOMBIES.md` 6c7).
    pub outfit_items: Arc<outfit_items::OutfitItems>,
    pub key_names: building_keys::KeyNames,
    /// `WorldDictionary.saveDataForClient`, framed and cached.
    pub world_dictionary: Vec<u8>,
    pub summary: String,
}

impl GameData {
    /// Load the configured maps, their terrain dependencies, and the selected spawn regions.
    pub fn load(media: &Path, game_map: &str) -> io::Result<Self> {
        Self::load_maps(media, game_map, false, None)
    }

    /// Discover all installed spawn regions compatible with the default map's terrain.
    pub fn load_default(media: &Path, game_map: &str) -> io::Result<Self> {
        Self::load_maps(media, game_map, true, None)
    }

    /// Bind the advertised dictionary and all inventory lookups to this save.
    pub fn load_world(
        media: &Path, game_map: &str, discover: bool, store: &mut nec_persist::SqliteStore,
    ) -> io::Result<Self> {
        Self::load_maps(media, game_map, discover, Some(store))
    }

    fn load_maps(
        media: &Path, game_map: &str, discover: bool, store: Option<&mut nec_persist::SqliteStore>,
    ) -> io::Result<Self> {
        let (game_map, world, spawn_regions) = spawn_regions::load(media, game_map, discover)?;
        let world = Arc::new(world);
        let catalog = scripts::scan(&media.join("scripts"))?;
        let mut dictionary = dictionary::build(&catalog);
        if let Some(store) = store {
            dictionary::bind(store, &mut dictionary)?;
        }
        let world_dictionary = dictionary.encode_for_client();
        let outfit_items = Arc::new(outfit_items::OutfitItems::load(media));
        let mut items = inventory::ItemCatalog::from_scripts(&catalog)
            .with_content(load_item_content(media, &catalog, world.tiles()))
            .with_outfit_items(outfit_items.clone());
        items.bind_registry(&dictionary.items);
        items.recordings = Arc::new(radio::Recordings::load(media)?);
        let mut loot = load_loot(media);
        loot.load_zones(media, &game_map)?;
        let mut population = population::Population::load(media);
        population.load_spawn_origins(media, &game_map);
        let summary = format!(
            "{} items, {} entities, {} sprite configs, {} overlay configs; \
             world dictionary {} bytes; {} spawn regions; loot for {} rooms, {} lists",
            dictionary.items.len(),
            dictionary.entities.len(),
            catalog.sprite_configs.len(),
            catalog.sprite_overlay_configs.len(),
            world_dictionary.len(),
            spawn_regions.len(),
            loot.room_count(),
            loot.procedural_count(),
        );
        let vehicles = Arc::new(vehicle_content::VehicleContent::load(media, &game_map));
        Ok(Self {
            spawn_regions,
            game_map,
            tile_overlays: tile_overlays::TileOverlays::load(media, world.tiles())?,
            world,
            items,
            loot,
            population,
            condition: condition::Rules::load(media),
            vehicles,
            outfit_items,
            key_names: building_keys::KeyNames::load(media),
            world_dictionary,
            summary,
        })
    }
}

/// The install content the item builders read: the moveable tiles the item scripts'
/// `WorldObjectSprite` names refer to, the map ids and the radio channels. A file
/// the install does not have is an empty list, as for the loot tables.
fn load_item_content(
    media: &Path,
    catalog: &scripts::ScriptCatalog,
    tiles: &nec_world::TileTable,
) -> content::ItemContent {
    let mut moveables = std::collections::HashMap::new();
    for script in &catalog.item_scripts {
        if let Some(sprite) = &script.world_object_sprite {
            if let Some(tile) = tiles.moveable_by_name(sprite) {
                moveables.insert(sprite.clone(), tile.clone());
            }
        }
    }
    let read = |path: &[&str]| {
        let file = path
            .iter()
            .fold(media.to_path_buf(), |dir, part| dir.join(part));
        fs::read(file)
            .map(|bytes| String::from_utf8_lossy(&bytes).into_owned())
            .unwrap_or_default()
    };
    let read_names = |file| language::read(media, file).unwrap_or_default();
    let mut ui = read_names("IG_UI.json");
    content::ItemContent {
        moveables,
        scarecrow_sprite: tiles.sprite_id("location_shop_mall_01_68"),
        item_names: read_names("ItemName.json"),
        makeup: content::makeup_definitions(&read(&[
            "lua", "shared", "Definitions", "MakeUpDefinitions.lua",
        ])),
        evolved_names: read_names("EvolvedRecipeName.json"),
        recipe_names: read_names("Recipes.json"),
        stash_text: read_names("Stash.json"),
        context_menu: read_names("ContextMenu.json"),
        tooltips: read_names("Tooltip.json"),
        literature_title_format: ui.remove("IGUI_MagazineNameNoIssue"),
        reading_feedback: content::ReadingFeedback::load(&mut ui),
        skill_labels: ui.iter()
            .filter(|(k, _)| k.starts_with("IGUI_perks_") || *k == "IGUI_HaloNote_LearnedRecipe")
            .map(|(k, v)| (k.clone(), v.clone())).collect(),
        magazine_labels: ui.iter().filter(|(k,_)| k.starts_with("IGUI_Magazine"))
            .map(|(k,v)| (k.clone(),v.clone()))
            .chain(read_names("Sandbox.json").into_iter().filter(|(k,_)| k.starts_with("Sandbox_StartMonth_option")))
            .collect(),
        subject_books: subject_books::Titles::load(catalog, ui),
        map_ids: content::parse_map_ids(&read(&[
            "lua",
            "client",
            "ISUI",
            "Maps",
            "ISMapDefinitions.lua",
        ])),
        channels: content::parse_radio_channels(&read(&["radio", "RadioData.xml"])),
        body_locations: content::BodyLocations::parse(&read(&[
            "lua",
            "shared",
            "NPCs",
            "BodyLocations.lua",
        ])),
    }
}

/// The loot tables, or empty ones if the install has none (containers then open
/// empty rather than the server failing to start).
fn load_loot(media: &Path) -> loot::LootTables {
    let dir = media.join("lua").join("server").join("Items");
    let read = |name: &str| fs::read_to_string(dir.join(name)).unwrap_or_default();
    loot::LootTables::from_items_dir(&dir).unwrap_or_else(|_| {
        loot::LootTables::parse(
            &read("Distributions.lua"),
            &read("ProceduralDistributions.lua"),
        ).with_suburbs(&read("SuburbsDistributions.lua"))
    })
}

/// The map as the inventory sees it: squares, their objects and their rooms.
pub struct MapView(pub Arc<WorldMap>);

impl inventory::WorldView for MapView {
    fn authored_map(&self) -> Option<&WorldMap> {
        Some(&self.0)
    }

    fn square(&self, x: i32, y: i32, z: i32) -> Option<inventory::SquareView> {
        self.0.square(x, y, z).map(|square| inventory::SquareView {
            sprites: square.sprites,
            room: square.room,
        })
    }

    fn tile_containers(&self, sprite: i32) -> Option<nec_world::TileContainers> {
        self.0.tiles().containers_of(sprite).cloned()
    }

    fn object_class(&self, sprite: i32) -> Option<nec_world::ObjectClass> {
        self.0.tiles().class_of(sprite).cloned()
    }

    fn legacy_object_index(&self, [x, y, z]: [i32; 3], object: i16) -> i16 {
        self.0
            .square(x, y, z)
            .and_then(|square| {
                let index = usize::try_from(object).ok()?;
                i16::try_from(square.legacy_object_index(index)).ok()
            })
            .unwrap_or(object)
    }

    fn live_object_index(&self, [x, y, z]: [i32; 3], object: i16) -> Option<i16> {
        let Some(square) = self.0.square(x, y, z) else {
            return Some(object);
        };
        i16::try_from(square.live_object_index(usize::try_from(object).ok()?)?).ok()
    }
}

impl GameData {
    /// The server's inventory model on this game data, writing to `store`. `seed`
    /// is the world's loot seed: the same seed gives the same loot.
    pub fn inventory(&self, store: Box<dyn nec_persist::Store>, seed: u64) -> inventory::Inventory {
        let mut inventory = inventory::Inventory::new(
            Box::new(MapView(self.world.clone())),
            Box::new(map_store::MapStore::new(self.world.clone(), store)),
            self.items.clone(),
            self.loot.clone(),
            seed,
        )
        .with_hair_models(self.outfit_items.hair_models.clone())
        .with_food_power_regions(self.vehicles.fuel_regions.clone());
        inventory.key_names = self.key_names.clone();
        // Identify old audited installations whose grid histories predate site proofs.
        for ([x, y, z], sprite) in [([10_748, 9_410, 0], 2060), ([10_782, 9_420, 0], 2051)] {
            if !self.vehicles.fuel_regions.no_power(x, y) {
                let square = [x, y, z];
                if let Some(index) =
                    inventory::WorldView::live_object_index(&MapView(self.world.clone()), square, 2)
                {
                    inventory.admit_food_appliance(square, index, sprite);
                }
            }
        }
        inventory
    }
}

/// The spawn regions the game builds for a map list (`createRegionFile`): one
/// per `;`-separated map name that has `media/maps/<name>/spawnpoints.lua`, as
/// `(name, file)` with the file spelled the way the client knows it.
pub fn spawn_region_files(media: &Path, game_map: &str) -> Vec<(String, String)> {
    game_map
        .split(';')
        .map(str::trim)
        .filter_map(|name| {
            spawn_regions::point_file(media, name).map(|file| (name.to_owned(), file))
        })
        .collect()
}

impl GameData {
    /// The save blob for chunk `(wx, wy)`: the map's squares with their sprite
    /// ids, or the flat placeholder where the map has nothing the client would
    /// accept (open water beyond the map, or a chunk with no ground square).
    pub fn chunk_blob(&self, wx: i32, wy: i32) -> (Vec<u8>, ChunkSource) {
        self.chunk_blob_with_items(wx, wy, &[])
    }

    /// [`chunk_blob`](Self::chunk_blob) with the items lying on the ground in the
    /// chunk, each a world object after the map objects of its square.
    pub fn chunk_blob_with_items(
        &self,
        wx: i32,
        wy: i32,
        floor: &[inventory::SquareFloor],
    ) -> (Vec<u8>, ChunkSource) {
        self.chunk_blob_with_state(wx, wy, floor, &[])
    }

    /// [`chunk_blob_with_items`](Self::chunk_blob_with_items) where a window that a
    /// client changed is written as it was left: `states` are the chunk's stored
    /// object-state records (`Store::object_states`), and a window record (see
    /// `object_state::set_window_sync`) replaces the freshly built window's state, so
    /// an open window is still open after a restart.
    pub fn chunk_blob_with_state(
        &self,
        wx: i32,
        wy: i32,
        floor: &[inventory::SquareFloor],
        states: &[(i16, i16, Vec<u8>)],
    ) -> (Vec<u8>, ChunkSource) {
        self.chunk_blob_with_map_state(wx, wy, floor, states, &[])
    }

    pub fn chunk_blob_with_map_state(
        &self,
        wx: i32,
        wy: i32,
        floor: &[inventory::SquareFloor],
        states: &[(i16, i16, Vec<u8>)],
        corpses: &[nec_proto::chunk::SquareCorpses],
    ) -> (Vec<u8>, ChunkSource) {
        let terrain = read_chunk_terrain(&self.world, wx, wy);
        self.chunk_blob_from_terrain((wx, wy), &terrain, floor, states, corpses)
    }

    pub fn chunk_blob_with_dynamic(
        &self,
        (wx, wy): (i32, i32),
        terrain: &nec_world::ChunkLookup,
        floor: &[inventory::SquareFloor],
        states: &[(i16, i16, Vec<u8>)],
        corpses: &[nec_proto::chunk::SquareCorpses],
        dynamic: &[(
            nec_proto::chunk::ObjectPos,
            i32,
            nec_proto::map_object::ObjectBody,
        )],
        square_data: &[nec_proto::chunk::SquareModData],
        burnt_squares: &[(u8, u8, i32)],
    ) -> (Vec<u8>, ChunkSource) {
        self.chunk_blob_with_marks((wx, wy), terrain, floor, states, corpses, dynamic,
            square_data, burnt_squares, &Default::default(), &Default::default())
    }

    pub fn chunk_blob_with_marks(
        &self,
        (wx, wy): (i32, i32),
        terrain: &nec_world::ChunkLookup,
        floor: &[inventory::SquareFloor],
        states: &[(i16, i16, Vec<u8>)],
        corpses: &[nec_proto::chunk::SquareCorpses],
        dynamic: &[(
            nec_proto::chunk::ObjectPos,
            i32,
            nec_proto::map_object::ObjectBody,
        )],
        square_data: &[nec_proto::chunk::SquareModData],
        burnt_squares: &[(u8, u8, i32)],
        marks: &nec_proto::chunk::WallMarks,
        paints: &nec_proto::chunk::Paints,
    ) -> (Vec<u8>, ChunkSource) {
        let updated;
        let terrain = if dynamic.is_empty() {
            terrain
        } else if let nec_world::ChunkLookup::Chunk(chunk) = terrain {
            let mut chunk = chunk.clone();
            for (pos, sprite, _) in dynamic {
                if let Some(square) = chunk
                    .squares
                    .iter_mut()
                    .find(|square| (square.x, square.y, square.z) == (pos.x, pos.y, pos.z))
                {
                    if let Some(current) = square.sprites.get_mut(pos.index) {
                        *current = *sprite;
                    } else if square.sprites.len() == pos.index {
                        square.sprites.push(*sprite);
                    }
                } else if pos.index == 0 {
                    // First dynamic object in an unauthored square, e.g. a hanging rope.
                    chunk.squares.push(nec_world::ChunkSquare {
                        x: pos.x, y: pos.y, z: pos.z, sprites: vec![*sprite],
                        floor_overlays: None, removed_object_indices: Vec::new(),
                        stock_nature: false, object_attachments: Vec::new(), wall_vine: None, forest_replacement: false,
                        moved_plant: None,
                        panel_slots: Vec::new(),
                        stock_plant: None, generated_nature: 0, room: None,
                    });
                }
            }
            updated = nec_world::ChunkLookup::Chunk(chunk);
            &updated
        } else {
            terrain
        };
        self.chunk_blob_with_overrides(
            (wx, wy),
            terrain,
            floor,
            states,
            corpses,
            dynamic,
            square_data,
            burnt_squares,
            marks,
            paints,
        )
    }

    /// Apply the current saved state to terrain that has already been read.
    pub fn chunk_blob_from_terrain(
        &self,
        (wx, wy): (i32, i32),
        terrain: &nec_world::ChunkLookup,
        floor: &[inventory::SquareFloor],
        states: &[(i16, i16, Vec<u8>)],
        corpses: &[nec_proto::chunk::SquareCorpses],
    ) -> (Vec<u8>, ChunkSource) {
        self.chunk_blob_with_overrides((wx, wy), terrain, floor, states, corpses, &[], &[], &[], &Default::default(), &Default::default())
    }

    fn chunk_blob_with_overrides(
        &self,
        (wx, wy): (i32, i32),
        terrain: &nec_world::ChunkLookup,
        floor: &[inventory::SquareFloor],
        states: &[(i16, i16, Vec<u8>)],
        corpses: &[nec_proto::chunk::SquareCorpses],
        dynamic: &[(
            nec_proto::chunk::ObjectPos,
            i32,
            nec_proto::map_object::ObjectBody,
        )],
        square_data: &[nec_proto::chunk::SquareModData],
        burnt_squares: &[(u8, u8, i32)],
        marks: &nec_proto::chunk::WallMarks,
        paints: &nec_proto::chunk::Paints,
    ) -> (Vec<u8>, ChunkSource) {
        let objects: Vec<(u8, u8, i32, Vec<nec_proto::world_item::WorldItemObject>)> = floor
            .iter()
            .map(|((x, y, z), items)| {
                (
                    *x,
                    *y,
                    *z,
                    items
                        .iter()
                        .map(|item| {
                            let mut object = nec_proto::world_item::WorldItemObject::dropped(
                                item.record.clone(),
                                item.offset,
                            );
                            object.drop_time = item.drop_time.unwrap_or(-1.0);
                            if item.ignore_remove_sandbox {
                                object.bits |= 1;
                            }
                            object
                        })
                        .collect(),
                )
            })
            .collect();
        let on_squares: Vec<nec_proto::chunk::SquareItems<'_>> = objects
            .iter()
            .map(|(x, y, z, items)| (*x, *y, *z, items.as_slice()))
            .collect();
        let chunk = match terrain {
            nec_world::ChunkLookup::Chunk(chunk) => chunk,
            nec_world::ChunkLookup::NoMap => {
                return (
                    nec_proto::chunk::flat_chunk_with_corpses(
                        nec_proto::chunk::GROUND_SPRITE,
                        corpses,
                    ),
                    ChunkSource::Placeholder,
                );
            }
            nec_world::ChunkLookup::Failed(why) => {
                eprintln!("m3: chunk ({wx},{wy}) is covered by a map and could not be read: {why}");
                return (
                    nec_proto::chunk::flat_chunk_with_corpses(
                        nec_proto::chunk::GROUND_SPRITE,
                        corpses,
                    ),
                    ChunkSource::Failed,
                );
            }
        };
        let mut squares: Vec<nec_proto::chunk::TerrainSquare<'_>> = chunk
            .squares
            .iter()
            .map(|square| nec_proto::chunk::TerrainSquare {
                x: square.x,
                y: square.y,
                z: square.z,
                sprites: &square.sprites,
            })
            .collect();
        // The client rejects a chunk with no object at `(0,0,0)` and `(7,7,0)`. Where the map
        // has neither, the ground tile is added at `(0,0,0)` next to the real squares.
        let has_corner = squares.iter().any(|square| {
            square.z == 0
                && !square.sprites.is_empty()
                && ((square.x, square.y) == (0, 0) || (square.x, square.y) == (7, 7))
        });
        let ground = [nec_proto::chunk::GROUND_SPRITE];
        if !has_corner {
            squares.retain(|square| (square.x, square.y, square.z) != (0, 0, 0));
            squares.push(nec_proto::chunk::TerrainSquare {
                x: 0,
                y: 0,
                z: 0,
                sprites: &ground,
            });
        }
        for &((x, y, z), _) in corpses {
            if !squares
                .iter()
                .any(|square| (square.x, square.y, square.z) == (x, y, z))
            {
                squares.push(nec_proto::chunk::TerrainSquare {
                    x,
                    y,
                    z,
                    sprites: &[],
                });
            }
        }
        // Each map object is written with the class its sprite's properties give
        // it (6f): a door as an `IsoDoor`, a window as an `IsoWindow`.
        let tiles = self.world.tiles();
        let classify = |pos: nec_proto::chunk::ObjectPos, sprite: i32| {
            if let Some((_, _, body)) = dynamic
                .iter()
                .find(|(at, _, _)| (at.x, at.y, at.z, at.index) == (pos.x, pos.y, pos.z, pos.index))
            {
                return body.clone();
            }
            let class = tiles.class_of(sprite);
            let sheet = matches!(class, Some(nec_world::ObjectClass::Tree(_)))
                .then(|| tiles.sheet_of(sprite).map(|sheet| (sprite, sheet)))
                .flatten();
            let body = if class.is_none() && tiles.is_authored_groundcover(sprite) {
                nec_proto::map_object::ObjectBody::Groundcover
            } else {
                map_objects::object_body_at(class, sheet)
            };
            let xyz = i16::from(pos.x) + i16::from(pos.y) * 8 + pos.z as i16 * 64;
            match states
                .iter()
                .find(|(at, index, _)| *at == xyz && usize::try_from(*index) == Ok(pos.index))
            {
                Some((_, _, value)) if tiles.water_source(sprite).is_some() => value
                    .strip_prefix(b"WATR")
                    .and_then(|value| value.try_into().ok())
                    .map(f32::from_be_bytes)
                    .filter(|amount| amount.is_finite() && *amount >= 0.0)
                    .map_or(body, |amount| {
                        nec_proto::map_object::ObjectBody::WaterReserve {
                            amount: amount as u32,
                        }
                    }),
                Some((_, _, value)) => map_objects::with_stored_state(body, value),
                None => body,
            }
        };
        let source = if has_corner {
            ChunkSource::Map
        } else {
            ChunkSource::MapWithGround
        };
        // IsoDoor appends moved leaves after any loose items on the destination.
        let mut moved_leaves = std::collections::HashMap::new();
        if !objects.is_empty() {
            for (pos, _, body) in dynamic {
                let nec_proto::map_object::ObjectBody::Door(door) = body else { continue };
                if door.open && tiles.double_door_part(door.closed_sprite)
                    .is_some_and(|part| part.offset(false) != part.offset(true))
                {
                    moved_leaves.entry((pos.x, pos.y, pos.z))
                        .or_insert_with(Vec::new)
                        .push((pos.index, door.preceding_items.unwrap_or(usize::MAX)));
                }
            }
        }
        // The upper sprite belongs to the lower square's WallVines
        // category. Preserve the upper object's ordinary class and trim.
        let mut upper_vines = Vec::new();
        for (pos, _, body) in dynamic {
            use nec_proto::map_object::{ObjectBody, PlantWall};
            let wall = match body {
                ObjectBody::ErosionWall { overlay, .. } => *overlay,
                ObjectBody::Seasonal(plant) => plant.wall,
                _ => continue,
            };
            let Some(PlantWall::AttachedVine { host, sprite, .. }) = wall else { continue };
            let Some(upper) = chunk.squares.iter().find(|sq| {
                (sq.x, sq.y, sq.z) == (pos.x, pos.y, pos.z + 1)
            }) else { continue };
            let mut list = upper.object_attachments.iter().find(|(slot, _)| *slot == host)
                .map(|(_, ids)| ids.clone()).unwrap_or_default();
            list.push(sprite);
            upper_vines.push(((upper.x, upper.y, upper.z), host, list));
        }
        let decorations: Vec<_> = chunk
            .squares
            .iter()
            .filter_map(|square| {
                let floor = square.floor_overlays.iter().filter(|(index, _)| {
                    square
                        .sprites
                        .get(*index)
                        .is_some_and(|&floor| tiles.is_floor(floor))
                });
                let mut attachments: Vec<_> = floor
                    .chain(&square.object_attachments)
                    .map(|(index, sprites)| (*index, sprites.as_slice()))
                    .collect();
                if let Some((_, host, list)) = upper_vines.iter().find(|(at, _, _)| {
                    *at == (square.x, square.y, square.z)
                }) {
                    attachments.retain(|(index, _)| index != host);
                    attachments.push((*host, list.as_slice()));
                }
                let overlays = self.tile_overlays.for_square(
                    tiles, square, wx * 8 + i32::from(square.x), wy * 8 + i32::from(square.y),
                );
                let items_before = moved_leaves.remove(&(square.x, square.y, square.z)).unwrap_or_default();
                let mut wall_marks = Vec::new();
                let mut paint = Vec::new();
                if !marks.is_empty() || !paints.is_empty() {
                    for (index, &sprite) in square.sprites.iter().enumerate() {
                        let key = (square.x, square.y, square.z, square.legacy_object_index(index), sprite);
                        if let Some(&saved) = paints.get(&key) { paint.push((index, saved)); }
                        if let Some(saved) = marks.get(&key) {
                            wall_marks.push((index, saved.as_slice()));
                        }
                    }
                }
                (!paint.is_empty() || !wall_marks.is_empty() || !items_before.is_empty() || square.stock_nature || !attachments.is_empty() || !overlays.is_empty()).then_some(
                    nec_proto::chunk::TerrainDecoration {
                        position: (square.x, square.y, square.z),
                        attachments,
                        overlays,
                        paint,
                        wall_marks,
                        preserve_erosion: square.stock_nature,
                        items_before,
                    },
                )
            })
            .collect();
        match nec_proto::chunk::terrain_chunk_with_transitions(
            &squares,
            &on_squares,
            corpses,
            square_data,
            burnt_squares,
            &decorations,
            matches!(terrain, nec_world::ChunkLookup::Chunk(c) if c.wilderness),
            &classify,
        ) {
            Some(blob) => (blob, source),
            // Cannot happen: the corner is there now.
            None => (
                nec_proto::chunk::flat_chunk(nec_proto::chunk::GROUND_SPRITE),
                ChunkSource::Failed,
            ),
        }
    }
}

/// Try a failed terrain read once more. Failed cells are not cached.
pub fn read_chunk_terrain(world: &WorldMap, wx: i32, wy: i32) -> nec_world::ChunkLookup {
    match world.lookup_chunk(wx, wy) {
        nec_world::ChunkLookup::Failed(_) => world.lookup_chunk(wx, wy),
        terrain => terrain,
    }
}

/// Find the game's `media` directory: `NECROD_MEDIA` if set, otherwise
/// `assets` or `Client/media` in the current directory or any of its
/// ancestors, then in the ancestors of the executable.
pub fn find_media_dir() -> Option<PathBuf> {
    if let Some(explicit) = std::env::var_os("NECROD_MEDIA") {
        return Some(PathBuf::from(explicit));
    }
    let starts = [
        std::env::current_dir().ok(),
        std::env::current_exe()
            .ok()
            .and_then(|exe| exe.parent().map(Path::to_path_buf)),
    ];
    for start in starts.into_iter().flatten() {
        for ancestor in start.ancestors() {
            for folder in ["assets", "Client/media"] {
                let candidate = ancestor.join(folder);
                if candidate.join("scripts").is_dir() {
                    return Some(candidate);
                }
            }
        }
    }
    None
}
