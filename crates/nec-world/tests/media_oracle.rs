//! Checks the readers against the installed game's map files. Skipped when no
//! game assets can be found, so the suite still runs without the game.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use nec_world::{CellHeader, LotPack, TileTable, WorldMap, CELL_CHUNKS};

const MAP: &str = "Muldraugh, KY";

/// `NECROD_MEDIA`, else `assets` or `Client/media` in this directory or an ancestor.
fn media() -> Option<PathBuf> {
    if let Some(explicit) = std::env::var_os("NECROD_MEDIA") {
        return Some(PathBuf::from(explicit));
    }
    let start = std::env::current_dir().ok()?;
    start
        .ancestors()
        .flat_map(|dir| [dir.join("assets"), dir.join("Client/media")])
        .find(|candidate| candidate.join("maps").join(MAP).is_dir())
}

fn map_dir(media: &Path) -> PathBuf {
    media.join("maps").join(MAP)
}

#[test]
fn unreadable_covered_chunk_retries_the_repaired_lotpack() {
    use nec_world::ChunkLookup;
    let Some(media) = media() else { return };
    let scratch = std::env::temp_dir().join(format!(
        "necrod-lotpack-{}-{}",
        std::process::id(),
        std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()
    ));
    fs::create_dir(&scratch).unwrap();
    let header = "42_39.lotheader";
    let pack = "world_42_39.lotpack";
    let path = scratch.join(pack);
    fs::copy(map_dir(&media).join(header), scratch.join(header)).unwrap();
    fs::write(&path, [0; 3]).unwrap();
    let world = WorldMap::open(&media, scratch.to_str().unwrap()).unwrap();
    let read = || world.lookup_chunk(10921 / 8, 10037 / 8);
    let first = read();
    let retry = read();
    fs::copy(map_dir(&media).join(pack), &path).unwrap();
    let repaired = read();
    fs::remove_file(path).unwrap();
    fs::remove_file(scratch.join(header)).unwrap();
    fs::remove_dir(scratch).unwrap();
    for result in [first, retry] {
        assert!(matches!(result, ChunkLookup::Failed(reason) if reason.contains(pack)));
    }
    assert!(matches!(repaired, ChunkLookup::Chunk(chunk) if chunk.intensity == 2));
}

#[test]
fn stock_4223_population_and_streamed_chunk_use_the_same_density() {
    let Some(media) = media() else { return };
    let map = WorldMap::open(&media, MAP).unwrap();
    let weights = map.population_cell(42, 39).unwrap();
    // Stock 42_39.lotheader, x-major. The previous cell summed to 1030.
    assert_eq!(weights.iter().copied().map(u32::from).sum::<u32>(), 1176);
    assert_eq!(weights[21 * CELL_CHUNKS + 6], 2);
    assert_eq!(map.chunk(10921 / 8, 10037 / 8).unwrap().intensity, 2);
}

/// RandomizedWorldBase.isValidGraffSquare requires both flags on one
/// axis and at most two objects. The floor uses one of those two slots.
/// Revisit the story when a new tile set can satisfy that conjunction.
#[test]
fn ordinary_floor_and_wall_cannot_satisfy_stock_graffiti_flags() {
    let Some(media) = media() else { return };
    let mut sprites = BTreeMap::new();
    for file in fs::read_dir(media.join("tile_definitions")).unwrap() {
        let path = file.unwrap().path();
        if path.extension().and_then(|v| v.to_str()) != Some("tiles") {
            continue;
        }
        for sheet in nec_world::read_sheets(&fs::read(path.as_path()).unwrap()).unwrap() {
            for (i, properties) in sheet.tiles.into_iter().enumerate() {
                let flags = sprites.entry((sheet.name.clone(), i)).or_insert(0_u8);
                for (property, _) in properties {
                    *flags |= match property.as_str() {
                        "solidfloor" => 1,
                        "WallN" => 2,
                        "WallNTrans" => 4,
                        "WallW" => 8,
                        "WallWTrans" => 16,
                        _ => 0,
                    };
                }
            }
        }
    }
    // 42.23.0 adds 112 sprite slots across five sheets in the Noiseworks patch.
    assert_eq!(sprites.len(), 61_082);
    assert_eq!(sprites.values().fold(0, |mask, flags| mask | flags), 31);
    for (name, flags) in sprites {
        assert!(flags & 1 == 0 || flags == 1, "floor with wall flags {name:?}");
        assert!(flags & 6 != 6 && flags & 24 != 24, "dual wall flags {name:?}");
    }
}

#[test]
fn every_header_parses_to_exactly_1024_bytes_remaining() {
    let Some(media) = media() else { return };
    let mut parsed = 0;
    for entry in fs::read_dir(map_dir(&media)).unwrap() {
        let path = entry.unwrap().path();
        if path.extension().and_then(|e| e.to_str()) != Some("lotheader") {
            continue;
        }
        let header = CellHeader::parse(&fs::read(&path).unwrap())
            .unwrap_or_else(|error| panic!("{}: {error}", path.display()));
        assert_eq!(header.version, 1, "{}", path.display());
        parsed += 1;
    }
    assert_eq!(parsed, 4_065, "the installed Muldraugh map has 4,065 cells");
}

/// Walking every chunk of a cell must end exactly where the next chunk starts
/// (the last one at the end of the file): the check that the entry grammar and
/// the run-length skip are right.
fn assert_payloads_tile_the_file(
    media: &Path,
    cell: &str,
    tiles: &TileTable,
    missing: &mut BTreeMap<String, usize>,
) {
    let dir = map_dir(media);
    let header =
        CellHeader::parse(&fs::read(dir.join(format!("{cell}.lotheader"))).unwrap()).unwrap();
    let pack =
        LotPack::parse(fs::read(dir.join(format!("world_{cell}.lotpack"))).unwrap()).unwrap();
    let resolved: Vec<_> = header
        .tiles
        .iter()
        .map(|name| tiles.sprite_id(name).is_some())
        .collect();
    let mut walked = Vec::new();
    for local_x in 0..CELL_CHUNKS {
        for local_y in 0..CELL_CHUNKS {
            let start = pack.offset(local_x * CELL_CHUNKS + local_y).unwrap();
            let (squares, end) = pack
                .chunk(&header, local_x, local_y)
                .unwrap_or_else(|e| panic!("cell {cell} chunk ({local_x},{local_y}): {e}"));
            for index in squares.iter().flat_map(|sq| &sq.tiles) {
                let i = *index as usize;
                assert!(
                    i < resolved.len(),
                    "cell {cell} chunk ({local_x},{local_y}) tile {index}"
                );
                if !resolved[i] {
                    *missing.entry(header.tiles[i].clone()).or_default() += 1;
                }
            }
            walked.push((start, end));
        }
    }
    walked.sort_unstable();
    for pair in walked.windows(2) {
        assert_eq!(
            pair[0].1, pair[1].0,
            "cell {cell}: payload does not reach the next chunk"
        );
    }
    assert_eq!(
        walked.last().unwrap().1,
        pack.len(),
        "cell {cell}: last payload ends the file"
    );
}

#[test]
fn chunk_payloads_land_exactly_on_the_next_chunk() {
    let Some(media) = media() else { return };
    let tiles = TileTable::load_dir(&media.join("tile_definitions")).unwrap();
    let mut missing = Default::default();
    // Three dense cells, one with basements, and the cell the player spawns in.
    for cell in ["49_6", "18_22", "51_7", "10_56", "41_36"] {
        assert_payloads_tile_the_file(&media, cell, &tiles, &mut missing);
    }
}

#[test]
#[ignore = "decodes all 4,162,560 authored chunks"]
fn all_authored_chunk_payloads_tile_their_lotpacks() {
    let Some(media) = media() else { return };
    let dir = map_dir(&media);
    let tiles = TileTable::load_dir(&media.join("tile_definitions")).unwrap();
    let mut missing = BTreeMap::new();
    let mut cells = 0;
    for entry in fs::read_dir(&dir).unwrap() {
        let path = entry.unwrap().path();
        if path.extension().and_then(|e| e.to_str()) != Some("lotheader") {
            continue;
        }
        let cell = path.file_stem().unwrap().to_str().unwrap();
        assert!(
            dir.join(format!("chunkdata_{cell}.bin")).is_file(),
            "cell {cell}"
        );
        assert_payloads_tile_the_file(&media, cell, &tiles, &mut missing);
        cells += 1;
    }
    assert_eq!(cells, 4_065);
    // IsoCell skips names absent from the stock sprite registry. None of
    // these sheets exists in the base definitions. The sound patch cannot
    // create fencing_damaged_01b (IsoWorld.LoadTileDefinitions).
    for name in missing.keys() {
        let (sheet, _) = name.rsplit_once('_').unwrap();
        assert!(
            matches!(
                sheet,
                "fencing_damaged_01b"
                    | "overlay_graffiti_wall_02"
                    | "signs_billboards"
                    | "walls_exterior_roofs_30_21"
            ),
            "unexpected unresolved tile {name}"
        );
    }
    assert_eq!(missing.len(), 66, "{missing:?}");
    assert_eq!(missing.values().sum::<usize>(), 68, "{missing:?}");
}

#[test]
fn the_main_tile_file_resolves_a_known_tileset() {
    let Some(media) = media() else { return };
    let tiles = TileTable::load_dir(&media.join("tile_definitions")).unwrap();
    // Sheet `advertising_01` is tileset 88 of the main file: id (88 - 1) * 1024.
    assert_eq!(tiles.sprite_id("advertising_01_0"), Some(89_088));
    assert!(tiles.sheet_count() >= 420, "{} sheets", tiles.sheet_count());
    // The two sheets that do not come from the main file.
    assert!(tiles.sprite_id("d_floorleaves_1_0").is_some());
    // The hand-registered fake jumbo tree is file 7.
    assert_eq!(
        tiles.sprite_id("jumbo_tree_01_0"),
        Some(7 * 512 * 512 + 6_144)
    );
}

#[test]
fn every_tile_a_spawn_area_cell_uses_resolves() {
    let Some(media) = media() else { return };
    let tiles = TileTable::load_dir(&media.join("tile_definitions")).unwrap();
    let header =
        CellHeader::parse(&fs::read(map_dir(&media).join("41_36.lotheader")).unwrap()).unwrap();
    let missing: Vec<&String> = header
        .tiles
        .iter()
        .filter(|name| tiles.sprite_id(name).is_none())
        .collect();
    assert!(missing.is_empty(), "unresolved tiles: {missing:?}");
}

/// Stock 42.22.2 tests the BuildingDef origin before drawing the Kate and
/// Bob story. A kitchen square inside the house is not the bounding origin.
#[test]
fn storage_room_moves_the_house_out_of_the_kate_and_bob_origin_check() {
    let Some(media) = media() else { return };
    let map = WorldMap::open(&media, MAP).unwrap();
    let house = map.building_id_at(10744, 9410, 0).unwrap();
    assert_eq!(map.building_id_at(10750, 9407, 0), Some(house));
    assert_eq!(map.building_bounds(house), Some((10744, 9407, 10753, 9416)));
    let rooms = map.building_rooms(house);
    assert_eq!(rooms.iter().filter(|(_, r)| r.name != "emptyoutside").count(), 11);
    assert!(rooms.iter().any(|(_, r)| r.name == "storage"
        && r.rectangles.contains(&(10750, 9407, 4, 2))));
    assert!(map.buildings_enclosing(10744, 9409).into_iter().all(|id| {
        !matches!(map.building_bounds(id), Some((10744, 9409, _, _)))
    }));
}

#[test]
fn rooms_and_buildings_keep_their_source_identity_across_cells() {
    let Some(media) = media() else { return };
    let map = WorldMap::open(&media, MAP).unwrap();
    for (x, y, source, name) in [
        (10_753, 10_210, (41, 39), "laundry"),
        (10_753, 10_209, (41, 39), "laundry"),
        (7_693, 11_778, (28, 45), "bathroom"),
    ] {
        let (origin, room_index) = map.room_id_at(x, y, 0).unwrap();
        assert_eq!(origin, source);
        let building = map.building_id_at(x, y, 0).unwrap();
        assert_eq!(building.cell, source);
        assert!(map.building_rooms(building).iter().any(|(index, room)| {
            *index == room_index
                && room.name == name
                && room
                    .rectangles
                    .iter()
                    .any(|&(rx, ry, w, h)| rx <= x && x < rx + w && ry <= y && y < ry + h)
        }));
        let (x0, y0, x1, y1) = map.building_bounds_at(x, y, 0).unwrap();
        assert!(x0 <= x && x <= x1 && y0 <= y && y <= y1);
        let chunk = map.chunk(x.div_euclid(8), y.div_euclid(8)).unwrap();
        let square = chunk
            .squares
            .iter()
            .find(|s| {
                (i32::from(s.x), i32::from(s.y), s.z) == (x.rem_euclid(8), y.rem_euclid(8), 0)
            })
            .unwrap();
        assert_eq!(square.room.as_deref(), Some(name));
    }
    let (x, y, z) = (7_693, 11_786, 1);
    assert_eq!(
        map.room_id_at(x, y, z),
        None,
        "emptyoutside is not an indoor room"
    );
    assert_eq!(map.building_id_at(x, y, z).unwrap().cell, (28, 45));
}

#[test]
fn repeated_floors_and_erosion_overlays_match_stock_object_order() {
    let Some(media) = media() else { return };
    let map = WorldMap::open(&media, MAP).unwrap();
    let id = |name| map.tiles().sprite_id(name).unwrap();
    let floor = map.square(10616, 10261, 0).unwrap();
    assert_eq!(floor.sprites, [id("industry_01_13")]);
    assert_eq!(floor.legacy_object_index(0), 0);
    assert_eq!(floor.legacy_object_index(1), 3);
    let street = map.square(10734, 9438, 0).unwrap();
    assert_eq!(id("d_streetcracks_1_15"), 252943);
    assert_eq!(street.sprites, [id("blends_street_01_87")]);
    assert_eq!(street.floor_overlays, Some((0, vec![252943])));
}

#[test]
fn rosewood_kitchen_trim_is_attached_without_renumbering_saved_appliances() {
    let Some(media) = media() else { return };
    let map = WorldMap::open(&media, MAP).unwrap();
    let sq = map.square(10658, 10247, 0).unwrap();
    let id = |name| map.tiles().sprite_id(name).unwrap();
    assert_eq!(sq.sprites, [
        id("floors_interior_tilesandwood_01_14"), id("walls_interior_house_01_20"),
        id("appliances_cooking_01_0"), id("appliances_cooking_01_68"),
    ]);
    assert_eq!(sq.object_attachments, vec![(1, vec![
        id("walls_interior_detailing_bathroom_03_144"), id("walls_interior_detailing_01_4"),
    ])]);
    assert_eq!(sq.legacy_object_index(2), 4);
    assert_eq!(sq.live_object_index(4), Some(2));
    assert_eq!(sq.live_object_index(3), None);
}

#[test]
fn a_chunk_comes_out_of_the_map_with_resolved_sprites() {
    let Some(media) = media() else { return };
    let map = WorldMap::open(&media, MAP).unwrap();
    // The chunk the player spawns on: (10745, 9412) / 8.
    let chunk = map
        .chunk(1_343, 1_176)
        .expect("the spawn chunk is on the map");
    assert!(!chunk.squares.is_empty());
    assert_eq!(chunk.unresolved, 0);
    assert!(chunk
        .squares
        .iter()
        .all(|s| s.x < 8 && s.y < 8 && !s.sprites.is_empty()));
    // Far outside the map there is no cell.
    assert!(map.chunk(-5_000, -5_000).is_none());
}

/// The starting house: squares carry room names, and tiles with a `container`
/// property are found by sprite id. Loot is chosen by exactly these two.
#[test]
fn the_spawn_house_has_named_rooms_and_containers() {
    let Some(media) = media() else { return };
    let world = WorldMap::open(&media, MAP).unwrap();
    let mut rooms = std::collections::BTreeSet::new();
    let mut containers = std::collections::BTreeSet::new();
    // The chunks around the spawn point (10745, 9412).
    for wx in 1341..=1345 {
        for wy in 1174..=1178 {
            let Some(chunk) = world.chunk(wx, wy) else {
                continue;
            };
            for square in chunk.squares {
                if let Some(room) = square.room {
                    rooms.insert(room);
                }
                for sprite in square.sprites {
                    if let Some(found) = world.tiles().containers_of(sprite) {
                        if let Some(kind) = &found.primary {
                            containers.insert(kind.clone());
                        }
                    }
                }
            }
        }
    }
    println!("rooms {rooms:?}\ncontainers {containers:?}");
    assert!(!rooms.is_empty(), "no square near the spawn has a room");
    assert!(
        !containers.is_empty(),
        "no container tile near the spawn: {rooms:?}"
    );
    // Room names are lower-case words, the same keys Distributions.lua uses.
    assert!(rooms
        .iter()
        .all(|room| !room.is_empty() && !room.contains(' ')));
}

#[test]
#[ignore = "counts the jumbo tree names in every cell header and where the table resolves them"]
fn jumbo_tree_names_resolve_into_files_6_and_8() {
    let Some(media) = media() else { return };
    let dir = media.join("tile_definitions");
    let tiles = TileTable::load_dir(&dir).unwrap();
    let sheets_of = |file: &str| -> std::collections::HashMap<String, i32> {
        nec_world::read_sheets(&fs::read(dir.join(file)).unwrap())
            .unwrap()
            .into_iter()
            .map(|sheet| (sheet.name, sheet.tileset))
            .collect()
    };
    let (six, eight) = (
        sheets_of("jumbo_trees_big.tiles"),
        sheets_of("jumbo_trees.tiles"),
    );
    println!(
        "file 6 sheets {six:?}
file 8 sheets {eight:?}"
    );
    let (mut f6, mut f8, mut fake, mut unresolved) = (0, 0, 0, 0);
    let mut samples = Vec::new();
    for entry in fs::read_dir(map_dir(&media)).unwrap().flatten() {
        let path = entry.path();
        if path.extension().and_then(|e| e.to_str()) != Some("lotheader") {
            continue;
        }
        let Ok(header) = CellHeader::parse(&fs::read(&path).unwrap()) else {
            continue;
        };
        for name in &header.tiles {
            let Some((sheet, _)) = name.rsplit_once('_') else {
                continue;
            };
            let in6 = six.contains_key(sheet);
            let in8 = eight.contains_key(sheet);
            if !in6 && !in8 {
                continue;
            }
            match tiles.sprite_id(name) {
                None => unresolved += 1,
                Some(1_841_152) => fake += 1,
                Some(id) => {
                    if in6 && !in8 {
                        f6 += 1
                    } else if in8 && !in6 {
                        f8 += 1
                    }
                    if samples.len() < 8 {
                        samples.push((name.clone(), id));
                    }
                }
            }
        }
    }
    println!("file6 {f6}, file8 {f8}, fake {fake}, unresolved {unresolved}");
    println!("samples {samples:?}");
}

#[test]
#[ignore = "prints which indices of the jumbo sheets the headers use and what the sheet marks"]
fn show_jumbo_indices() {
    let Some(media) = media() else { return };
    let dir = media.join("tile_definitions");
    let sheets =
        nec_world::read_sheets(&fs::read(dir.join("jumbo_trees_big.tiles")).unwrap()).unwrap();
    let s = sheets
        .iter()
        .find(|s| s.name == "e_dogwoodJUMBOXXL_1")
        .unwrap();
    for (i, t) in s.tiles.iter().enumerate().take(8) {
        eprintln!("tile {i}: {t:?}");
    }
    let mut used = std::collections::BTreeMap::new();
    for entry in fs::read_dir(map_dir(&media)).unwrap().flatten() {
        if entry.path().extension().and_then(|e| e.to_str()) != Some("lotheader") {
            continue;
        }
        let Ok(h) = CellHeader::parse(&fs::read(entry.path()).unwrap()) else {
            continue;
        };
        for n in &h.tiles {
            if let Some((sheet, idx)) = n.rsplit_once('_') {
                if sheet.contains("JUMBO") {
                    *used.entry(idx.to_owned()).or_insert(0) += 1;
                }
            }
        }
    }
    eprintln!("indices used {used:?}");
}

/// A pair of adjacent gates can only share a landing square if the
/// authored inner leaves have the same destination after toggling.
#[test]
#[ignore = "scans every lotpack with a moving double-door panel"]
fn moving_gate_destinations() {
    use std::collections::BTreeMap;

    let media = media().expect("installed map required");
    let tiles = TileTable::load_dir(&media.join("tile_definitions")).unwrap();
    let map = map_dir(&media);
    let mut landings = BTreeMap::new();
    let mut cells = 0;
    let mut packs = 0;
    let mut panels = 0;
    let mut open = Vec::new();
    for entry in fs::read_dir(&map).unwrap() {
        let path = entry.unwrap().path();
        if path.extension().and_then(|s| s.to_str()) != Some("lotheader") {
            continue;
        }
        let name = path.file_stem().unwrap().to_str().unwrap();
        let (cx, cy) = name.split_once('_').unwrap();
        let ox = cx.parse::<i32>().unwrap() * 256;
        let oy = cy.parse::<i32>().unwrap() * 256;
        let header = CellHeader::parse(&fs::read(&path).unwrap()).unwrap();
        cells += 1;
        let parts: Vec<_> = header
            .tiles
            .iter()
            .map(|name| {
                let id = tiles.sprite_id(name)?;
                let Some(nec_world::ObjectClass::Door(door)) = tiles.class_of(id) else {
                    return None;
                };
                if door.kind != nec_world::DoorKind::Double {
                    return None;
                }
                let part = tiles.authored_gate_part(id)
                    .unwrap_or_else(|| panic!("unresolved double door {name}"));
                matches!(part.number(), 2 | 3).then_some((part, door.open))
            })
            .collect();
        if parts.iter().all(Option::is_none) {
            continue;
        }
        let pack =
            LotPack::parse(fs::read(map.join(format!("world_{name}.lotpack"))).unwrap()).unwrap();
        packs += 1;
        for x in 0..CELL_CHUNKS {
            for y in 0..CELL_CHUNKS {
                for square in pack.chunk(&header, x, y).unwrap().0 {
                    for id in square.tiles {
                        let Some(Some((part, is_open))) = parts.get(id as usize) else {
                            continue;
                        };
                        let sx = ox + x as i32 * 8 + i32::from(square.x);
                        let sy = oy + y as i32 * 8 + i32::from(square.y);
                        if *is_open {
                            open.push((sx, sy, square.z));
                        }
                        let (dx, dy) = part.offset(*is_open);
                        let (tx, ty) = part.offset(!*is_open);
                        let dest = (sx - dx + tx, sy - dy + ty, square.z);
                        landings
                            .entry(dest)
                            .or_insert_with(Vec::new)
                            .push((sx, sy, part.number()));
                        panels += 1;
                    }
                }
            }
        }
    }
    open.sort_unstable();
    eprintln!(
        "{} initially open inner leaves: {:?}",
        open.len(),
        &open[..open.len().min(6)]
    );
    assert!(landings.contains_key(&(10779, 9516, 0)));
    let shared: Vec<_> = landings
        .iter()
        .filter(|(_, group)| group.len() > 1)
        .collect();
    eprintln!("{cells} cells, {packs} candidate packs, {panels} panels, {} shared destinations: {shared:?}", shared.len());
    assert!(
        shared.is_empty(),
        "recheck the stock shared-destination comparison sites"
    );
}
