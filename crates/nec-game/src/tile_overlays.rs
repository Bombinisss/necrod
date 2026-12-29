//! TileZed decoration rules applied after the authored objects are loaded.
use crate::lua_table::{table_after, Value};
use nec_world::{ChunkSquare, TileTable};
use std::{collections::HashMap, fs, io, path::Path};

mod containers;
pub use containers::ContainerOverlays;

/// MORandomPottedPlant replaces only the registered source tile.
pub fn load_potted_plants(
    media: &Path,
    map: &mut nec_world::WorldMap,
    seed: u64,
) -> io::Result<()> {
    let path = media.join("lua/server/Map/MapObjects/MORandomPottedPlant.lua");
    if !path.try_exists()? {
        return Ok(());
    }
    let (source, choices) = potted_plant_choices(media, map.tiles())?;
    map.set_potted_plants(seed, source, choices);
    Ok(())
}

pub fn potted_plant_choices(media: &Path, tiles: &TileTable) -> io::Result<(i32, Vec<i32>)> {
    let path = media.join("lua/server/Map/MapObjects/MORandomPottedPlant.lua");
    let script = fs::read_to_string(path)?;
    let source = script
        .split_once("MapObjects.OnNewWithSprite(")
        .and_then(|(_, args)| args.split('"').nth(1))
        .and_then(|name| tiles.sprite_id(name))
        .ok_or_else(|| io::Error::other("missing plant callback sprite"))?;
    let list = table_after(&script, "local RANDOM_SPRITES =")
        .ok_or_else(|| io::Error::other("missing plant choices"))?;
    let choices: Vec<_> = list.array.iter().filter_map(|entry| match entry {
        Value::Str(name) => tiles.sprite_id(name),
        _ => None,
    }).collect();
    if choices.is_empty() || choices.len() != list.array.len() {
        return Err(io::Error::other("invalid plant sprite list"));
    }
    Ok((source, choices))
}

#[derive(Clone)]
struct Rule {
    chance: usize,
    ground_only: bool,
    tabletop: bool,
    choices: Vec<Option<i32>>,
}

#[derive(Default, Clone)]
pub struct TileOverlays(HashMap<i32, Rule>);

impl TileOverlays {
    pub const SOURCES: &[&str] = &[
        "ApplianceOverlays",
        "CounterOverlays",
        "FixturesOverlays",
        "FloorStreetOverlays",
        "FloorTileOverlays",
        "FloorWoodOverlays",
        "FurnitureOfficeOverlays",
        "SeatingOverlays",
        "StorageOverlays",
        "TileOverlays",
        "TileOverlaysSmooth",
        "WallsBrickOverlays",
    ];

    pub fn load(media: &Path, tiles: &TileTable) -> io::Result<Self> {
        let mut rules = HashMap::new();
        let dir = media.join("lua/server/Items");
        for &stem in Self::SOURCES {
            let path = dir.join(format!("{stem}.lua"));
            if !path.try_exists()? {
                continue;
            }
            // In 42.22.2 each assignment has one room-independent rule.
            for line in fs::read_to_string(path)?.lines() {
                let Some((name, rhs)) = line
                    .strip_prefix("overlayMap[\"")
                    .and_then(|s| s.split_once("\"]"))
                else {
                    continue;
                };
                let Some(id) = tiles.sprite_id(name) else {
                    continue;
                };
                let Some(table) = table_after(rhs, "=") else {
                    continue;
                };
                let [Value::Table(entry)] = table.array.as_slice() else {
                    continue;
                };
                let Some(values) = entry.table("tiles") else {
                    continue;
                };
                let usage = entry.string("usage").unwrap_or("");
                let choices: Vec<_> = values
                    .array
                    .iter()
                    .map(|value| match value {
                        Value::Str(name) => tiles.sprite_id(name),
                        _ => None,
                    })
                    .collect();
                if !choices.is_empty() {
                    rules.insert(
                        id,
                        Rule {
                            chance: entry.number("chance").unwrap_or(1.0) as usize,
                            ground_only: usage == "z=0",
                            tabletop: usage == "tabletop",
                            choices,
                        },
                    );
                }
            }
        }
        Ok(Self(rules))
    }

    pub fn for_square(
        &self,
        tiles: &TileTable,
        sq: &ChunkSquare,
        x: i32,
        y: i32,
    ) -> Vec<(usize, i32)> {
        sq.sprites
            .iter()
            .enumerate()
            .filter_map(|(index, id)| {
                let rule = self.0.get(id)?;
                if (rule.ground_only && sq.z != 0)
                    || (rule.tabletop && tiles.covered_table(&sq.sprites, index))
                {
                    return None;
                }
                let (roll, choice) = location_rolls(x, y, sq.z);
                if bounded(roll, rule.chance) != 0 {
                    return None;
                }
                rule.choices[bounded(choice, rule.choices.len())].map(|sprite| (index, sprite))
            })
            .collect()
    }
}

fn bounded(value: u32, bound: usize) -> usize {
    ((u64::from(value >> 1) * bound as u64) >> 31) as usize
}

// LocationRNG seeds xoroshiro128+ with SplitMix64 for each square.
fn location_rolls(x: i32, y: i32, z: i32) -> (u32, u32) {
    let mut seed = (u64::from(z.unsigned_abs()) << 16)
        | (u64::from(y.unsigned_abs()) << 32)
        | u64::from(x.unsigned_abs());
    let mut split = || {
        seed = seed.wrapping_add(0x9e3779b97f4a7c15);
        let n = (seed ^ (seed >> 30)).wrapping_mul(0xbf58476d1ce4e5b9);
        let n = (n ^ (n >> 27)).wrapping_mul(0x94d049bb133111eb);
        n ^ (n >> 31)
    };
    let (a, b) = (split(), split());
    let c = a ^ b;
    let next = a.rotate_left(55) ^ c ^ (c << 14);
    (
        a.wrapping_add(b) as u32,
        next.wrapping_add(c.rotate_left(36)) as u32,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn potted_plant_choices_survive_reload_and_honor_both_removal_ids() {
        let media = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
        let mut map = nec_world::WorldMap::open(&media, "Muldraugh, KY").unwrap();
        let at = (10616, 10271, 0);
        let source = map.tiles().sprite_id("vegetation_indoor_01_7").unwrap();
        let choices: Vec<_> = (7..=12)
            .map(|i| {
                map.tiles()
                    .sprite_id(&format!("vegetation_indoor_01_{i}"))
                    .unwrap()
            })
            .collect();
        let mut seen = std::collections::HashSet::new();
        for seed in 0..128 {
            load_potted_plants(&media, &mut map, seed).unwrap();
            let square = map.square(at.0, at.1, at.2).unwrap();
            let sprite = square.sprites[1];
            assert!(choices.contains(&sprite));
            assert_eq!(map.square(at.0, at.1, at.2).unwrap().sprites[1], sprite);
            seen.insert(sprite);
        }
        assert_eq!(seen.len(), 6);
        for (x, old) in [(10616, true), (10617, false)] {
            let square = map.square(x, at.1, 0).unwrap();
            map.record_removed_object(nec_world::RemovedMapObject {
                square: (x, at.1, 0),
                authored_index: square.legacy_object_index(1),
                sprite: if old { source } else { square.sprites[1] },
            });
            assert_eq!(map.square(x, at.1, 0).unwrap().sprites.len(), 1);
        }
    }

    #[test]
    fn stock_rosewood_overlays_use_coordinates_and_keep_static_attachments() {
        let media = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
        let map = nec_world::WorldMap::open(&media, "Muldraugh, KY").unwrap();
        let tiles = map.tiles();
        let data = TileOverlays::load(&media, tiles).unwrap();
        assert_eq!(data.0.len(), 506);
        for (x, y, index, name) in [
            (10616, 10240, 0, "floors_overlay_street_01_61"),
            (10624, 10244, 0, "floors_overlay_street_01_41"),
            (10637, 10270, 1, "seating_01_25"),
            (10658, 10247, 2, "appliances_01_26"),
        ] {
            let sq = map.square(x, y, 0).unwrap();
            let actual = data.for_square(tiles, &sq, x, y);
            assert!(
                actual.contains(&(index, tiles.sprite_id(name).unwrap())),
                "{name}: {actual:?}"
            );
        }
    }
}
