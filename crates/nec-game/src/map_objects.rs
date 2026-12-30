//! What a map object is when it is sent: the class its sprite's properties give it
//! and the body of that class (`docs/M4-PERSISTENCE.md` 6f).
//!
//! The classification itself is `nec_world::TileTable::class_of`, done once when the
//! tile table loads. This turns it into the bytes `nec_proto` writes.

use nec_proto::map_object::{DoorBody, ErosionTree, ObjectBody, WindowBody};
use nec_world::ObjectClass;

/// A window's `health` and `maxHealth` (`M4-PERSISTENCE.md` 6f): the class field's
/// initial value, and a map-built window is `SinglePane`. (100 is `DoublePane`,
/// which a tile never selects.)
pub const WINDOW_HEALTH: i32 = 50;

/// The class and body for an object drawn with a sprite of this class. `None` (a
/// sprite with no door or window property) is a plain `IsoObject`.
///
/// The tile supplies the default door pose and forced lock. The server stores
/// the sandbox lock roll separately and overlays it on this body before sending it.
pub fn object_body(class: Option<&ObjectClass>) -> ObjectBody {
    object_body_at(class, None)
}

/// The `NatureTrees` names in dictionary order (`M5-ZOMBIES.md` 6c5), as a sheet name spells them.
pub(crate) const SPECIES: [&str; 11] = [
    "americanholly",
    "canadianhemlock",
    "virginiapine",
    "riverbirch",
    "cockspurhawthorn",
    "dogwood",
    "carolinasilverbell",
    "yellowwood",
    "easternredbud",
    "redmaple",
    "americanlinden",
];

/// File 6 (`jumbo_trees_big`) ids: `1_048_576 + 4 * 262_144` and the next file's start.
const FILE_6: std::ops::Range<i32> = 2_097_152..2_359_296;

/// NatureTrees uses the species index to locate the existing tree by name.
const TREE_NAMES: [&str; 11] = [
    "American Holly", "Canadian Hemlock", "Virginia Pine", "Riverbirch",
    "Cockspur Hawthorn", "Dogwood", "Carolina Silverbell", "Yellowwood",
    "Eastern Redbud", "Redmaple", "American Linden",
];

// One-based NatureTrees weights for generic tree markers and new sprouts.
pub(crate) const TREE_SOIL: [&[u8]; 12] = [
    &[2, 4, 4, 4, 5, 5, 5, 5, 5, 5, 5],
    &[1, 1, 2, 2, 2, 4, 4, 4, 4, 4, 4, 4, 4, 4, 4, 5, 5, 5, 5],
    &[2, 2, 2, 2, 2, 2, 2, 2, 1, 1, 1, 1, 3, 3, 4, 4, 4, 5],
    &[1, 7, 7, 7, 9, 9, 9, 9, 9, 9, 9],
    &[2, 2, 1, 1, 1, 7, 7, 7, 7, 7, 7, 7, 7, 7, 7, 9, 9, 9, 9],
    &[1, 1, 1, 1, 1, 1, 1, 1, 2, 2, 2, 2, 3, 3, 7, 7, 7, 9],
    &[1, 2, 8, 8, 8, 6, 6, 6, 6, 6, 6, 6, 6],
    &[1, 1, 2, 2, 3, 8, 8, 8, 8, 8, 8, 8, 8, 8, 8, 6, 6, 6, 6, 6],
    &[1, 1, 1, 1, 1, 1, 2, 2, 2, 2, 2, 2, 3, 3, 8, 8, 8, 6],
    &[3, 10, 10, 10, 11, 11, 11, 11, 11, 11, 11],
    &[1, 1, 3, 3, 3, 10, 10, 10, 10, 10, 10, 10, 10, 10, 10, 11, 11, 11, 11],
    &[1, 1, 1, 1, 2, 2, 2, 2, 3, 3, 3, 3, 3, 3, 3, 3, 10, 10, 10, 11],
];

/// Resolve a placed species on a natural floor. Each size uses a different
/// number of columns per seasonal row. An ordinary jumbo can still grow.
pub fn placed_tree(
    tiles: &nec_world::TileTable,
    sprite: i32,
    (x, y): (i32, i32),
    soil: u8,
    season: u8,
    tick: i32,
) -> Option<(i32, ObjectBody)> {
    let ObjectClass::Tree(_) = tiles.class_of(sprite)? else { return None };
    let (sheet, index) = tiles.sheet_of(sprite)?;
    if sheet == "vegetation_trees_01" || sheet == "jumbo_tree_01" {
        let row = TREE_SOIL.get(soil as usize)?;
        let species = row[crate::erosion::square_roll(x, y, row.len() as u32) as usize] - 1;
        let jumbo = sheet == "jumbo_tree_01";
        let stage = if jumbo { 4 } else { 2 } + crate::erosion::grass_fields(x, y).2 / 51;
        let suffix = if jumbo { "JUMBO" } else { "" };
        let id = tiles.sprite_id(&format!("e_{}{suffix}_1_0", SPECIES[species as usize]))?;
        return resolved_tree(tiles, id, species as usize, (x, y), soil, season, stage, stage);
    }
    let key = sheet.strip_prefix("e_")?.strip_suffix("_1")?;
    let (species, stage, max_stage) =
        if let Some(name) = key.strip_suffix("JUMBOXXL") {
            (name, 7, 7)
        } else if let Some(name) = key.strip_suffix("JUMBOXL") {
            (name, 6, 6)
        } else if let Some(name) = key.strip_suffix("JUMBO") {
            let column = if tick >= 50 { 1 } else { index % 2 };
            (name, 4 + column as u8, 5)
        } else {
            (key, 3, 3)
        };
    let species = SPECIES.iter().position(|&s| s == species)?;
    resolved_tree(tiles, sprite - index, species, (x, y), soil, season, stage, max_stage)
}

pub(crate) fn resolved_tree(
    tiles: &nec_world::TileTable, base: i32, species: usize, (x, y): (i32, i32),
    soil: u8, season: u8, stage: u8, max_stage: u8,
) -> Option<(i32, ObjectBody)> {
    let (columns, column) = match stage {
        0..=3 => (4, i32::from(stage)),
        4..=5 => (2, i32::from(stage - 4)),
        _ => (1, 0),
    };
    let main = base + column;
    let ObjectClass::Tree(tree) = tiles.class_of(main)? else { return None };
    let season = if season == 5 { 0 } else { season };
    let canopy = if species < 3 || season == 0 {
        None
    } else {
        let tile = column + columns * (i32::from(season) + 1);
        Some(base + tile)
    };
    let (noise, magic, _) = crate::erosion::grass_fields(x, y);
    Some((main, ObjectBody::SeasonalTree(nec_proto::map_object::SeasonalTree {
        name: TREE_NAMES[species],
        canopy,
        fields: [noise, soil, magic],
        species: species as u8,
        stage,
        max_stage,
        spawn_time: 0,
        season,
        log_yield: tree.log_yield,
        damage: tree.damage,
    })))
}

/// The erosion shape of a file-6 jumbo tree whose map tile is **index 3**: main is index 0 of
/// the sheet and the tile is the attached child (the reference's season-3 offset for
/// `JUMBOXL`/`XXL` sheets is +3). The name id is the species in the sheet name. No other tile
/// has a derivable pair (the season picks the offset), so those stay bare.
fn erosion_of(sprite: i32, sheet: (&str, i32)) -> Option<ErosionTree> {
    let (name, index) = sheet;
    if !FILE_6.contains(&sprite) || index != 3 {
        return None;
    }
    let species = name.strip_prefix("e_")?;
    let at = SPECIES
        .iter()
        .position(|candidate| species.starts_with(candidate))?;
    Some(ErosionTree {
        main: sprite - 3,
        attached: sprite,
        name_id: at as u8,
    })
}

/// [`object_body`] for an object drawn with `sprite`, whose sheet name and tile index are `sheet`.
pub fn object_body_at(
    class: Option<&ObjectClass>,
    sheet: Option<(i32, (&str, i32))>,
) -> ObjectBody {
    match class {
        None => ObjectBody::Plain,
        Some(ObjectClass::Curtain { north, closed_sprite, open_sprite }) => ObjectBody::Curtain {
            open: true, north: *north, closed_sprite: *closed_sprite, open_sprite: *open_sprite,
        },
        Some(ObjectClass::Door(door)) => {
            let mut body = DoorBody::new(
                door.north,
                door.health,
                door.closed_sprite,
                door.open_sprite,
            );
            body.open = door.open;
            body.locked = door.force_locked && !door.open;
            ObjectBody::Door(body)
        }
        Some(ObjectClass::Tree(tree)) => ObjectBody::Tree {
            log_yield: tree.log_yield,
            damage: tree.damage,
            erosion: sheet.and_then(|(sprite, sheet)| erosion_of(sprite, sheet)),
        },
        Some(ObjectClass::Window(window)) => ObjectBody::Window(WindowBody {
            open: false,
            north: window.north,
            health: WINDOW_HEALTH,
            locked: false,
            // `WindowLocked` on the tile; the sandbox roll is in stored state.
            perma_locked: window.perma_locked,
            destroyed: false,
            glass_removed: false,
            open_sprite: window.open_sprite,
            closed_sprite: Some(window.closed_sprite),
            smashed_sprite: window.smashed_sprite,
            glass_removed_sprite: window.glass_removed_sprite,
            max_health: WINDOW_HEALTH,
        }),
        Some(ObjectClass::WindowFrame { north }) => ObjectBody::Custom {
            class: nec_proto::map_object::CLASS_WINDOW_FRAME,
            special: false,
            header: 0,
            body: vec![u8::from(*north)],
        },
    }
}

/// Restore a window or keyed door from its stored object state. The name hash
/// and layout must match the object class built from the map.
pub fn with_stored_state(mut body: ObjectBody, stored: &[u8]) -> ObjectBody {
    if let ObjectBody::Curtain { open, .. } = &mut body {
        if let Some(value) = crate::object_state::curtain_open(stored) {
            *open = value;
        }
        return body;
    }
    if let ObjectBody::Door(mut door) = body {
        if matches!(stored.len(), 11 | 15 | 16)
            && stored[..4]
                == nec_proto::inventory::java_string_hash(crate::object_state::DOOR).to_be_bytes()
        {
            let key = i32::from_be_bytes(stored[7..11].try_into().expect("four key ID bytes"));
            if key != -1 || stored.len() >= 15 {
                door.key_id = key;
                door.open = stored[4] != 0;
                door.locked = stored[5] != 0;
                door.locked_by_key = stored[6] != 0;
            }
            if stored.len() >= 15 {
                door.curtain = stored.get(15).copied().unwrap_or(0) & 7;
                door.custom_lock = stored.get(15)
                    .filter(|&&bits| bits & crate::object_state::CUSTOM_PRESENT != 0)
                    .map(|&bits| bits & crate::object_state::CUSTOM_LOCK != 0);
                door.health = i32::from_be_bytes(stored[11..15].try_into().expect("four health bytes"));
            }
        }
        return ObjectBody::Door(door);
    }
    let ObjectBody::Window(mut window) = body else {
        return body;
    };
    let hash = nec_proto::inventory::java_string_hash(crate::object_state::WINDOW);
    let sync = (stored.len() > 4 && stored[..4] == hash.to_be_bytes())
        .then(|| nec_proto::map_object::WindowSync::parse(&stored[4..]))
        .flatten();
    if let Some(sync) = sync {
        window.open = sync.open;
        window.destroyed = sync.destroyed;
        window.locked = sync.locked;
        window.perma_locked = sync.perma_locked;
        window.glass_removed = sync.glass_removed;
        window.health = sync.health;
    }
    ObjectBody::Window(window)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stock_tree_rows_keep_species_and_move_to_the_mature_column_at_fifty() {
        let media = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
        let world = nec_world::WorldMap::open(&media, "Muldraugh, KY").unwrap();
        let tiles = world.tiles();
        let sprite = |name: &str| tiles.sprite_id(name).unwrap();
        let soil = crate::erosion::soil(10749 / 8, 9397 / 8).2;
        let marker = sprite("vegetation_trees_01_10");
        let (pine, _) = placed_tree(tiles, marker, (10749, 9397), soil, 2, 0)
            .unwrap_or_else(|| panic!("tree marker {marker} {:?}", tiles.sheet_of(marker)));
        assert_eq!(pine, sprite("e_virginiapine_1_2"));
        for (sheet, name, tick, season, stage, offset, child) in [
            ("e_easternredbudJUMBO_1", "Eastern Redbud", 49, 2, 4, 0, Some(6)),
            ("e_easternredbudJUMBO_1", "Eastern Redbud", 50, 2, 5, 1, Some(7)),
            ("e_redmapleJUMBOXXL_1", "Redmaple", 0, 2, 7, 0, Some(3)),
            ("e_redmapleJUMBOXXL_1", "Redmaple", 62, 3, 7, 0, Some(4)),
            ("e_redmapleJUMBOXL_1", "Redmaple", 162, 5, 6, 0, None),
        ] {
            let base = sprite(&format!("{sheet}_0"));
            let (id, body) = placed_tree(tiles, base, (10771, 9381), 2, season, tick).unwrap();
            let ObjectBody::SeasonalTree(tree) = body else { panic!() };
            assert_eq!(id, base + offset);
            assert_eq!(tree.name, name);
            assert_eq!(tree.stage, stage);
            assert_eq!(tree.canopy, child.map(|n| base + n));
        }
    }
    use nec_world::{DoorKind, DoorTile, WindowTile};

    fn door(open: bool, force_locked: bool, health: i32) -> ObjectClass {
        ObjectClass::Door(DoorTile {
            north: true,
            open,
            closed_sprite: 100,
            open_sprite: 102,
            health,
            force_locked,
            kind: DoorKind::Plain,
        })
    }

    #[test]
    fn curtain_pose_selects_both_the_visible_and_the_alternate_sprite() {
        let class = ObjectClass::Curtain { north: true, closed_sprite: 25, open_sprite: 29 };
        let mut stored = nec_proto::inventory::java_string_hash("Curtain").to_be_bytes().to_vec();
        stored.push(0);
        for (body, visible, alternate) in [
            (object_body(Some(&class)), 29, 25_i32),
            (with_stored_state(object_body(Some(&class)), &stored), 25, 29),
        ] {
            assert_eq!(body.class_id(), 8);
            assert_ne!(body.flags_obj(), 0);
            assert_eq!(body.sprite(25), visible);
            let mut out = Vec::new();
            body.write_body(&mut out);
            assert_eq!(out.len(), 14);
            assert_eq!(out[..2], [u8::from(visible == 29), 1]);
            assert_eq!(out[10..], alternate.to_be_bytes());
        }
    }

    #[test]
    fn no_property_is_a_plain_object() {
        assert_eq!(object_body(None), ObjectBody::Plain);
    }

    #[test]
    fn a_door_is_closed_and_unlocked_with_both_sprites_and_the_tiles_health() {
        let ObjectBody::Door(body) = object_body(Some(&door(false, false, 500))) else {
            panic!("a door");
        };
        assert!(!body.open && !body.locked && body.north);
        assert_eq!((body.health, body.max_health), (500, 500));
        assert_eq!((body.closed_sprite, body.open_sprite), (100, 102));
        assert_eq!(
            (body.key_id, body.locked_by_key, body.curtain),
            (-1, false, 0)
        );
    }

    #[test]
    fn a_force_locked_door_is_locked_and_an_open_sprite_tile_is_open_and_unlocked() {
        let ObjectBody::Door(locked) = object_body(Some(&door(false, true, 2000))) else {
            panic!("a door");
        };
        assert!(locked.locked && !locked.open);
        assert_eq!(locked.health, 2000);
        let ObjectBody::Door(open) = object_body(Some(&door(true, false, 500))) else {
            panic!("a door");
        };
        assert!(open.open && !open.locked, "an open door is always unlocked");
    }

    #[test]
    fn a_window_tile_with_window_locked_is_perma_locked_and_the_others_are_not() {
        let tile = |perma_locked| {
            ObjectClass::Window(WindowTile {
                north: true,
                perma_locked,
                closed_sprite: 1,
                open_sprite: Some(1),
                smashed_sprite: Some(1),
                glass_removed_sprite: Some(1),
            })
        };
        let locked = |class: ObjectClass| match object_body(Some(&class)) {
            ObjectBody::Window(body) => (body.perma_locked, body.locked),
            other => panic!("{other:?}"),
        };
        assert_eq!(
            locked(tile(true)),
            (true, false),
            "no roll: `locked` stays 0"
        );
        assert_eq!(locked(tile(false)), (false, false));
    }

    #[test]
    fn a_window_with_no_offsets_still_sends_all_four_sprite_ids() {
        let class = ObjectClass::Window(WindowTile {
            north: true,
            perma_locked: false,
            closed_sprite: 40,
            open_sprite: Some(40),
            smashed_sprite: Some(40),
            glass_removed_sprite: Some(40),
        });
        let ObjectBody::Window(body) = object_body(Some(&class)) else {
            panic!("a window");
        };
        // A present id is how the client learns the window has that state.
        assert_eq!(
            [
                body.open_sprite,
                body.closed_sprite,
                body.smashed_sprite,
                body.glass_removed_sprite
            ],
            [Some(40); 4]
        );
        let mut bytes = Vec::new();
        ObjectBody::Window(body).write_body(&mut bytes);
        assert_eq!(bytes.len(), nec_proto::map_object::WindowBody::FULL_LEN);
    }

    #[test]
    fn a_stored_window_state_replaces_the_fresh_body_and_nothing_else_does() {
        let fresh = || {
            object_body(Some(&ObjectClass::Window(WindowTile {
                north: true,
                perma_locked: false,
                closed_sprite: 10,
                open_sprite: Some(12),
                smashed_sprite: Some(14),
                glass_removed_sprite: Some(16),
            })))
        };
        let hash = nec_proto::inventory::java_string_hash(crate::object_state::WINDOW);
        let mut stored = hash.to_be_bytes().to_vec();
        stored.extend_from_slice(&[1, 0, 0, 0, 0, 0, 0, 0, 20]);
        let ObjectBody::Window(open) = with_stored_state(fresh(), &stored) else {
            panic!("a window");
        };
        assert!(open.open && !open.destroyed);
        assert_eq!(
            (open.health, open.max_health),
            (20, 50),
            "health is stored, the maximum is not"
        );
        // The sprites are the tile's: the client picks one from the state.
        assert_eq!(open.open_sprite, Some(12));
        // A door record, the wrong length or a plain object leave the body alone.
        let mut door = nec_proto::inventory::java_string_hash("Door")
            .to_be_bytes()
            .to_vec();
        door.extend_from_slice(&[1, 0, 0, 0, 0, 0, 0, 0, 20]);
        assert_eq!(with_stored_state(fresh(), &door), fresh());
        assert_eq!(with_stored_state(fresh(), &stored[..8]), fresh());
        assert_eq!(
            with_stored_state(ObjectBody::Plain, &stored),
            ObjectBody::Plain
        );
    }

    #[test]
    fn a_window_blocks_until_it_is_open_or_destroyed_and_keeps_the_resolved_sprites() {
        let class = ObjectClass::Window(WindowTile {
            north: false,
            perma_locked: false,
            closed_sprite: 300,
            open_sprite: Some(302),
            smashed_sprite: None,
            glass_removed_sprite: Some(311),
        });
        let ObjectBody::Window(body) = object_body(Some(&class)) else {
            panic!("a window");
        };
        // A map window has the class default health of 50 (not the old stand-in 75).
        assert_eq!((body.health, body.max_health), (50, 50));
        assert_eq!(WINDOW_HEALTH, 50);
        // `isBlocked = !destroyed && !open`: neither is set, so it blocks.
        assert!(!body.open && !body.destroyed && !body.north);
        assert_eq!(
            (body.open_sprite, body.closed_sprite),
            (Some(302), Some(300))
        );
        assert_eq!(
            (body.smashed_sprite, body.glass_removed_sprite),
            (None, Some(311))
        );
    }
}
