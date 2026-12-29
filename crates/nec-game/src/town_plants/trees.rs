//! NatureTrees on previously bare ground. Cache only the deterministic
//! coordinate rolls. The live floor and the world clock are checked on every read.
use super::{flowers, TownPlants};
use crate::erosion::{grass_fields, soil, square_roll};
use crate::map_objects::{resolved_tree, SPECIES, TREE_SOIL};
use nec_proto::map_object::ObjectBody;
use nec_world::{ChunkSquare, TileTable, WorldMap};
use std::collections::HashMap;
use std::sync::{Arc, RwLock};

#[derive(Clone, Copy)]
struct Sapling {
    species: usize,
    start: u16,
    max: u8,
}

impl Sapling {
    fn at(x: i32, y: i32, soil: u8) -> Option<Self> {
        let v = grass_fields(x, y).2;
        if !flowers::tree_wins(v, square_roll(x, y, 101)) {
            return None;
        }
        let choices = TREE_SOIL.get(soil as usize)?;
        Some(Self {
            species: usize::from(choices[square_roll(x, y, choices.len() as u32) as usize] - 1),
            start: 130 - u16::from(v),
            max: 1 + (v - 50) / 17,
        })
    }

    fn stage(self, tick: i32) -> Option<u8> {
        if tick < i32::from(self.start) {
            return None;
        }
        let elapsed = tick - i32::from(self.start);
        Some((elapsed / (60 / i32::from(self.max + 1))).min(i32::from(self.max)) as u8)
    }
}

impl TownPlants {
    pub fn install_tree_growth(&self, map: &WorldMap) -> std::io::Result<()> {
        let floors = self.floors.clone();
        let bases = SPECIES.map(|key| map.tiles().sprite_id(&format!("e_{key}_1_0")));
        let cache = RwLock::new(HashMap::new());
        map.install_growth(Box::new(move |wx, wy, tick, chunk| {
            if tick < 31 {
                return;
            }
            let key = (wx, wy);
            let cached = cache
                .read()
                .unwrap_or_else(|e| e.into_inner())
                .get(&key)
                .cloned();
            let candidates = cached.unwrap_or_else(|| {
                let soil = soil(wx, wy).2;
                let rows = Arc::new(std::array::from_fn::<_, 64, _>(|i| {
                    Sapling::at(wx * 8 + i as i32 % 8, wy * 8 + i as i32 / 8, soil)
                }));
                let mut cache = cache.write().unwrap_or_else(|e| e.into_inner());
                if cache.len() >= 4096 {
                    cache.clear();
                }
                cache.insert(key, rows.clone());
                rows
            });
            for sq in &mut chunk.squares {
                if !flowers::bare_floor(sq) || !floors.contains_key(&sq.sprites[0]) {
                    continue;
                }
                let Some(tree) = candidates[usize::from(sq.y) * 8 + usize::from(sq.x)] else {
                    continue;
                };
                let (Some(stage), Some(base)) = (tree.stage(tick), bases[tree.species]) else {
                    continue;
                };
                sq.sprites.push(base + i32::from(stage));
                sq.generated_nature = 1;
                sq.forest_replacement = false;
            }
        }))
    }

    pub fn grown_tree_body(
        &self,
        tiles: &TileTable,
        sq: &ChunkSquare,
        (x, y): (i32, i32),
        soil: u8,
        season: u8,
        tick: i32,
    ) -> Option<(i32, ObjectBody)> {
        if !sq.has_grown_tree() {
            return None;
        }
        let tree = Sapling::at(x, y, soil)?;
        let stage = tree.stage(tick)?;
        let base = tiles.sprite_id(&format!("e_{}_1_0", SPECIES[tree.species]))?;
        let (sprite, mut body) = resolved_tree(
            tiles,
            base,
            tree.species,
            (x, y),
            soil,
            season,
            stage,
            tree.max,
        )?;
        if let ObjectBody::SeasonalTree(record) = &mut body {
            record.spawn_time = tree.start;
        }
        Some((sprite, body))
    }
}

#[test]
fn planted_by_erosion_tracks_world_clock_without_mutating_authored_ground() {
    let media = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
    let map = WorldMap::open(&media, "Muldraugh, KY").unwrap();
    let plants =
        TownPlants::load(&media, "Muldraugh, KY", map.tiles(), "evhTnMzYvFoUKCDl").unwrap();
    plants.install_forest(&media, &map).unwrap();
    plants.install_tree_growth(&map).unwrap();
    for (x, y, early, late) in [
        (
            10742,
            9403,
            Some("e_americanholly_1_0"),
            "e_americanholly_1_2",
        ),
        (10762, 9401, Some("e_redmaple_1_1"), "e_redmaple_1_3"),
        (10767, 9391, None, "e_americanholly_1_1"),
    ] {
        let soil = soil(x / 8, y / 8).2;
        let tree = Sapling::at(x, y, soil).unwrap();
        let start = i32::from(tree.start);
        for (tick, name) in [(0, None), (62, early), (162, Some(late)), (start - 1, None)] {
            map.set_growth_tick(tick);
            let sq = map.square(x, y, 0).unwrap();
            assert_eq!(
                sq.sprites.get(1).copied(),
                name.map(|n| map.tiles().sprite_id(n).unwrap())
            );
            if let Some(name) = name {
                let (sprite, ObjectBody::SeasonalTree(record)) = plants
                    .grown_tree_body(map.tiles(), &sq, (x, y), soil, 2, tick)
                    .unwrap()
                else {
                    panic!("missing tree body")
                };
                assert_eq!(sprite, map.tiles().sprite_id(name).unwrap());
                assert_eq!(record.spawn_time, tree.start);
                assert_eq!(record.max_stage, tree.max);
                assert_eq!(record.stage, tree.stage(tick).unwrap());
                assert_eq!(sq.live_object_index(sq.legacy_object_index(1)), Some(1));
            }
        }
        map.set_growth_tick(start);
        assert_eq!(map.square(x, y, 0).unwrap().sprites.len(), 2);
        map.record_removed_object(nec_world::RemovedMapObject {
            square: (x, y, 0),
            authored_index: map.square(x, y, 0).unwrap().legacy_object_index(1),
            sprite: map.tiles().sprite_id(late).unwrap(),
        });
        map.set_growth_tick(200);
        assert_eq!(map.square(x, y, 0).unwrap().sprites.len(), 1);
    }
}
