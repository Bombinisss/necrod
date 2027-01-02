//! Checks the loaders against the installed game's `media` directory and the
//! numbers observed in the reference capture.
//!
//! Skipped when no game assets can be found, so the suite still runs on a
//! checkout without the game.

use nec_game::{find_media_dir, GameData};
use nec_proto::{world_dictionary::frame_blob, SpawnRegion};

fn load() -> Option<GameData> {
    let media = find_media_dir()?;
    if !media.join("scripts").is_dir() {
        eprintln!("skipping: no media directory at {}", media.display());
        return None;
    }
    Some(
        GameData::load(&media, "Muldraugh, KY;Riverside, KY;Rosewood, KY")
            .expect("game data loads"),
    )
}

#[test]
fn world_item_removal_age_is_preserved_in_the_streamed_chunk() {
    let Some(data) = load() else { return };
    let mut inv = data.inventory(Box::new(nec_persist::MemoryStore::new()), 4242);
    inv.set_ground_enabled(true);
    let hammer = inv.build_item(data.items.lookup("Base.Hammer").unwrap(), 718234).unwrap();
    let (x, y) = (10635, 9466);
    let (wx, wy) = (x / 8, y / 8);
    let offset = (0.25, 0.75, 0.);
    inv.set_food_clock(31.75, 3);
    inv.drop_on_ground(x, y, 0, hammer.clone(), offset).unwrap();
    inv.set_food_clock(49., 3);
    let floor = inv.floor_items_in_chunk(wx, wy);
    let (chunk, _) = data.chunk_blob_with_items(wx, wy, &floor);
    let mut expected = nec_proto::world_item::WorldItemObject::dropped(hammer, offset);
    expected.drop_time = 31.75;
    let mut payload = Vec::new();
    expected.write_payload(&mut payload);
    assert_eq!(chunk.windows(payload.len()).filter(|b| *b == payload).count(), 1);
}

#[test]
fn stock_4223_loose_tool_records_match_the_item_factory() {
    let Some(data) = load() else { return };
    let catalog = &data.items;
    // Dedicated 42.23.0 AddItemToMap: placebag 1871, lightpick 2037/2067.
    for (name, hex) in [
        ("Base.Hammer", "112fff2df6f992406600200000000000020000000f00010800020400000000010000000a0000001100090101000b426173652e48616d6d657200000001000000000000000042340000018002193f8ccccd3f0000003f8000003f2b851f0000000000000000"),
        ("Base.Pencil", "1144ff08239b2640420020000000000000000000000000003f800000018002193f4ccccd3dcccccd3dcccccd3f2666660000000000000000"),
        ("Base.Pen", "00d0ff68b4bb67404200200000000000000000000000000043a80000018002193f4ccccd3dcccccd3dcccccd3f2666660000000000000000"),
    ] {
        let bytes: Vec<_> = (0..hex.len()).step_by(2)
            .map(|i| u8::from_str_radix(&hex[i..i+2], 16).unwrap()).collect();
        let captured = nec_proto::item::ItemRecord::from_bytes(bytes).unwrap();
        let reg = catalog.lookup(name).unwrap();
        let mut item = catalog.build(reg, captured.id(), 4242).unwrap();
        if name == "Base.Hammer" {
            let variants: std::collections::BTreeSet<_> = (1..=64)
                .map(|id| catalog.build(reg, id, 4242).unwrap().model_index().unwrap()).collect();
            assert_eq!(variants, [0, 1].into_iter().collect());
            item.set_model_index(captured.model_index()).unwrap();
        }
        let tail = captured.tail_offset().unwrap();
        let heading = f32::from_be_bytes(captured.as_bytes()[tail-4..tail].try_into().unwrap());
        item.reset_drop_rotation(heading).unwrap();
        // Dictionary numbers depend on the world. The remainder is the full item.
        assert_eq!(&item.as_bytes()[2..], &captured.as_bytes()[2..], "{name}");
    }
}

#[test]
fn mapped_spoiled_icecream_builds_the_stock_food_replacement() {
    use nec_game::inventory::Change;
    use nec_persist::{Key, MemoryStore};
    use nec_proto::inventory::ContainerId;

    let Some(data) = load() else { return };
    let (x, y, z) = (10744_i32, 9456_i32, 0);
    let counter = ContainerId::ObjectContainer {
        x,
        y,
        z,
        index: 2, // fixtures_counters_01_68, below the overhead cupboard
        container_index: 0,
    };
    let mut inventory = data.inventory(Box::new(MemoryStore::new()), 824405);
    inventory.set_food_clock(2.0, 3);
    let source = inventory.catalog().lookup("Base.Creamocle").unwrap();
    let target = inventory.catalog().lookup("Base.Creamocle_Melted").unwrap();
    let item = inventory
        .build_item(source, 182_551_512)
        .unwrap()
        .with_favorite()
        .unwrap();
    let mut state = item.food().unwrap();
    state.age = state.off_age_max.unwrap() as f32;
    state.hunger_change = Some(-0.07);
    inventory
        .insert_item(&counter, item.with_food(&state).unwrap())
        .unwrap();
    let notices = inventory
        .process_appliance_food(5001, [(x.div_euclid(8), y.div_euclid(8))].into())
        .unwrap();
    assert_eq!(notices.len(), 2, "expected replacement and original removal");
    assert!(
        matches!(&notices[0].change, Change::Add { items, .. } if items[0].registry_id()==target)
    );
    assert!(matches!(&notices[1].change, Change::Remove { ids, .. } if ids==&[182_551_512]));
    let saved = inventory.items_in(&counter).unwrap();
    assert_eq!(saved.len(), 1);
    assert_ne!(saved[0].id(), 182_551_512);
    assert!(saved[0].favorite());
    let replacement = saved[0].food().unwrap();
    assert_eq!(
        (replacement.age, replacement.hunger_change),
        (state.age, state.hunger_change)
    );
    assert!(inventory
        .store()
        .get(&Key::Meta("m6:carried_food:182551512".into()))
        .is_none());
}

#[test]
fn rosewood_floor_overlays_match_the_stock_object_layout() {
    use nec_persist::{Key, MemoryStore, Store, StoreWrite};

    let Some(data) = load() else { return };
    let (x, y, z) = (8_137, 11_754, 0);
    let square = data.world.square(x, y, z).expect("Rosewood pavement");
    assert_eq!(square.sprites, [128_096]);
    assert_eq!(square.floor_overlays, Some((0, vec![64_516, 59_421])));
    assert_eq!(square.legacy_object_index(0), 0);
    assert_eq!(square.legacy_object_index(1), 3);
    assert_eq!(square.live_object_index(1), None);
    assert_eq!(square.live_object_index(2), None);
    assert_eq!(square.live_object_index(3), Some(1));

    let (wx, wy) = (x.div_euclid(8), y.div_euclid(8));
    let (blob, _) = data.chunk_blob(wx, wy);
    let mut floor = vec![0, 1, 0];
    floor.extend(128_096i32.to_be_bytes());
    floor.extend([1, 2]);
    for child in [64_516i32, 59_421] {
        floor.extend(child.to_be_bytes());
        floor.push(8);
    }
    assert!(blob.windows(floor.len()).any(|bytes| bytes == floor));

    // A saved row keyed after the authored overlays is visible at its live
    // index. An old row targeting the overlay itself cannot shift onto it.
    let xyz = (x.rem_euclid(8) + y.rem_euclid(8) * 8 + z * 64) as i16;
    let state = |object| Key::ObjectState {
        wx,
        wy,
        xyz,
        object,
    };
    let mut store = MemoryStore::new();
    store
        .commit(&[
            StoreWrite::put(state(1), b"overlay".to_vec()),
            StoreWrite::put(state(3), b"object".to_vec()),
        ])
        .unwrap();
    let inventory = data.inventory(Box::new(store), 1);
    assert_eq!(inventory.store().get(&state(1)), Some(b"object".to_vec()));
    assert_eq!(
        inventory.store().object_states(wx, wy),
        [(xyz, 1, b"object".to_vec())]
    );
}

#[test]
fn map_removal_refreshes_cached_layout_and_preserves_following_saved_objects() {
    use nec_persist::{Key, MemoryStore, Store, StoreWrite};

    let Some(data) = load() else { return };
    let (x, y, z) = (10_720_i32, 9_453_i32, 0);
    let tile = data.world.tiles().sprite_id("fixtures_sinks_01_5").unwrap();
    let before = data.world.square(x, y, z).unwrap();
    let index = before
        .sprites
        .iter()
        .position(|&sprite| sprite == tile)
        .unwrap();
    let successor = before.sprites[index + 1];
    let wx = x.div_euclid(8);
    let wy = y.div_euclid(8);
    let xyz = (x.rem_euclid(8) + y.rem_euclid(8) * 8) as i16;
    let state = |object| Key::ObjectState {
        wx,
        wy,
        xyz,
        object: object as i16,
    };
    let mut store = MemoryStore::new();
    store
        .commit(&[
            StoreWrite::put(state(before.legacy_object_index(index)), b"sink".to_vec()),
            StoreWrite::put(
                state(before.legacy_object_index(index + 1)),
                b"next".to_vec(),
            ),
        ])
        .unwrap();
    let inventory = data.inventory(Box::new(store), 1);
    assert_eq!(inventory.store().get(&state(index)), Some(b"sink".to_vec()));

    let removal = nec_world::RemovedMapObject {
        square: (x, y, z),
        authored_index: before.legacy_object_index(index),
        sprite: tile,
    };
    data.world.record_removed_object(removal);
    data.world.record_removed_object(removal);
    assert_eq!(data.world.chunk_layout_revision(wx, wy), 1);
    let after = data.world.square(x, y, z).unwrap();
    assert_eq!(after.sprites[index], successor);
    assert_eq!(after.live_object_index(removal.authored_index), None);
    assert_eq!(
        after.legacy_object_index(index),
        before.legacy_object_index(index + 1)
    );
    assert_eq!(inventory.store().get(&state(index)), Some(b"next".to_vec()));
    assert_eq!(
        inventory.store().object_states(wx, wy),
        [(xyz, index as i16, b"next".to_vec())]
    );
}

#[test]
fn outdoor_blooms_follow_switches_without_renumbering_saved_objects() {
    let Some(data) = load() else { return };
    let tiles = data.world.tiles();
    for y in [10_246, 10_250] {
        let square = data.world.square(10_629, y, 0).unwrap();
        assert_eq!(square.sprites[2], tiles.sprite_id("walls_decoration_01_90").unwrap());
        assert!(tiles.is_authored_groundcover(square.sprites[3]));
        assert_eq!(square.moved_plant, Some((2, 3)));
        assert!(square.has_index_remapping());
        for (live, saved) in [0, 1, 3, 2, 4].into_iter().enumerate() {
            assert_eq!(square.legacy_object_index(live), saved);
            assert_eq!(square.live_object_index(saved), Some(live));
        }
    }
}

#[test]
fn authored_countertop_attaches_to_its_counter_without_a_square_object_index() {
    let Some(data) = load() else { return };
    let (x, y) = (10_780_i32, 9_418_i32);
    let square = data.world.square(x, y, 0).expect("kitchen counter");
    let counter = data.world.tiles().sprite_id("fixtures_counters_01_75").unwrap();
    let cap = data.world.tiles().sprite_id("fixtures_counters_01_97").unwrap();
    assert_eq!(square.sprites.len(), 2);
    assert_eq!(square.sprites[1], counter);
    assert_eq!(square.object_attachments, [(1, vec![cap])]);
    assert_eq!(square.live_object_index(2), None);
    assert_eq!(square.legacy_object_index(2), 3);

    let (blob, _) = data.chunk_blob(x.div_euclid(8), y.div_euclid(8));
    let mut wire_object = vec![0, 1, 0];
    wire_object.extend(counter.to_be_bytes());
    wire_object.push(3); // attached sprites and exactly one attachment
    wire_object.extend(cap.to_be_bytes());
    wire_object.push(8);
    assert!(blob.windows(wire_object.len()).any(|bytes| bytes == wire_object));
}

#[test]
fn stock_erosion_records_bind_species_and_clocks_to_the_exported_slot() {
    use nec_proto::map_object::ObjectBody;
    let media = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
    let mut data = GameData::load(&media, "Muldraugh, KY").unwrap();
    let world = std::sync::Arc::get_mut(&mut data.world).unwrap();
    let mut worldgen = b"WGEN\0\0\0\xfb\0\x10evhTnMzYvFoUKCDl".to_vec();
    worldgen.extend([0; 16]);
    let rows = "NECROD_STOCK_NATURE_V1\t42.22.2\tMuldraugh, KY\tevhTnMzYvFoUKCDl\n\
        10727\t9392\t0\tblends_natural_01_21\tf_bushes_1_7\n\
        10742\t9393\t0\tblends_natural_01_21\tf_bushes_1_7\n\
        10731\t9392\t0\tblends_natural_01_22\td_plants_1_34\td_generic_1_23\n\
        10739\t9417\t0\tblends_natural_01_21\td_generic_1_23\tf_bushes_1_4\n\
        @erosion\t10727\t9392\t0\t05da0a74000100020f000000\n\
        @erosion\t10742\t9393\t0\t05110b1e0001000207000000\n\
        @erosion\t10731\t9392\t0\t05110af1000200020a0000\n\
        @erosion\t10739\t9417\t1\t05150a92000100020400002a";
    let plants = nec_game::town_plants::TownPlants::load(
        &media, &data.game_map, world.tiles(), "evhTnMzYvFoUKCDl",
    ).unwrap();
    let valid = "05da0a74000100020f000000";
    for bad in [
        "+5da0a74000100020f000000", // hexadecimal bytes only
        "05da0a74000100020f0000", "05da0a74000100020e000000", // size, wrong trunk
        "05da0a74000100021f000000", "05da0a74000100020f020000", // species, max
        "05da0a74000100020f00ffff", "05da0a74000100000f000000", // time, unspawned
        "05da0a74000102020f000000", "05da0a74000100060f000000", // missing leaf, bloom
    ] {
        assert!(world.install_stock_nature(&rows.replace(valid, bad), &worldgen, &data.game_map).is_err());
    }
    for bad in [
        format!("{rows}\n@erosion\t10727\t9392\t0\t{valid}"),
        rows.replace("10739\t9417\t1\t", "10739\t9417\t0\t"),
        rows.replace("10739\t9417\t1\t", "10739\t9417\t2\t"),
        rows.replace("@erosion\t10739", "@erosion\t10000"),
    ] {
        assert!(world.install_stock_nature(&bad, &worldgen, &data.game_map).is_err());
    }
    // Unmodified 42.22.2 saved summer blocks, including the delayed bush.
    let summer = "NECROD_STOCK_NATURE_V1\t42.22.2\tMuldraugh, KY\tevhTnMzYvFoUKCDl\n\
        10727\t9392\t0\tblends_natural_01_21\tf_bushes_1_7:f_bushes_1_79\n\
        10742\t9393\t0\tblends_natural_01_21\tf_bushes_1_7:f_bushes_1_71,f_bushes_1_87\n\
        10731\t9392\t0\tblends_natural_01_22\td_plants_1_34:d_plants_1_42\td_generic_1_23\n\
        10739\t9417\t0\tblends_natural_01_21\td_generic_1_23\tf_bushes_1_4:f_bushes_1_68\n\
        @erosion\t10727\t9392\t0\t05da0a74000102020f000000\n\
        @erosion\t10742\t9393\t0\t05110b1e0001020607000000\n\
        @erosion\t10731\t9392\t0\t05110af1000202060a0000\n\
        @erosion\t10739\t9417\t1\t05150a92000102020400002a";
    world.install_stock_nature(summer, &worldgen, &data.game_map).unwrap();
    for row in summer.lines().filter(|row| row.starts_with("@erosion")) {
        let fields = row.split('\t').collect::<Vec<_>>();
        let x = fields[1].parse().unwrap();
        let y = fields[2].parse().unwrap();
        let sq = world.square(x, y, 0).unwrap();
        let slot = sq.stock_plant.as_ref().unwrap().slot;
        let category = plants.imported_category(&sq, (x, y), 5, 162).unwrap();
        use nec_proto::chunk::{terrain_chunk_with_decorations, TerrainSquare};
        let blob = terrain_chunk_with_decorations(
            &[TerrainSquare { x: 0, y: 0, z: 0, sprites: &sq.sprites }],
            &[], &[], &[], &[], &[],
            &|pos, _| match pos.index {
                0 => ObjectBody::Plain,
                i if i == slot => category.clone(),
                _ => ObjectBody::Groundcover,
            },
        ).unwrap();
        let hex: String = blob[44..44 + fields[4].len() / 2].iter().map(|b| format!("{b:02x}")).collect();
        assert_eq!(hex, fields[4]);
    }
    let current_rows = rows.replace("42.22.2", "42.23.0");
    let mut current_worldgen = worldgen.clone();
    current_worldgen[7] = 253;
    assert!(world.install_stock_nature(&current_rows, &worldgen, &data.game_map).is_err());
    assert!(world.install_stock_nature(rows, &current_worldgen, &data.game_map).is_err());
    assert_eq!(world.install_stock_nature(&current_rows, &current_worldgen, &data.game_map).unwrap(), 4);
    assert_eq!(world.install_stock_nature(rows, &worldgen, &data.game_map).unwrap(), 4);
    for (x, y, expected, name, species, spawn) in [
        (10727, 9392, 1, "Shrubby St. John's wort", 15, 0),
        (10742, 9393, 1, "Arrowwood viburnum", 7, 0),
        (10731, 9392, 1, "White Beard-tongue", 10, 0),
        (10739, 9417, 2, "Blackberry", 4, 42),
    ] {
        let sq = world.square(x, y, 0).unwrap();
        assert_eq!(sq.stock_plant.as_ref().unwrap().slot, expected);
        let Some(ObjectBody::Seasonal(category)) = plants.imported_category(&sq, (x, y), 5, 162)
            else { panic!("no category at {x},{y}") };
        assert_eq!((category.name, category.species, category.spawn_time), (name, species, spawn));
        assert!(category.children.is_empty());
        if expected == 2 {
            world.record_removed_object(nec_world::RemovedMapObject {
                square: (x, y, 0), authored_index: sq.legacy_object_index(1), sprite: sq.sprites[1],
            });
            let shifted = world.square(x, y, 0).unwrap();
            assert_eq!(shifted.stock_plant.as_ref().unwrap().slot, 1);
            assert_eq!(plants.imported_name(&shifted, 1), Some(name));
        }
        world.record_removed_object(nec_world::RemovedMapObject {
            square: (x, y, 0), authored_index: sq.legacy_object_index(expected), sprite: sq.sprites[expected],
        });
        let after = world.square(x, y, 0).unwrap();
        assert!(after.stock_plant.is_none());
        assert!(plants.imported_category(&after, (x, y), 5, 162).is_none());
    }
}

#[test]
fn stock_nature_removal_preserves_sibling_identity_and_attachments() {
    let media = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
    let mut data = GameData::load(&media, "Muldraugh, KY").unwrap();
    let world = std::sync::Arc::get_mut(&mut data.world).unwrap();
    let mut worldgen = b"WGEN\0\0\0\xfb\0\x05stock".to_vec();
    worldgen.extend([0; 16]);
    let rows = "NECROD_STOCK_NATURE_V1\t42.22.2\tMuldraugh, KY\tstock\n\
        10768\t9384\t0\tblends_natural_01_21\tf_bushes_1_9:f_bushes_1_105\n\
        10773\t9387\t0\tblends_natural_01_23\n\
        10739\t9417\t0\tblends_natural_01_21\tf_bushes_1_4:f_bushes_1_68\td_generic_1_23\n\
        10731\t9392\t0\tblends_natural_01_22\td_plants_1_34:d_plants_1_42\td_generic_1_23\n";
    world.install_stock_nature(rows, &worldgen, &data.game_map).unwrap();
    let plants = nec_game::town_plants::TownPlants::load(
        &media, &data.game_map, world.tiles(), "stock",
    ).unwrap();
    let replaced = world.square(10768, 9384, 0).unwrap();
    assert_eq!(replaced.sprites.len(), 2);
    assert_eq!(plants.imported_name(&replaced, 1), Some("Red chokeberry"));
    let retained = world.square(10773, 9387, 0).unwrap();
    assert!(matches!(world.tiles().class_of(retained.sprites[1]), Some(nec_world::ObjectClass::Tree(_))));
    for (x, y, name) in [(10739, 9417, "Blackberry"), (10731, 9392, "White Beard-tongue")] {
        let before = world.square(x, y, 0).unwrap();
        assert_eq!(plants.imported_name(&before, 1), Some(name));
        assert_eq!(plants.imported_name(&before, 2), None);
        assert!(plants.imported_category(&before, (x, y), 5, 0).is_none());
        let mut single = before.clone();
        single.sprites.pop();
        let Some(nec_proto::map_object::ObjectBody::Seasonal(category)) =
            plants.imported_category(&single, (x, y), 5, 0)
        else { panic!("missing imported category") };
        assert_eq!(category.name, name);
        assert_eq!(category.children, single.object_attachments[0].1);
        assert_eq!(category.bush_stage, (x == 10739).then_some(0));
        assert_eq!(category.bloom, x == 10731);
        assert_eq!(category.spawn_time, 1);
        single.object_attachments[0].1.push(before.sprites[2]);
        assert!(plants.imported_category(&single, (x, y), 5, 1).is_none());
        if x == 10739 {
            let mut bare = before.clone();
            bare.object_attachments.clear();
            assert_eq!(plants.imported_name(&bare, 1), None);
        }
        assert_eq!(before.sprites.len(), 3);
        let slot = before.legacy_object_index(1);
        let sibling = before.legacy_object_index(2);
        world.record_removed_object(nec_world::RemovedMapObject {
            square: (x, y, 0), authored_index: slot, sprite: before.sprites[1],
        });
        let after = world.square(x, y, 0).unwrap();
        assert_eq!(after.sprites, [before.sprites[0], before.sprites[2]]);
        assert!(after.object_attachments.is_empty());
        assert_eq!(after.live_object_index(slot), None);
        assert_eq!(after.live_object_index(sibling), Some(1));
        assert_eq!(after.legacy_object_index(1), sibling);
    }
}

#[test]
fn stock_nature_preserves_plants_bushes_and_rocks_with_attached_blooms() {
    let Some(mut data) = load() else { return };
    let world = std::sync::Arc::get_mut(&mut data.world).unwrap();
    let mut worldgen = b"WGEN\0\0\0\xfb\0\x05stock".to_vec();
    worldgen.extend([0; 16]);
    let rock_floor = world.square(10_732, 9_397, 0).unwrap().sprites[0];
    let (rock_floor, _) = world.tiles().name_of(rock_floor).unwrap();
    let rows = format!(
        "NECROD_STOCK_NATURE_V1\t42.22.2\t{}\tstock\n\
         10731\t9392\t0\tblends_natural_01_22\td_plants_1_34:d_plants_1_42\n\
         10732\t9397\t0\t{rock_floor}\td_generic_1_23\n\
         10739\t9397\t0\tblends_natural_01_16\tf_bushes_1_2:f_bushes_1_66\n",
        data.game_map
    );
    let tile = |name| world.tiles().sprite_id(name).unwrap();
    let (plant, bloom, rock) = (
        tile("d_plants_1_34"),
        tile("d_plants_1_42"),
        tile("d_generic_1_23"),
    );
    let (marker, bush, bush_bloom) = (
        tile("vegetation_foliage_01_9"),
        tile("f_bushes_1_2"),
        tile("f_bushes_1_66"),
    );
    let authored = world.square(10_739, 9_397, 0).unwrap();
    assert_eq!(authored.sprites[1], marker);
    assert_eq!(
        world
            .install_stock_nature(&rows, &worldgen, &data.game_map)
            .unwrap(),
        3
    );
    let sq = world.square(10_731, 9_392, 0).unwrap();
    assert!(sq.stock_nature);
    assert_eq!(sq.sprites[1], plant);
    assert_eq!(sq.object_attachments, [(1, vec![bloom])]);
    let sq = world.square(10_732, 9_397, 0).unwrap();
    assert!(sq.stock_nature);
    assert!(sq.sprites.contains(&rock));
    let sq = world.square(10_739, 9_397, 0).unwrap();
    assert_eq!(sq.sprites, [authored.sprites[0], bush]);
    assert_eq!(sq.object_attachments, [(1, vec![bush_bloom])]);
    assert_eq!(sq.live_object_index(1), None);
    assert_eq!(sq.live_object_index(sq.legacy_object_index(1)), Some(1));

    let (blob, _) = data.chunk_blob(10_731 / 8, 9_392 / 8);
    let mut attached = vec![0, 1, 0];
    attached.extend(plant.to_be_bytes());
    attached.push(3); // one attachment
    attached.extend(bloom.to_be_bytes());
    attached.push(8); // copyTargetAlpha
    assert!(blob.windows(attached.len()).any(|bytes| bytes == attached));
    let (blob, _) = data.chunk_blob(10_732 / 8, 9_397 / 8);
    assert!(blob.windows(4).any(|bytes| bytes == rock.to_be_bytes()));
}

#[test]
fn the_third_stock_kitchen_keeps_canonical_food_samples_after_the_last_generator_stops() {
    use nec_game::{
        electricity::{Coverage, Rules},
        fixtures::store_with_failure_injection,
        population::Sandbox,
    };
    use nec_persist::{Key, SqliteStore, StoreWrite};
    use nec_proto::{classes::FoodTail, inventory::ContainerId, item::ItemRecord};

    let Some(data) = load() else { return };
    let (x, y, z) = (10_744_i32, 9_458_i32, 0);
    let square = data
        .world
        .chunk(x.div_euclid(8), y.div_euclid(8))
        .unwrap()
        .squares
        .into_iter()
        .find(|square| {
            (i32::from(square.x), i32::from(square.y), square.z)
                == (x.rem_euclid(8), y.rem_euclid(8), z)
        })
        .unwrap();
    assert_eq!(square.room.as_deref(), Some("kitchen"));
    assert_eq!(square.sprites[2], 2049);
    let path = std::env::temp_dir().join(format!("necrod-third-kitchen-{}.db", std::process::id()));
    let (store, fail) = store_with_failure_injection(Box::new(SqliteStore::open(&path).unwrap()));
    let mut inventory = data.inventory(store, 8);
    let sandbox = Sandbox::parse("ElecShutModifier = 1,\nTimeSinceApo = 1,");
    inventory
        .save_food_storage_settings(&sandbox, Vec::new())
        .unwrap();
    let both = Coverage::new(Rules::default(), [[10_743, 9_466, 0], [10_745, 9_466, 0]]);
    let last = Coverage::new(Rules::default(), [[10_745, 9_466, 0]]);
    let off = Coverage::default();
    let box_id = |container_index| ContainerId::ObjectContainer {
        x,
        y,
        z: z as i8,
        index: 2,
        container_index,
    };
    let saved_index = square.legacy_object_index(2);
    let proof = |slot| Key::Meta(format!("m6:food_appliance_power:{x}:{y}:{z}:{saved_index}:{slot}:2049"));
    let marker = |id| Key::Meta(format!("m6:carried_food:{id}"));
    let world_clock = "m6:world_age_hours";
    let generator = Key::Meta("m8:test:kitchen-generator".to_owned());
    let apple = inventory.catalog().lookup("Base.Apple").unwrap();
    inventory.set_food_clock(30.5, 3);
    inventory
        .commit_item_edits_with_generator_power(
            &[],
            vec![StoreWrite::put(generator.clone(), vec![1])],
            &both,
        )
        .unwrap();
    for (slot, id, age, frozen) in [
        (0, 9001, 0.75, true),
        (0, 9002, 0.0, false),
        (0, 9003, 1.0, false),
        (1, 9004, 0.5, true),
    ] {
        inventory
            .insert_item(
                &box_id(slot),
                ItemRecord::fresh_food(
                    apple,
                    id,
                    &FoodTail {
                        age,
                        heat: Some(0.4),
                        is_frozen: frozen,
                        freezing_time: frozen.then_some(100.0),
                        ..Default::default()
                    },
                ),
            )
            .unwrap();
    }
    inventory
        .store_mut()
        .commit(&[StoreWrite::delete(marker(9003))])
        .unwrap();
    let before = [
        inventory.items_in(&box_id(0)).unwrap(),
        inventory.items_in(&box_id(1)).unwrap(),
    ];
    let powered_proof = inventory.store().get(&proof(0)).unwrap();
    let powered_marker = inventory.store().get(&marker(9001)).unwrap();
    inventory.set_food_clock(31.0, 3);
    inventory
        .commit_item_edits_with_generator_power(&[], Vec::new(), &last)
        .unwrap();
    assert_eq!(inventory.store().get(&proof(0)).unwrap(), powered_proof);
    assert_eq!(inventory.items_in(&box_id(0)).unwrap(), before[0]);

    inventory.set_food_clock(31.25, 3);
    let stop = || vec![StoreWrite::delete(generator.clone())];
    fail();
    assert!(inventory
        .commit_item_edits_with_generator_power(&[], stop(), &off)
        .is_err());
    assert_eq!(inventory.items_in(&box_id(0)).unwrap(), before[0]);
    assert_eq!(inventory.items_in(&box_id(1)).unwrap(), before[1]);
    assert_eq!(inventory.store().get(&proof(0)).unwrap(), powered_proof);
    assert_eq!(
        inventory.store().get(&marker(9001)).unwrap(),
        powered_marker
    );
    assert_eq!(inventory.store().get(&generator), Some(vec![1]));
    assert_eq!(
        inventory.store().meta(world_clock),
        Some(30.5_f64.to_be_bytes().to_vec())
    );

    inventory
        .commit_item_edits_with_generator_power(&[], stop(), &off)
        .unwrap();
    let get = |rows: &[nec_proto::item::ItemContainerData], slot: usize, id| {
        rows[slot]
            .items
            .iter()
            .find(|item| item.id() == id)
            .unwrap()
            .food()
            .unwrap()
    };
    let stopped = inventory.object_containers(x, y, z, 2).unwrap();
    let slot_proof = inventory.store().get(&proof(0)).unwrap();
    assert_ne!(slot_proof, powered_proof);
    assert_eq!(slot_proof.len(), 17);
    assert!(inventory.store().get(&generator).is_none());
    assert_eq!(
        inventory.store().meta(world_clock),
        Some(31.25_f64.to_be_bytes().to_vec())
    );
    assert_eq!(
        (
            get(&stopped, 0, 9001).age,
            get(&stopped, 0, 9001).freezing_time
        ),
        (0.75, Some(75.0))
    );
    assert_eq!(
        (
            get(&stopped, 1, 9004).age,
            get(&stopped, 1, 9004).freezing_time
        ),
        (0.5, Some(100.0))
    );
    assert_eq!(
        (
            get(&stopped, 0, 9003).age,
            get(&stopped, 0, 9003).last_frozen_update
        ),
        (1.0, Some(31.25))
    );
    assert_eq!(inventory.object_containers(x, y, z, 2).unwrap(), stopped);

    inventory.set_food_clock(31.75, 3);
    let partial = inventory.object_containers(x, y, z, 2).unwrap();
    let thaw = (0.5_f32 / 1.5) * 100.0;
    for (slot, id) in [(0, 9001), (1, 9004)] {
        let old = get(&stopped, slot, id);
        let new = get(&partial, slot, id);
        assert_eq!(
            new,
            FoodTail {
                freezing_time: Some(old.freezing_time.unwrap() - thaw),
                last_aged: 31.75,
                last_frozen_update: Some(31.75),
                ..old
            }
        );
    }
    let shelf = get(&stopped, 0, 9002);
    assert_eq!(
        get(&partial, 0, 9002).age,
        (f64::from(shelf.age) + 0.5 / 24.0) as f32
    );

    drop(inventory);
    let mut inventory = data.inventory(Box::new(SqliteStore::open(&path).unwrap()), 8);
    inventory
        .save_food_storage_settings(&sandbox, Vec::new())
        .unwrap();
    inventory.set_food_clock(31.75, 3);
    inventory.rebuild_generator_food_power(&off).unwrap();
    assert_eq!(inventory.store().get(&proof(0)).unwrap(), slot_proof);
    assert_eq!(inventory.object_containers(x, y, z, 2).unwrap(), partial);

    inventory.set_food_clock(32.75, 3);
    let thawed = inventory.object_containers(x, y, z, 2).unwrap();
    for (slot, id) in [(0, 9001), (1, 9004)] {
        let old = get(&partial, slot, id);
        let new = get(&thawed, slot, id);
        assert_eq!(
            new,
            FoodTail {
                age: (f64::from(old.age) + 1.0 / 24.0) as f32,
                last_aged: 32.75,
                last_frozen_update: Some(32.75),
                freezing_time: None,
                is_frozen: false,
                ..old
            }
        );
    }
    inventory.set_food_clock(33.0, 3);
    inventory
        .commit_item_edits_with_generator_power(&[], Vec::new(), &last)
        .unwrap();
    let lit = inventory.object_containers(x, y, z, 2).unwrap();
    let old = get(&thawed, 1, 9004);
    assert_eq!(
        get(&lit, 1, 9004),
        FoodTail {
            age: (f64::from(old.age) + 0.25 / 24.0) as f32,
            last_aged: 33.0,
            last_frozen_update: Some(33.0),
            ..old
        }
    );
    drop(inventory);
    let _ = std::fs::remove_file(path);
}

#[test]
fn spawn_region_payload_has_the_captured_size_and_shape() {
    let Some(data) = load() else { return };
    let muldraugh = &data.spawn_regions[0];
    assert_eq!(muldraugh.points.len(), 25, "25 professions in the capture");
    let total: usize = muldraugh.points.iter().map(|(_, list)| list.len()).sum();
    assert_eq!(total, 262, "262 points in the captured Muldraugh region");
    let payload = SpawnRegion {
        region: 1,
        name: muldraugh.name.clone(),
        file: muldraugh.file.clone(),
        points: muldraugh.points.clone(),
    }
    .encode();
    // The capture's packet is 16,778 bytes: 3 bytes of marker and id, then
    // this payload.
    assert_eq!(payload.len(), 16_775);
}

#[test]
fn dictionary_registry_matches_stock_4223_counts() {
    let Some(data) = load() else { return };
    // WorldDictionaryReadable.lua from 20261217-221118-stock-4223-nature.
    assert!(data.items.lookup("Base.NutritionistMag").is_some());
    assert!(
        data.summary
            .starts_with("5093 items, 219 entities, 210 sprite configs, 8 overlay configs"),
        "{}",
        data.summary
    );
}

#[test]
fn the_dictionary_is_built_once_and_framed() {
    let Some(data) = load() else { return };
    let framed = &data.world_dictionary;
    let blob_length = i32::from_be_bytes(framed[..4].try_into().unwrap()) as usize;
    assert_eq!(framed.len(), 4 + blob_length);
    assert_eq!(framed, &frame_blob(&framed[4..framed.len() - 23]));
}

#[test]
fn the_installed_body_locations_supply_wear_rules_and_layer_order() {
    let Some(data) = load() else { return };
    let slots = data.items.body_locations();
    assert!(slots.replaces("base:hat", "base:fullhat"));
    assert!(slots.replaces("base:fullhat", "base:maskeyes"));
    assert!(!slots.replaces("base:bandage", "base:bandage"));
    assert!(slots.replaces("base:back", "base:back"));
    assert!(slots.order("base:tshirt").unwrap() < slots.order("base:jacket_bulky").unwrap());
}

#[test]
fn regions_follow_the_map_list_and_skip_maps_without_spawn_points() {
    let Some(media) = find_media_dir().filter(|m| m.join("scripts").is_dir()) else {
        return;
    };
    let regions = nec_game::spawn_region_files(&media, "Muldraugh, KY; Rosewood, KY;;No Such Map");
    assert_eq!(
        regions,
        [
            (
                "Muldraugh, KY".to_owned(),
                "media/maps/Muldraugh, KY/spawnpoints.lua".to_owned()
            ),
            (
                "Rosewood, KY".to_owned(),
                "media/maps/Rosewood, KY/spawnpoints.lua".to_owned()
            ),
        ]
    );
}

#[test]
fn zombie_attachments_match_stock_outfit_samples() {
    let Some(data) = load() else { return };
    let mut inventory = data.inventory(Box::new(nec_persist::MemoryStore::new()), 43);
    let samples = [
        (
            "HockeyPsycho",
            false,
            1_195_591_200,
            6,
            &[("Blade On Back", "Base.Machete", 9)][..],
        ),
        (
            "HockeyPsycho",
            false,
            1_514_332_166,
            100,
            &[("Blade On Back", "Base.Machete", 11)][..],
        ),
        (
            "Police",
            true,
            156_620_513,
            6,
            &[("Holster Right", "Base.Pistol", 6)][..],
        ),
        (
            "Police",
            true,
            1_539_333_977,
            6,
            &[
                ("Holster Right", "Base.Pistol", 6),
                ("Rifle On Back", "Base.Shotgun", 8),
            ][..],
        ),
        ("Police", true, 1_028_782_924, 6, &[][..]),
        (
            "Police",
            true,
            1_801_326_470,
            100,
            &[("Rifle On Back", "Base.JS3T_Shotgun", 6)][..],
        ),
        (
            "Generic01",
            true,
            1_791_883_955,
            100,
            &[("Knife in Back", "Base.KnifeFillet", 3)][..],
        ),
        (
            "Generic01",
            true,
            451_496_584,
            100,
            &[("Knife Left Leg", "Base.TinOpener_Old", 5)][..],
        ),
        (
            "Generic01",
            true,
            850_459_535,
            100,
            &[("Knife Shoulder", "Base.Screwdriver", 7)][..],
        ),
        (
            "Generic01",
            false,
            1_042_659_151,
            100,
            &[("Knife Stomach", "Base.Fork", 2)][..],
        ),
    ];
    for (outfit, female, seed, chance, wanted) in samples {
        let appearance =
            data.outfit_items
                .appearance(outfit, female, seed, false, inventory.catalog(), chance);
        let actual: Vec<_> = appearance
            .attachments
            .iter()
            .map(|item| {
                (
                    item.location.as_str(),
                    item.full_type.as_str(),
                    item.condition,
                )
            })
            .collect();
        assert_eq!(actual, wanted, "{outfit} seed {seed}");
        let corpse = inventory.dress_outfit(appearance.garments, appearance.attachments);
        let order = nec_proto::item::saved_order(&corpse.container.items);
        for (link, (slot, full_type, condition)) in corpse.attached.iter().zip(wanted.iter()) {
            let item = order[link.1 as usize];
            assert_eq!(link.0, *slot);
            assert_eq!(
                Some(item.registry_id()),
                inventory.catalog().lookup(full_type)
            );
            assert_eq!(item.condition(), Some(*condition));
        }
        assert_eq!(corpse.attached.len(), wanted.len());
        if wanted.iter().any(|(slot, _, _)| *slot == "Holster Right") {
            assert!(order.iter().any(|item| Some(item.registry_id())
                == inventory.catalog().lookup("Base.HolsterSimple_Black")));
        }
    }
}

#[test]
fn the_outfit_seed_reproduces_stock_zombie_hair_and_beard() {
    let Some(data) = load() else { return };
    let inventory = data.inventory(Box::new(nec_persist::MemoryStore::new()), 43);
    // The variant seeds and visual values from the stock-client M5 samples.
    let first = 4_796_603_595_182_515_856;
    let second = 13_138_676_878_738_835_900;
    for (outfit, female, seed, model, beard, color) in [
        (
            "Backpacker",
            false,
            first,
            "Donny",
            Some("PointyChin"),
            [166, 164, 159],
        ),
        (
            "Backpacker",
            false,
            second,
            "Picard",
            Some("PointyChin"),
            [166, 164, 159],
        ),
        (
            "Backpacker",
            true,
            first,
            "RachelCurly",
            None,
            [156, 130, 86],
        ),
        (
            "StreetSports",
            false,
            first,
            "LongBraids",
            Some(""),
            [188, 177, 157],
        ),
        (
            "OfficeWorker",
            false,
            first,
            "ShortAfroCurly",
            Some(""),
            [166, 164, 159],
        ),
        (
            "Classy",
            false,
            first,
            "CentreParting",
            Some("LongScruffy"),
            [119, 119, 112],
        ),
        ("Classy", true, first, "Bald", None, [188, 177, 157]),
        (
            "Biker",
            false,
            first,
            "CrewCut",
            Some("Long"),
            [169, 133, 81],
        ),
        (
            "PrivateMilitia",
            false,
            first,
            "CrewCut",
            Some("Long"),
            [188, 177, 157],
        ),
    ] {
        let appearance =
            data.outfit_items
                .appearance(outfit, female, seed, false, inventory.catalog(), 0);
        assert_eq!(appearance.hair.model.as_deref(), Some(model), "{outfit}");
        assert_eq!(appearance.hair.beard.as_deref(), beard, "{outfit}");
        assert_eq!(appearance.hair.color, Some(color), "{outfit}");
    }
}

#[test]
fn default_world_discovers_city_assets_and_explicit_maps_keep_their_order() {
    let Some(media) = find_media_dir().filter(|m| m.join("scripts").is_dir()) else {
        return;
    };
    let active = "Muldraugh, KY";
    let default = GameData::load_default(&media, active).unwrap();
    assert_eq!(default.game_map, active);
    let region_names: Vec<_> = default
        .spawn_regions
        .iter()
        .map(|r| r.name.as_str())
        .collect();
    assert_eq!(region_names[0], active);
    assert!(region_names[1..].windows(2).all(|pair| pair[0] < pair[1]));

    for city in ["Riverside, KY", "Rosewood, KY"] {
        let region = default
            .spawn_regions
            .iter()
            .find(|r| r.name == city)
            .unwrap();
        assert_eq!(region.file, format!("media/maps/{city}/spawnpoints.lua"));
        assert!(region
            .points
            .iter()
            .any(|(profession, points)| { profession == "unemployed" && !points.is_empty() }));
    }

    let configured = GameData::load(&media, "Rosewood, KY; Riverside, KY").unwrap();
    assert_eq!(
        configured.game_map,
        "Rosewood, KY;Riverside, KY;Muldraugh, KY"
    );
    assert_eq!(configured.spawn_regions[0].name, "Rosewood, KY");
    assert_eq!(configured.spawn_regions[1].name, "Riverside, KY");
    assert_eq!(configured.spawn_regions.len(), 2);
    for region in configured.spawn_regions {
        let from_default = default
            .spawn_regions
            .iter()
            .find(|r| r.name == region.name)
            .unwrap();
        assert_eq!(region, *from_default);
    }
}

/// The real loot tables, the real item scripts and the real map, together: open
/// every container of the starting house and check it fills from the room's own
/// distribution. Also prints how much of the roll the server cannot build yet.
#[test]
fn the_starting_houses_containers_fill_from_the_installed_loot_tables() {
    let Some(data) = load() else { return };
    assert!(data.loot.room_count() > 100, "Distributions.lua parsed");
    assert!(
        data.loot.procedural_count() > 100,
        "ProceduralDistributions.lua parsed"
    );
    assert!(
        data.items.len() > 2_000,
        "item scripts parsed: {}",
        data.items.len()
    );
    let mut inventory = data.inventory(Box::new(nec_persist::MemoryStore::new()), 1);
    let view = nec_game::MapView(data.world.clone());
    use nec_game::inventory::WorldView;
    let mut opened = 0;
    let mut with_items = 0;
    let mut rooms = std::collections::BTreeSet::new();
    for x in 10_730..10_770 {
        for y in 9_400..9_430 {
            let Some(square) = view.square(x, y, 0) else {
                continue;
            };
            for (index, sprite) in square.sprites.iter().enumerate() {
                let Some(tile) = view.tile_containers(*sprite) else {
                    continue;
                };
                if tile.primary.is_none() {
                    continue;
                }
                let id = nec_proto::inventory::ContainerId::ObjectContainer {
                    x,
                    y,
                    z: 0,
                    index: index as i16,
                    container_index: 0,
                };
                let Ok(items) = inventory.open_container(&id) else {
                    continue;
                };
                opened += 1;
                with_items += usize::from(!items.is_empty());
                // The classes the live run should look for, by where they are.
                for item in &items {
                    let info = data.items.info(item.registry_id()).unwrap();
                    if !matches!(
                        info.script.kind.as_str(),
                        "normal" | "food" | "literature" | "clothing"
                    ) {
                        println!(
                            "  class item at ({x},{y}) object {index}: {} ({})",
                            info.full_type, info.script.kind
                        );
                    }
                }
                rooms.insert(square.room.clone().unwrap_or_else(|| "outdoors".into()));
            }
        }
    }
    println!(
        "opened {opened} containers, {with_items} with items; rooms {rooms:?}; stats {:?}",
        inventory.stats
    );
    assert!(opened > 5, "only {opened} containers near the spawn");
    assert!(inventory.stats.containers_filled as usize == opened);
}

/// How much of the install's loot the server can build: the share of table
/// weight, per item class, that `Type = Normal` covers. The number that decides
/// whether the next step is more item classes.
#[test]
fn how_much_of_the_loot_weight_is_buildable_today() {
    let Some(data) = load() else { return };
    let dir = find_media_dir().unwrap().join("lua/server/Items");
    let procedural = std::fs::read_to_string(dir.join("ProceduralDistributions.lua")).unwrap();
    let table =
        nec_game::lua_table::table_after(&procedural, "ProceduralDistributions.list =").unwrap();
    let mut by_kind: std::collections::BTreeMap<String, f64> = Default::default();
    let mut unknown = 0.0;
    let mut total = 0.0;
    let mut by_label: std::collections::BTreeMap<String, f64> = Default::default();
    for (_, list) in &table.fields {
        let nec_game::lua_table::Value::Table(list) = list else {
            continue;
        };
        let Some(items) = list.table("items") else {
            continue;
        };
        for pair in items.array.chunks(2) {
            if let [nec_game::lua_table::Value::Str(name), nec_game::lua_table::Value::Number(weight)] =
                pair
            {
                total += weight;
                match data.items.lookup(name).and_then(|id| data.items.info(id)) {
                    Some(info) => *by_kind.entry(info.script.kind.clone()).or_default() += weight,
                    None => unknown += weight,
                }
                // Buildable, or the label the skip counter would use.
                let label = match data.items.lookup(name) {
                    Some(id) => match data.items.can_build(id) {
                        Ok(()) => "BUILT".to_owned(),
                        Err(label) => label,
                    },
                    None => "unknown name".to_owned(),
                };
                *by_label.entry(label).or_default() += weight;
            }
        }
    }
    println!("total weight {total:.0}, unknown names {unknown:.0}");
    for (label, weight) in &by_label {
        println!("  skip-rule {label:70} {:5.1}%", weight / total * 100.0);
    }
    let mut reasons: std::collections::BTreeMap<String, usize> = Default::default();
    for id in 0..data.items.len() {
        if let Some(info) = data.items.info(id as i16) {
            if info.script.complex {
                let reason = info.script.complex_reason.clone().unwrap_or_default();
                *reasons
                    .entry(format!("{} / {reason}", info.script.kind))
                    .or_default() += 1;
            }
        }
    }
    println!("complex (not built) items by rule: {reasons:?}");
    let mut components: std::collections::BTreeMap<String, usize> = Default::default();
    for id in 0..data.items.len() {
        if let Some(info) = data.items.info(id as i16) {
            for component in &info.script.components {
                *components.entry(component.clone()).or_default() += 1;
            }
        }
    }
    println!("entity components by type (items defining them): {components:?}");
    // The install's loot is mostly food, clothing, weapons and books: if nearly
    // all of it reads as `normal`, the script class is not being read.
    let normal = by_kind.get("normal").copied().unwrap_or(0.0);
    assert!(
        normal / total < 0.6,
        "normal is {:.0}% of the loot weight",
        normal / total * 100.0
    );
    assert!(by_kind.get("food").copied().unwrap_or(0.0) > 0.0);
    for (kind, weight) in &by_kind {
        println!("  {kind:12} {:5.1}%", weight / total * 100.0);
    }
    assert!(total > 0.0);
}

/// Every script the server says it can build, built from the real install and read
/// back as the class it is: the base fields size, the class tail decodes and ends
/// exactly at the end of the item. For weapons, keys, maps and moveables the capture
/// has no item to compare bytes with, so this round trip (and the row list) is the
/// oracle, not a recorded byte string.
#[test]
fn every_buildable_script_builds_and_reads_back_as_its_class() {
    let Some(data) = load() else { return };
    let mut built: std::collections::BTreeMap<String, usize> = Default::default();
    let mut refused: std::collections::BTreeMap<String, usize> = Default::default();
    for index in 0..data.items.len() {
        let registry = index as i16;
        let info = data.items.info(registry).unwrap();
        let kind = info.script.kind.clone();
        if let Err(label) = data.items.can_build(registry) {
            *refused.entry(label).or_default() += 1;
            continue;
        }
        let id = 1_233_423 + index as i32;
        let item = data
            .items
            .build(registry, id, 42)
            .unwrap_or_else(|| panic!("{} did not build", info.full_type));
        assert_eq!(item.id(), id);
        let end = item.tail_offset().unwrap_or_else(|| {
            panic!("{}: base fields cannot be sized", info.full_type);
        });
        let ok = match kind.as_str() {
            "normal" | "drainable" | "weaponpart" => end == item.as_bytes().len(),
            "literature" => item.literature().is_some(),
            "clothing" => item.clothing().is_some(),
            "food" => item.food().is_some(),
            "weapon" => item.weapon().is_some(),
            "key" => item.key().is_some(),
            "alarmclock" => item.alarm_clock().is_some(),
            "alarmclockclothing" => item.alarm_clothing().is_some(),
            "map" => item.map().is_some(),
            "container" => item.bag().is_some(),
            "moveable" => item.moveable().is_some(),
            "radio" => item.radio().is_some(),
            other => panic!("{}: built a kind with no reader: {other}", info.full_type),
        };
        assert!(ok, "{} ({kind}) does not read back", info.full_type);
        *built.entry(kind).or_default() += 1;
    }
    println!("built scripts by class: {built:?}");
    println!("refused scripts by reason: {refused:?}");
    assert!(refused.keys().all(|label| !label.contains("not attempted")));
}

#[test]
fn stock_radios_keep_authored_weight_and_device_data() {
    use nec_persist::MemoryStore;
    use nec_proto::item::ItemContainerData;

    let Some(data) = load() else { return };
    let mut inventory = data.inventory(Box::new(MemoryStore::new()), 42);
    inventory.player_joined(1, "radio-weight", 0);
    for (number, (name, weight)) in [
        ("Base.RadioBlack", 1.5),
        ("Base.RadioMakeShift", 1.5),
        ("Base.RadioRed", 1.5),
        ("Base.WalkieTalkie2", 1.0),
        ("Base.WalkieTalkie3", 1.0),
        ("Base.WalkieTalkie4", 1.25),
        ("Base.WalkieTalkie5", 1.5),
    ].into_iter().enumerate() {
        let registry = data.items.lookup(name).unwrap();
        let script = &data.items.info(registry).unwrap().script;
        assert_eq!(script.weight, weight, "{name}");
        let id = 1_300_000 + number as i32;
        let item = inventory.build_item(registry, id).unwrap();
        assert_eq!(item.base_fields().unwrap().weight, None, "{name}");
        let radio = item.radio().unwrap();
        assert_eq!(Some(radio.moveable.world_sprite.as_str()), script.world_object_sprite.as_deref());
        assert!(radio.moveable.light.is_none());
        let device = radio.device.as_ref().unwrap();
        assert_eq!(Some(device.min_channel_range), script.device.min_channel);
        assert_eq!(Some(device.max_channel_range), script.device.max_channel);
        assert_eq!(device.is_portable, script.device.is_portable);
        assert_eq!(device.is_battery_powered, script.device.uses_battery);

        let mut contents = ItemContainerData::new("inventory", 50);
        contents.items.push(item.clone());
        inventory.set_player_inventory(1, contents).unwrap();
        assert_eq!(inventory.player_carry_weight(1, |_| false, 1.0), weight, "{name}");

        if name == "Base.RadioRed" {
            // Legacy Necrod wrote this tile weight as a custom value. Treat it
            // like any other saved custom weight when loading the radio.
            let legacy = item.with_custom_weight(5.0).unwrap();
            let mut contents = ItemContainerData::new("inventory", 50);
            contents.items.push(legacy.clone());
            inventory.set_player_inventory(1, contents).unwrap();
            inventory.player_left(1);
            inventory.player_joined(1, "radio-weight", 0);
            let saved = inventory.player_inventory(1).unwrap().items.pop().unwrap();
            assert_eq!(saved, legacy);
            assert_eq!(saved.radio().unwrap(), radio);
            assert_eq!(inventory.player_carry_weight(1, |_| false, 1.0), 5.0);
        }
    }

    let chair = data.items.lookup("Base.Mov_WoodenChair").unwrap();
    assert_eq!(data.items.info(chair).unwrap().script.weight, 7.5);
    let chair = inventory.build_item(chair, 1_300_100).unwrap();
    assert_eq!(chair.base_fields().unwrap().weight, Some(7.5));
    assert_eq!(chair.moveable().unwrap().world_sprite, "furniture_seating_indoor_02_5");
}

#[test]
fn stock_clothing_weight_uses_the_display_name_and_keeps_saved_weight() {
    use nec_game::inventory::Move;
    use nec_persist::MemoryStore;
    use nec_proto::{inventory::ContainerId, item::ItemContainerData};

    let Some(data) = load() else { return };
    let mut inventory = data.inventory(Box::new(MemoryStore::new()), 42);
    inventory.player_joined(1, "clothing-weight", 0);
    let build = |name, id| {
        data.items
            .build(data.items.lookup(name).unwrap(), id, 42)
            .unwrap()
    };
    let fallback_type = "Base.MakeUp_BraveHeart";
    let translated_type = "Base.Tshirt_WhiteTINT";
    let makeup = build(fallback_type, 1_300_000);
    let shirt = build(translated_type, 1_300_001);
    let makeup_script = &data.items.info(makeup.registry_id()).unwrap().script;
    let shirt_script = &data.items.info(shirt.registry_id()).unwrap().script;
    assert_eq!(makeup_script.weight, 1.0);
    assert!(data.items.display_name(fallback_type).is_none());
    assert_eq!(data.items.display_name(translated_type), Some("T-shirt"));
    assert_eq!(data.items.clothing_actual_weight(&makeup), Some(0.0));
    assert_eq!(
        data.items.clothing_actual_weight(&shirt),
        Some(shirt_script.weight)
    );

    let weighted = makeup.with_custom_weight(2.25).unwrap();
    let custom = weighted.with_custom_name(None).unwrap();
    let named = custom.with_custom_name(Some("Stage makeup")).unwrap();
    let plain_override = weighted.with_display_name("Face paint").unwrap();
    assert!(!plain_override.item_stats_fields().unwrap().custom_name);
    let type_named = shirt.with_custom_name(Some(translated_type)).unwrap();
    assert_eq!(data.items.clothing_actual_weight(&custom), Some(0.0));
    assert_eq!(data.items.clothing_actual_weight(&named), Some(2.25));
    assert_eq!(data.items.clothing_actual_weight(&plain_override), Some(2.25));
    assert_eq!(data.items.clothing_actual_weight(&type_named), Some(0.0));

    let mut root = ItemContainerData::new("inventory", 50);
    root.items = vec![custom.clone(), shirt.clone()];
    inventory.set_player_inventory(1, root).unwrap();
    inventory.player_left(1);
    inventory.player_joined(1, "clothing-weight", 0);
    let saved = inventory.player_inventory(1).unwrap();
    assert!(saved.items.contains(&custom));
    assert_eq!(
        inventory.player_carry_weight(1, |_| false, 1.0),
        shirt_script.weight
    );
    assert_eq!(
        inventory.player_carry_weight(1, |_| true, 0.3),
        shirt_script.weight * 0.3
    );

    let player = ContainerId::PlayerInventory { player: 1 };
    let mut entry = Move {
        item_id: custom.id(),
        source: player,
        destination: ContainerId::Floor {
            x: 10_760,
            y: 9_423,
            z: 0,
            squares: Vec::new(),
        },
        offset: None,
    };
    assert_eq!(inventory.moved_weight(&entry), 0.0);
    let mut contents = ItemContainerData::new("inventory", 50);
    contents.items.push(named.clone());
    inventory.set_player_inventory(1, contents).unwrap();
    assert_eq!(inventory.player_carry_weight(1, |_| false, 1.0), 2.25);
    entry.item_id = named.id();
    assert_eq!(inventory.moved_weight(&entry), 2.25);

    let bag = build("Base.Bag_Schoolbag", 1_300_002);
    let bag_weight = data.items.info(bag.registry_id()).unwrap().script.weight;
    let mut tail = bag.bag().unwrap();
    tail.contents.items.push(custom);
    let loaded_bag = bag.with_bag(&tail).unwrap();
    let mut contents = ItemContainerData::new("inventory", 50);
    contents.items.push(loaded_bag);
    inventory.set_player_inventory(1, contents).unwrap();
    assert_eq!(inventory.player_carry_weight(1, |_| false, 1.0), bag_weight);
}

#[test]
fn stock_moveable_fallback_keeps_identity_and_separates_pickup_records() {
    use nec_game::inventory::{ItemCatalog, Move};
    use nec_persist::MemoryStore;
    use nec_proto::{inventory::ContainerId, item::{ItemContainerData, ItemRecord}};

    let Some(data) = load() else { return };
    let media = find_media_dir().unwrap();
    let authored = ItemCatalog::from_scripts(&nec_game::scripts::scan(&media.join("scripts")).unwrap());
    let mut inventory = data.inventory(Box::new(MemoryStore::new()), 42);
    inventory.player_joined(1, "moveable-weight", 0);
    let mut root = ItemContainerData::new("inventory", 50);
    for (number, (name, authored_weight, weight)) in [
        ("Base.BlacksmithAnvilAssembled", 40.0, 1.0),
        ("Base.Hematite", 2.5, 1.0),
        ("Base.HematiteLarge", 5.0, 1.0),
        ("Base.LargeBellows", 40.0, 1.0),
        ("Base.Malachite", 2.5, 1.0),
        ("Base.MalachiteLarge", 5.0, 1.0),
        ("Base.Mov_IndustrialDishwasher", 0.5, 1.0),
        ("Base.Mov_TrailerCounter", 0.5, 1.0),
        ("Base.Mov_TrailerFridge", 0.5, 1.0),
        ("Base.Mov_WhiteHalfCounter", 0.5, 1.0),
        ("Base.Moveable", 0.5, 0.0),
    ].into_iter().enumerate() {
        let registry = data.items.lookup(name).unwrap();
        assert_eq!(authored.info(registry).unwrap().script.weight, authored_weight, "{name}");
        let script = &data.items.info(registry).unwrap().script;
        assert_eq!(script.weight, weight, "{name}");
        assert!(!script.custom_weight);
        assert!(script.world_object_sprite.as_deref().and_then(|sprite| data.world.tiles().moveable_by_name(sprite)).is_none());
        assert_eq!(data.items.display_name(name).is_some_and(|display| display != name), weight == 1.0);
        let id = 1_300_000 + number as i32;
        let item = inventory.build_item(registry, id).unwrap();
        assert_eq!((item.registry_id(), item.id()), (registry, id));
        assert_eq!(item.base_fields().unwrap().weight, None);
        assert_eq!(&item.as_bytes()[item.tail_offset().unwrap()..], &[0, 0, 0]);
        root.items.push(item);
    }
    inventory.set_player_inventory(1, root.clone()).unwrap();
    assert_eq!(inventory.player_carry_weight(1, |_| false, 1.0), 10.0);

    let generic = data.items.lookup("Base.Moveable").unwrap();
    let coffee = data.items.lookup("Base.Mov_CoffeeMaker").unwrap();
    let coffee = inventory.build_item(coffee, 1_300_100).unwrap();
    let body = coffee.moveable().unwrap();
    assert_eq!(body.world_sprite, "appliances_cooking_01_56");
    let coffee_tile = data.world.tiles().moveable_by_name(&body.world_sprite).unwrap();
    assert_eq!(coffee_tile.custom_item(), None);
    assert_eq!(coffee.base_fields().unwrap().weight, Some(4.0));
    let pickup = ItemRecord::fresh_moveable(generic, 1_300_101, Some(4.0), &body);
    let legacy = root.items[0].with_custom_weight(40.0).unwrap();
    root.items = vec![legacy.clone(), coffee.clone(), pickup.clone()];
    inventory.set_player_inventory(1, root).unwrap();
    inventory.player_left(1);
    inventory.player_joined(1, "moveable-weight", 0);
    let saved = inventory.player_inventory(1).unwrap();
    for item in [&legacy, &coffee, &pickup] {
        assert!(saved.items.contains(item));
    }
    assert_eq!(inventory.player_carry_weight(1, |_| false, 1.0), 48.0);
    let moved_weight = |inventory: &mut nec_game::inventory::Inventory, item_id| {
        inventory.moved_weight(&Move {
            item_id,
            source: ContainerId::PlayerInventory { player: 1 },
            destination: ContainerId::Floor { x: 10_760, y: 9_423, z: 0, squares: Vec::new() },
            offset: None,
        })
    };
    assert_eq!(moved_weight(&mut inventory, legacy.id()), 40.0);
    assert_eq!(moved_weight(&mut inventory, pickup.id()), 4.0);
}

/// The content inputs of `M4-PERSISTENCE.md` 6e, checked against the numbers the
/// spec states for this install.
#[test]
fn the_install_content_the_builders_read_matches_what_the_spec_counts() {
    let Some(media) = find_media_dir().filter(|m| m.join("scripts").is_dir()) else {
        return;
    };
    let data = load().unwrap();
    let tiles = data.world.tiles();
    println!(
        "IsMoveAble tiles in every definition file: {}",
        tiles.moveable_count()
    );
    // The spec counts 6,383 `IsMoveAble` entries in `newtiledefinitions.tiles.txt`
    // alone, so the loaded tiles (all files) are at least that many.
    assert!(
        tiles.moveable_count() >= 6_383,
        "{}",
        tiles.moveable_count()
    );
    let mut keys: std::collections::BTreeMap<String, usize> = Default::default();
    for tile in tiles.moveables() {
        for (key, _) in &tile.properties {
            *keys.entry(key.clone()).or_default() += 1;
        }
    }
    println!("property keys on IsMoveAble tiles: {keys:?}");

    let read = |parts: &[&str]| {
        let file = parts.iter().fold(media.clone(), |dir, part| dir.join(part));
        std::fs::read_to_string(file).unwrap_or_default()
    };
    let maps = nec_game::content::parse_map_ids(&read(&[
        "lua",
        "client",
        "ISUI",
        "Maps",
        "ISMapDefinitions.lua",
    ]));
    println!(
        "map ids: {} of which {} contain Stash",
        maps.len(),
        maps.iter().filter(|id| id.contains("Stash")).count()
    );
    assert!(!maps.is_empty(), "LootMaps.Init has keys");
    let channels = nec_game::content::parse_radio_channels(&read(&["radio", "RadioData.xml"]));
    let mut by_category: std::collections::BTreeMap<&str, usize> = Default::default();
    for channel in &channels {
        *by_category.entry(channel.category.as_str()).or_default() += 1;
    }
    println!("radio channels: {by_category:?}");
    // The spec: 18 entries: 5 Radio, 10 Television, 2 Amateur, 1 Military.
    assert_eq!(channels.len(), 18);
    assert_eq!(by_category.get("Radio"), Some(&5));
    assert_eq!(by_category.get("Television"), Some(&10));
    assert_eq!(by_category.get("Amateur"), Some(&2));
    assert_eq!(by_category.get("Military"), Some(&1));
}

/// Facts about the install's scripts that decide a rule, printed so a status note
/// can state them rather than assume them.
#[test]
fn what_the_scripts_say_about_the_rules_the_spec_leaves_open() {
    let Some(data) = load() else { return };
    let mut padlock = (0, 0, 0); // Padlock only, DigitalPadlock only, both
    let mut float_vs_double = Vec::new();
    let mut drainables = 0;
    let mut moveable_refused = Vec::new();
    for index in 0..data.items.len() {
        let info = data.items.info(index as i16).unwrap();
        let script = &info.script;
        match (script.kind.as_str(), script.padlock, script.digital_padlock) {
            ("key", true, false) => padlock.0 += 1,
            ("key", false, true) => padlock.1 += 1,
            ("key", true, true) => padlock.2 += 1,
            _ => {}
        }
        if matches!(script.kind.as_str(), "drainable" | "weaponpart") {
            drainables += 1;
            if let Some(delta) = script.use_delta.filter(|d| *d > 0.0) {
                let single = (1.0f32 / delta).floor() as i32;
                let double = (1.0f64 / f64::from(delta)).floor() as i32;
                if single != double {
                    float_vs_double.push((info.full_type.clone(), delta, single, double));
                }
            }
        }
        if matches!(script.kind.as_str(), "moveable" | "radio") {
            if let Err(label) = data.items.can_build(index as i16) {
                moveable_refused.push((
                    info.full_type.clone(),
                    script.world_object_sprite.clone(),
                    label,
                ));
            }
        }
    }
    println!("keys (Padlock only, DigitalPadlock only, both): {padlock:?}");
    println!(
        "{drainables} drainables and parts; {} where 1/UseDelta floors differently in f32 and f64 (the server uses f32: the live client does): {float_vs_double:?}",
        float_vs_double.len()
    );
    println!(
        "moveables and radios refused: {}: {moveable_refused:?}",
        moveable_refused.len()
    );
}

/// What `M4-PERSISTENCE.md` 6f counts, checked against the install's own tile files,
/// and the test the spec asks for: the chunks around the starting house are written
/// with class 17 for every door sprite (with `north` from which property matched), 26
/// for glass and 41 for a standalone window frame. The expectation comes from the raw properties
/// (`read_sheets`), not from the classifier under test.
#[test]
fn the_starting_areas_chunks_carry_the_classes_6f_names() {
    let Some(data) = load() else { return };
    let media = find_media_dir().unwrap();
    let tiles = data.world.tiles();
    let counts = tiles.class_counts();
    println!("tile classes: {counts:?}");
    assert_eq!((counts.door_north, counts.door_west), (162, 163));
    assert_eq!(counts.doors_force_locked, 4);

    // Expectation from the raw properties: sprite id -> (class, north).
    use std::collections::HashMap;
    let mut expected: HashMap<i32, (u8, bool)> = HashMap::new();
    let mut frames = Vec::new();
    for file in std::fs::read_dir(media.join("tile_definitions")).unwrap() {
        let path = file.unwrap().path();
        if path.extension().is_none_or(|e| e != "tiles") {
            continue;
        }
        let Ok(sheets) = nec_world::read_sheets(&std::fs::read(&path).unwrap()) else {
            continue;
        };
        for sheet in sheets {
            for (index, properties) in sheet.tiles.iter().enumerate() {
                let has = |key: &str| properties.iter().any(|(name, _)| name == key);
                let Some(id) = tiles.sprite_id(&format!("{}_{index}", sheet.name)) else {
                    continue;
                };
                let entry = if has("curtainN") || has("curtainS") {
                    Some((8, true))
                } else if has("curtainW") || has("curtainE") {
                    Some((8, false))
                } else if has("doorN") {
                    Some((17, true))
                } else if has("doorW") {
                    Some((17, false))
                } else if has("windowN") {
                    Some((26, true))
                } else if has("windowW") {
                    Some((26, false))
                } else if has("WindowN") {
                    Some((41, true))
                } else if has("WindowW") {
                    Some((41, false))
                } else {
                    None
                };
                if let Some(entry) = entry {
                    expected.entry(id).or_insert(entry);
                } else if has("doorFrN") || has("doorFrW") {
                    frames.push(id);
                }
            }
        }
    }
    assert_eq!(frames.len(), 11, "6 + 5 frame tiles");
    assert_eq!(
        (counts.window_north, counts.window_west),
        (expected.values().filter(|&&(class, north)| class == 26 && north).count(),
         expected.values().filter(|&&(class, north)| class == 26 && !north).count())
    );

    let (mut doors, mut windows, mut frame_objects, mut objects) = (0, 0, 0, 0);
    for wx in 1_338..1_349 {
        for wy in 1_171..1_182 {
            let (blob, source) = data.chunk_blob(wx, wy);
            if source != nec_game::ChunkSource::Map {
                continue;
            }
            let squares = nec_proto::chunk::map_object_classes(&blob)
                .expect("the walk consumes the blob exactly");
            for (_, _, _, list) in squares {
                for (class, sprite, north) in list {
                    objects += 1;
                    match expected.get(&sprite) {
                        Some(&(want, want_north)) => {
                            assert_eq!(class, want, "sprite {sprite}");
                            assert_eq!(north, want_north, "sprite {sprite} north");
                            doors += usize::from(class == 17);
                            windows += usize::from(class == 26);
                        }
                        None => {
                            // A tree is an `IsoTree` (class 28); everything else is plain.
                            let want = if matches!(
                                tiles.class_of(sprite),
                                Some(nec_world::ObjectClass::Tree(_))
                            ) {
                                28
                            } else {
                                0
                            };
                            assert_eq!(class, want, "sprite {sprite} is a plain object or a tree");
                            frame_objects += usize::from(frames.contains(&sprite));
                        }
                    }
                }
            }
        }
    }
    println!("{objects} objects: {doors} doors, {windows} windows, {frame_objects} frames");
    assert!(doors > 20, "the area has doors: {doors}");
    assert!(windows > 20, "the area has windows: {windows}");
}

#[test]
fn rosewood_window_frame_does_not_stream_as_a_second_glass_object() {
    let Some(data) = load() else { return };
    let (x, y) = (10634_i32, 10264_i32);
    let (blob, source) = data.chunk_blob(x.div_euclid(8), y.div_euclid(8));
    assert_eq!(source, nec_game::ChunkSource::Map);
    let (_, _, _, objects) = nec_proto::chunk::map_object_classes(&blob)
        .unwrap()
        .into_iter()
        .find(|(lx, ly, z, _)| i32::from(*lx) == x.rem_euclid(8) && i32::from(*ly) == y.rem_euclid(8) && *z == 0)
        .unwrap();
    let windows: Vec<_> = objects.iter().filter(|(class, _, _)| *class == 26).collect();
    let glass = data.world.tiles().sprite_id("fixtures_windows_01_25").unwrap();
    assert_eq!(windows, [&(26, glass, true)]);
}

/// A window a client opened is still open in the next chunk built for its square: the
/// stored state (`object_state::set_window_sync`) overrides the fresh body, and only
/// that window's bytes change. This is the starting-house window at (10744, 9412, 0)
/// previously stored at index 3, before the overlay was attached to the floor.
#[test]
fn an_opened_window_is_written_open_in_its_chunk_and_nothing_else_changes() {
    use nec_persist::{Key, MemoryStore, Store, StoreWrite};

    let Some(data) = load() else { return };
    let (wx, wy) = (10_744 / 8, 9_412 / 8);
    let xyz = ((9_412 % 8) * 8) as i16; // x 10744 is local 0, y 9412 is local 4
    let hash = nec_proto::inventory::java_string_hash(nec_game::object_state::WINDOW);
    let record = |open: u8| {
        let mut value = hash.to_be_bytes().to_vec();
        value.extend_from_slice(&[open, 0, 0, 0, 0, 0, 0, 0, 50]);
        let mut legacy = MemoryStore::new();
        legacy
            .commit(&[StoreWrite::put(
                Key::ObjectState {
                    wx,
                    wy,
                    xyz,
                    object: 3,
                },
                value,
            )])
            .unwrap();
        data.inventory(Box::new(legacy), 1)
            .store()
            .object_states(wx, wy)
    };
    let (closed, _) = data.chunk_blob_with_state(wx, wy, &[], &[]);
    let (shut, _) = data.chunk_blob_with_state(wx, wy, &[], &record(0));
    let (open, _) = data.chunk_blob_with_state(wx, wy, &[], &record(1));
    assert_eq!(closed.len(), open.len());
    // Opening changes the sprite and open flag. Ignore the CRC at bytes 9..17.
    let differing = |a: &[u8], b: &[u8]| -> Vec<usize> {
        (17..a.len()).filter(|at| a[*at] != b[*at]).collect()
    };
    assert_eq!(differing(&closed, &shut), Vec::<usize>::new());
    let at = *differing(&closed, &open).last().unwrap();
    let square = data.world.square(10744, 9412, 0).unwrap();
    let sprite = square.sprites[square.live_object_index(3).unwrap()];
    let Some(nec_world::ObjectClass::Window(window)) = data.world.tiles().class_of(sprite)
        else { panic!("expected starting-house window") };
    assert_eq!(&closed[at - 5..at - 1], &window.closed_sprite.to_be_bytes());
    let mut expected = closed.clone();
    expected[at - 5..at - 1].copy_from_slice(&window.open_sprite.unwrap().to_be_bytes());
    expected[at] = 1;
    assert_eq!(differing(&expected, &open), Vec::<usize>::new());
    assert_eq!((closed[at], open[at]), (0, 1));
    // That byte is the first of a class-26 window body: the class byte and the
    // special-object flag sit before the sprite id and the bit header.
    assert_eq!(open[at - 8..at - 6], [2, 1], "flagsObj 2, serialise");
    assert_eq!(open[at - 6], 26, "IsoWindow");
}

/// What `M5-ZOMBIES.md` 6b says the install holds, read through the loaders: the sandbox
/// preset, the zone definitions (76 zones), and the intensity grid; and what the spawner
/// makes of the chunks around the starting house.
#[test]
fn the_installs_population_inputs_load_and_the_spawner_fills_the_starting_area() {
    let Some(data) = load() else { return };
    let pop = &data.population;
    println!("sandbox {:?}", pop.sandbox);
    // `Apocalypse.lua`: Zombies 4, ZombieLore Speed 4, SprinterPercentage 0.
    assert_eq!(
        pop.sandbox,
        nec_game::population::Sandbox {
            zombies: nec_game::population::ZombiePopulation::Stock {
                selection: nec_game::population::ZombieCount::Normal,
                multiplier: 0.65,
            },
            population_timing: nec_game::population::PopulationTiming {
                respawn_hours: 0.0,
                respawn_unseen_hours: 0.0,
                respawn_multiplier: 0.0,
                ..nec_game::population::PopulationTiming::default()
            },
            locked_houses: 6,
            literature_cooldown: 45,
            generator_spawning: 4,
            erosion_speed: 4,
            hours_for_corpse_removal: 216.0,
            // Apocalypse.lua overrides SandboxOptions' Java removal list.
            world_item_removal_list: concat!(
                "Base.Hat, Base.Glasses, Base.Maggots, Base.Slug, Base.Slug2, ",
                "Base.Snail, Base.Worm, Base.Dung_Mouse, Base.Dung_Rat",
            ).into(),
            discomfort_factor: 0.8,
            speed: 4,
            toughness: 4,
            sprinter_percentage: 0,
            player_spawn_removal: 1,
            strength: 2,
            zombies_drag_down: true,
            rear_vulnerability: 3,
            active_only: 1,
            chance_of_attached_weapon: 6,
            endurance_regen: 3,
            nutrition: true,
            muscle_strain_factor: 0.7,
            firearm_jam_multiplier: 1.0,
            wound_infection_factor: 1.0,
            pump: nec_game::population::PumpSandbox {
                maximum: 0.8,
                ..nec_game::population::PumpSandbox::default()
            },
            ..nec_game::population::Sandbox::default()
        }
    );
    println!(
        "zones {} entries {} rooms with an entry {}",
        pop.outfits.zone_count(),
        pop.outfits.entry_count(),
        pop.outfits.room_count()
    );
    assert_eq!(pop.outfits.zone_count(), 76, "the spec counts 76 zones");
    assert!(pop.outfits.entry_count() > 76);

    // Chunks around the spawn (10745, 9412): the grid, then the spawner on top of it.
    let mut intensity_total = 0u32;
    let mut chunks = 0;
    let mut zombies = 0;
    let mut unmasked_zombies = 0;
    let unmasked = pop.sandbox.clone().overridden_by("ZombieVoronoiNoise = false,");
    let mut by_outfit = std::collections::BTreeMap::<i32, u32>::new();
    let mut in_rooms_with_entries = 0;
    let mut next = 0i16;
    for wx in 1_334..=1_352 {
        for wy in 1_167..=1_185 {
            let Some(chunk) = data.world.chunk(wx, wy) else {
                continue;
            };
            chunks += 1;
            intensity_total += u32::from(chunk.intensity);
            unmasked_zombies += nec_game::population::Population::target_count(
                &unmasked, 1, (wx, wy), chunk.intensity, 0.0,
            );
            let made = pop.spawn_chunk(
                1,
                (wx, wy),
                &chunk,
                &mut || {
                    next += 1;
                    Some(next - 1)
                },
                &|_, _| false,
            );
            assert_eq!(made.len() as u32, pop.count(1, (wx, wy), chunk.intensity));
            for zombie in &made {
                *by_outfit.entry(zombie.outfit_id).or_default() += 1;
                // Every zombie stands inside its chunk.
                assert!((zombie.x - (wx * 8) as f32) < 8.0 && zombie.x >= (wx * 8) as f32);
                assert!((zombie.y - (wy * 8) as f32) < 8.0 && zombie.y >= (wy * 8) as f32);
            }
            zombies += made.len() as u32;
            in_rooms_with_entries += chunk
                .squares
                .iter()
                .filter(|s| {
                    s.z == 0
                        && s.room
                            .as_deref()
                            .is_some_and(|r| !pop.outfits.entries_for(r).is_empty())
                })
                .count();
        }
    }
    println!(
        "{chunks} chunks, intensity {intensity_total}, {zombies} zombies, {} distinct outfit ids, {} ground squares in rooms that have outfit entries",
        by_outfit.len(),
        in_rooms_with_entries
    );
    let expected = f64::from(intensity_total) * 0.65;
    assert!(
        (f64::from(unmasked_zombies) - expected).abs() < 30.0,
        "{unmasked_zombies} unmasked zombies around expected {expected}"
    );
    assert!(zombies < unmasked_zombies, "noise reduces authored density");
    assert!(zombies > 100, "the area is not empty: {zombies}");
}

#[test]
fn the_installs_outfit_list_matches_the_indices_the_stock_client_reported() {
    let Some(data) = load() else { return };
    let table = &data.population.table;
    assert_eq!(table.female.len(), 170);
    assert_eq!(table.male.len(), 239);
    // The outfits the stock client's own zombies carried, by index (live run, round 3).
    for (index, name) in [
        (50, "Detective"),
        (57, "Farmer"),
        (64, "Generic01"),
        (68, "Generic05"),
        (69, "Generic_Skirt"),
        (101, "PoliceState"),
        (165, "Young"),
        (213, "Foreman"),
    ] {
        assert_eq!(table.index(name), Some(index), "{name}");
    }
    // Every spawn point list names a profession the creation screen offers.
    assert!(data.spawn_regions[0]
        .points
        .iter()
        .any(|(p, _)| p == "burglar"));
}

#[test]
fn a_spawn_point_inside_a_house_has_a_building_box_that_contains_it() {
    let Some(data) = load() else { return };
    let mut inside = 0;
    let mut total = 0;
    for (_, points) in &data.spawn_regions[0].points {
        for (x, y, z) in points {
            total += 1;
            if let Some((x0, y0, x1, y1)) = data
                .world
                .building_bounds_at(*x as i32, *y as i32, *z as i32)
            {
                assert!(x0 <= *x as i32 && *x as i32 <= x1 && y0 <= *y as i32 && *y as i32 <= y1);
                assert!(x1 - x0 < 200 && y1 - y0 < 200, "a building, not the cell");
                inside += 1;
            }
        }
    }
    eprintln!("{inside} of {total} spawn points are inside a building");
    assert!(inside > 0, "some spawn points are indoors");
}

/// Every chunk of the area the players spawn in is served from the map or, where the map has
/// neither `(0,0,0)` nor `(7,7,0)`, from the map plus a ground tile; none is a placeholder for
/// a read that failed. The counts are printed (`cargo test -- --nocapture`).
#[test]
fn the_spawn_area_is_served_from_the_map_with_no_failed_read() {
    use nec_game::ChunkSource;
    let Some(data) = load() else { return };
    let (mut map, mut ground, mut placeholder, mut failed) = (0, 0, 0, 0);
    let mut first_ground = None;
    let (mut unresolved, mut chunks_with_unresolved) = (0, 0);
    for wx in 1_320..1_392 {
        for wy in 1_160..1_332 {
            if let Some(chunk) = data.world.chunk(wx, wy) {
                unresolved += chunk.unresolved;
                chunks_with_unresolved += usize::from(chunk.unresolved > 0);
            }
            match data.chunk_blob(wx, wy).1 {
                ChunkSource::Map => map += 1,
                ChunkSource::MapWithGround => {
                    ground += 1;
                    first_ground.get_or_insert((wx, wy));
                }
                ChunkSource::Placeholder => placeholder += 1,
                ChunkSource::Failed => failed += 1,
            }
        }
    }
    eprintln!(
        "chunks: {map} from the map, {ground} with the ground tile added (first {first_ground:?}), {placeholder} outside every map, {failed} failed reads; tiles whose name no definition knows (left out of a chunk): {unresolved} in {chunks_with_unresolved} chunks"
    );
    assert_eq!(failed, 0);
}

/// Trees (6c5): every tile with the `tree` property and every `vegetation_trees*` tile is an
/// `IsoTree` on the wire (class 28); none is a plain object (an invisible wall). The counts are
/// printed (`-- --nocapture`).
#[test]
fn every_tree_tile_in_the_spawn_area_is_written_as_class_28() {
    use nec_proto::chunk::map_object_classes;
    use nec_proto::map_object::CLASS_TREE;
    let Some(data) = load() else { return };
    let tiles = data.world.tiles();
    let classified = tiles.class_counts().trees;
    let (mut as_tree, mut as_plain_tree_sprite, mut forest_chunks) = (0, 0, 0);
    let mut densest = (0, 0, 0);
    for wx in 1_320..1_392 {
        for wy in 1_160..1_332 {
            let (blob, _) = data.chunk_blob(wx, wy);
            let Some(squares) = map_object_classes(&blob) else {
                continue;
            };
            let mut here = 0;
            for (_, _, _, objects) in squares {
                for (class, sprite, _) in objects {
                    let is_tree_sprite = matches!(
                        tiles.class_of(sprite),
                        Some(nec_world::ObjectClass::Tree(_))
                    );
                    if class == CLASS_TREE {
                        as_tree += 1;
                        here += 1;
                    } else if is_tree_sprite {
                        as_plain_tree_sprite += 1;
                    }
                }
            }
            forest_chunks += usize::from(here > 0);
            if here > densest.2 {
                densest = (wx, wy, here);
            }
        }
    }
    eprintln!(
        "tree tiles classified: {classified}; in the spawn area: {as_tree} trees as class 28 in {forest_chunks} chunks (densest {densest:?}); {as_plain_tree_sprite} tree sprites written plain"
    );
    assert!(classified > 0);
    assert!(as_tree > 0);
    assert_eq!(as_plain_tree_sprite, 0);
}

/// Every outfit gives its zombies garments the item scripts know (6c7): a corpse is not empty by
/// construction. The totals are printed (`-- --nocapture`).
#[test]
fn chunk_corpse_wear_reaches_worn_items_and_reduces_condition_per_hole() {
    let data = load().expect("installed outfit catalog");
    let mut inventory = data.inventory(Box::new(nec_persist::MemoryStore::new()), 1);
    let mut rng = nec_game::loot::Rng::new(2026);
    let mut damaged = 0;
    for seed in 1..=8 {
        let mut look = data.outfit_items.appearance(
            "Generic01", false, seed, false, inventory.catalog(), 0,
        );
        look.corpse_wear(3, inventory.catalog(), &mut rng);
        let corpse = inventory.dress_outfit(look.garments, Vec::new());
        for item in &corpse.container.items {
            let visual = item.visual().unwrap();
            let holes = visual.arrays[2].iter().filter(|&&v| v != 0).count() as u8;
            if holes > 0 {
                let max = inventory.catalog().info(item.registry_id()).unwrap().script.condition_max;
                assert_eq!(item.condition(), Some(max.saturating_sub(holes * 3)));
                damaged += 1;
            }
        }
    }
    assert!(damaged > 0);
}

#[test]
fn the_installs_outfits_resolve_to_worn_items() {
    use nec_persist::MemoryStore;
    let Some(data) = load() else { return };
    let mut inventory = data.inventory(Box::new(MemoryStore::new()), 1);
    let table = &data.population.table;
    let (female_defs, male_defs) = data.outfit_items.outfit_count();
    let (mut with_items, mut empty, mut garments) = (0, Vec::new(), 0);
    for (female, list) in [(true, &table.female), (false, &table.male)] {
        for name in list {
            let selected = data
                .outfit_items
                .garments(name, female, 7, false, inventory.catalog());
            let worn = inventory.dress_outfit(selected, Vec::new()).worn;
            garments += worn.len();
            if worn.is_empty() {
                empty.push(name.clone());
            } else {
                with_items += 1;
            }
        }
    }
    let bag_id = inventory.catalog().lookup("Base.Bag_DuffelBag").unwrap();
    // The stock save's variant seed for outfit 0x007d011e in capture frame 12126.
    let bag_outfit = data.outfit_items.garments(
        "StreetSports",
        false,
        2_081_285_209,
        false,
        inventory.catalog(),
    );
    let corpse = inventory.dress_outfit(bag_outfit, Vec::new());
    let (contents, worn) = (corpse.container, corpse.worn);
    let saved = nec_proto::item::saved_order(&contents.items);
    let bag_index = worn
        .iter()
        .find(|(location, _)| location == "base:back")
        .unwrap()
        .1 as usize;
    let bag = saved[bag_index];
    assert_eq!(bag.registry_id(), bag_id);
    assert!(
        bag.bag().is_some(),
        "the wearable still carries its bag container"
    );
    let mut actual: Vec<_> = contents
        .items
        .iter()
        .map(|item| {
            let visual = item.visual().unwrap();
            (
                visual.full_type,
                visual.tint.unwrap(),
                visual.texture_choice,
            )
        })
        .collect();
    actual.sort_by(|left, right| left.0.cmp(&right.0));
    let actual: Vec<_> = actual
        .iter()
        .map(|(name, tint, texture)| (name.as_str(), *tint, *texture))
        .collect();
    assert_eq!(
        actual,
        [
            ("Base.Bag_DuffelBag", [255, 255, 255], Some(3)),
            ("Base.Boxers_White", [98, 77, 76], None),
            ("Base.Shoes_TrainerTINT", [209, 130, 205], None),
            ("Base.Shorts_ShortSport", [255, 255, 255], Some(2)),
            ("Base.Socks_Ankle", [53, 43, 61], None),
            ("Base.Tshirt_WhiteTINT", [49, 40, 54], None),
        ]
    );
    eprintln!(
        "{female_defs} female and {male_defs} male outfit definitions; {with_items} outfits dress their zombies, {} give nothing ({:?}...), {garments} garments in all",
        empty.len(),
        empty.iter().take(6).collect::<Vec<_>>()
    );
    assert!(with_items > 100);
}

#[test]
#[ignore = "prints one forest chunk's squares"]
fn show_the_forest_chunk() {
    let Some(data) = load() else { return };
    let chunk = data.world.chunk(1_320, 1_200).unwrap();
    let tiles = data.world.tiles();
    for square in chunk.squares.iter().take(14) {
        let described: Vec<String> = square
            .sprites
            .iter()
            .map(|s| {
                format!(
                    "{s:#x}{}",
                    if matches!(tiles.class_of(*s), Some(nec_world::ObjectClass::Tree(_))) {
                        "T"
                    } else {
                        ""
                    }
                )
            })
            .collect();
        eprintln!("({},{},{}) {:?}", square.x, square.y, square.z, described);
    }
}

#[test]
#[ignore = "prints chunks with a few trees, to find a tree standing alone"]
fn show_chunks_with_a_lone_tree() {
    let Some(data) = load() else { return };
    let tiles = data.world.tiles();
    let mut shown = 0;
    for wx in 1_330..1_392 {
        for wy in 1_160..1_332 {
            let Some(chunk) = data.world.chunk(wx, wy) else {
                continue;
            };
            let trees: Vec<_> = chunk
                .squares
                .iter()
                .filter(|s| {
                    s.z == 0
                        && s.sprites.iter().any(|p| {
                            matches!(tiles.class_of(*p), Some(nec_world::ObjectClass::Tree(_)))
                        })
                })
                .collect();
            let buildings = chunk.squares.iter().any(|s| s.room.is_some());
            if trees.len() == 1 && !buildings && chunk.squares.len() == 64 {
                let t = trees[0];
                eprintln!(
                    "lone tree at ({}, {}) size sprites {:?}",
                    wx * 8 + i32::from(t.x),
                    wy * 8 + i32::from(t.y),
                    t.sprites
                );
                shown += 1;
                if shown >= 6 {
                    return;
                }
            }
        }
    }
}

#[test]
#[ignore = "prints the sprite ids the server writes for the lone tree near (10642, 9354)"]
fn show_the_lone_tree_sprites() {
    let Some(data) = load() else { return };
    let tiles = data.world.tiles();
    let chunk = data.world.chunk(10_642 / 8, 9_354 / 8).unwrap();
    for square in chunk.squares.iter().filter(|s| {
        s.z == 0
            && (
                10_642 / 8 * 8 + i32::from(s.x),
                9_354 / 8 * 8 + i32::from(s.y),
            ) == (10_642, 9_354)
    }) {
        for sprite in &square.sprites {
            eprintln!(
                "server writes sprite {sprite} ({sprite:#x}) = {:?}, class {:?}",
                tiles.name_of(*sprite),
                tiles.class_of(*sprite)
            );
        }
    }
}

#[test]
#[ignore = "prints the names of sprite ids the reference server wrote as trees"]
fn show_reference_tree_names() {
    let Some(data) = load() else { return };
    let tiles = data.world.tiles();
    for id in [
        1_050_626, 1_057_794, 2_097_664, 2_098_688, 2_099_200, 2_100_224, 2_100_736, 1_580_035,
    ] {
        eprintln!("{id} = {:?}", tiles.name_of(id));
    }
}

#[test]
#[ignore = "prints the chunks with the most trees"]
fn show_densest_forest() {
    let Some(data) = load() else { return };
    let tiles = data.world.tiles();
    let mut best = Vec::new();
    for wx in 1_330..1_392 {
        for wy in 1_160..1_332 {
            let Some(chunk) = data.world.chunk(wx, wy) else {
                continue;
            };
            let n = chunk
                .squares
                .iter()
                .filter(|s| {
                    s.z == 0
                        && s.sprites.iter().any(|p| {
                            matches!(tiles.class_of(*p), Some(nec_world::ObjectClass::Tree(_)))
                        })
                })
                .count();
            best.push((n, wx * 8 + 4, wy * 8 + 4));
        }
    }
    best.sort_unstable_by(|a, b| b.cmp(a));
    eprintln!("densest: {:?}", &best[..8]);
}

#[test]
#[ignore = "prints the squares the server builds around (11092, 10316)"]
fn show_chunk_at_forest() {
    let Some(data) = load() else { return };
    let tiles = data.world.tiles();
    let chunk = data.world.chunk(11092 / 8, 10316 / 8).unwrap();
    for s in chunk.squares.iter().filter(|s| s.z == 0).take(6) {
        let names: Vec<_> = s.sprites.iter().map(|p| (*p, tiles.name_of(*p))).collect();
        eprintln!("({}, {}) {:?}", s.x, s.y, names);
    }
}

#[test]
#[ignore = "prints chunks holding jumbo tree sprites"]
fn show_jumbo_chunks() {
    let Some(data) = load() else { return };
    let tiles = data.world.tiles();
    let mut found = Vec::new();
    for wx in 1_330..1_392 {
        for wy in 1_160..1_332 {
            let Some(chunk) = data.world.chunk(wx, wy) else {
                continue;
            };
            let n = chunk
                .squares
                .iter()
                .filter(|s| s.sprites.iter().any(|p| *p >= 1_841_152 && *p < 3_100_000))
                .count();
            if n > 0 {
                found.push((n, wx * 8 + 4, wy * 8 + 4));
            }
        }
    }
    found.sort_unstable_by(|a, b| b.cmp(a));
    eprintln!(
        "jumbo chunks {}: {:?}",
        found.len(),
        &found[..found.len().min(6)]
    );
    if let Some((_, x, y)) = found.first() {
        let chunk = data.world.chunk(x / 8, y / 8).unwrap();
        for s in chunk
            .squares
            .iter()
            .filter(|s| s.sprites.iter().any(|p| *p >= 1_841_152 && *p < 3_100_000))
            .take(3)
        {
            eprintln!(
                "({}, {}) {:?}",
                s.x,
                s.y,
                s.sprites
                    .iter()
                    .map(|p| (*p, tiles.name_of(*p)))
                    .collect::<Vec<_>>()
            );
        }
    }
}

#[test]
#[ignore = "prints the bytes the server writes around a tree sprite"]
fn show_tree_bytes() {
    let Some(data) = load() else { return };
    let (blob, _) = data.chunk_blob(11092 / 8, 10316 / 8);
    let pat = 71_691i32.to_be_bytes();
    let i = blob.windows(4).position(|w| w == pat).unwrap();
    let hex: String = blob[i - 14..i + 24]
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    eprintln!("ours {hex}");
}

#[test]
#[ignore = "prints file-6 index-3 jumbo trees nearest (11132, 9908)"]
fn show_nearest_file6_trees() {
    let Some(data) = load() else { return };
    let mut found = Vec::new();
    for wx in 1_330..1_392 {
        for wy in 1_160..1_332 {
            let Some(chunk) = data.world.chunk(wx, wy) else {
                continue;
            };
            for s in chunk.squares.iter().filter(|s| s.z == 0) {
                if s.sprites
                    .iter()
                    .any(|p| (2_097_152..2_359_296).contains(p) && p % 512 == 3)
                {
                    let (x, y) = (wx * 8 + i32::from(s.x), wy * 8 + i32::from(s.y));
                    found.push((-((x - 10_745).abs() + (y - 9_412).abs()), x, y));
                }
            }
        }
    }
    found.sort_unstable();
    eprintln!("nearest {:?}", &found[..found.len().min(5)]);
}

#[test]
#[ignore = "prints what the server sends for the squares around (10641, 10583)"]
fn show_squares_at_file6_tree() {
    use nec_proto::chunk::map_object_classes;
    let Some(data) = load() else { return };
    let tiles = data.world.tiles();
    let (blob, _) = data.chunk_blob(10641 / 8, 10583 / 8);
    for (x, y, z, objects) in map_object_classes(&blob).unwrap() {
        let (wx, wy) = (10641 / 8 * 8 + i32::from(x), 10583 / 8 * 8 + i32::from(y));
        if z == 0
            && (wx - 10641).abs() <= 20
            && (wy - 10583).abs() <= 14
            && objects.iter().any(|(c, _, _)| *c == 28)
        {
            let named: Vec<_> = objects
                .iter()
                .filter(|(c, _, _)| *c == 28)
                .map(|(c, s, _)| (*c, *s, tiles.name_of(*s)))
                .collect();
            eprintln!("({wx}, {wy}) {named:?}");
        }
    }
}

#[test]
#[ignore = "prints our bytes for the file-6 tree at (10641, 10583)"]
fn show_our_file6_tree_bytes() {
    let Some(data) = load() else { return };
    let (blob, _) = data.chunk_blob(10641 / 8, 10583 / 8);
    let pat = 2_105_856i32.to_be_bytes();
    let i = blob.windows(4).position(|w| w == pat).unwrap();
    let hex: String = blob[i - 3..i + 20]
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    eprintln!("ours {hex}");
}

#[test]
fn the_reference_jumbo_tree_square_preserves_its_objects_during_erosion() {
    let Some(data) = load() else { return };
    let (blob, source) = data.chunk_blob(1328, 1166);
    assert_eq!(source, nec_game::ChunkSource::Map);
    let squares = nec_proto::chunk::map_object_classes(&blob).expect("aligned chunk squares");
    let (_, _, _, objects) = squares
        .iter()
        .find(|(x, y, z, _)| (*x, *y, *z) == (6, 4, 0))
        .expect("tree square at (10630, 9332, 0)");
    assert!(objects.contains(&(nec_proto::map_object::CLASS_TREE, 0x20_2600, false)));

    // Join capture frame 1835, request 655: keep the complete square object
    // list, using initialized doNothing instead of a live NatureTrees category.
    let square = [
        0x03, 0, 0, 0, // erosion prefix
        0x13, 0, 1, 0, 0, 1, 0xf0, 0x36, 0, // header and floor
        0, 1, 28, 0, 0x20, 0x26, 0, 0x17, 0, 0x20, 0x26, 3, 8, 4, 9, 6, 0x28, // tree
        0,    // visibility
    ];
    assert!(blob
        .windows(square.len())
        .any(|candidate| candidate == square));
}
