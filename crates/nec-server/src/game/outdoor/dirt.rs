//! IsoGridSquare.dirtStamp for outdoor stories. The center replaces the floor
//! sprite. Cardinal neighbors keep their floor and gain attached transitions.
use super::*;
use nec_world::WorldMap;

const PREFIX: &str = "map:story-dirt:";

#[derive(Serialize, Deserialize)]
pub(super) struct Stamp {
    at: At,
    floor: Option<i32>,
    edges: Vec<i32>,
}

fn key((x, y, z): At) -> String {
    format!("{PREFIX}{x}:{y}:{z}")
}

impl Stamp {
    pub(super) fn install(self, world: &WorldMap) {
        if let Some(sprite) = self.floor {
            world.set_built_floor(self.at, sprite);
        } else {
            world.set_dirt_edges(self.at, self.edges);
        }
    }
}

impl Game {
    pub(in crate::game) fn load_story_dirt(&self) -> std::io::Result<()> {
        if let Some(world) = &self.map {
            for (_, bytes) in self.inventory.store().meta_entries(PREFIX)? {
                serde_json::from_slice::<Stamp>(&bytes)?.install(world);
            }
        }
        Ok(())
    }
}

fn accepts(world: &WorldMap, (x, y, z): At) -> bool {
    let Some(sq) = world.square(x, y, z) else {
        return false;
    };
    let tiles = world.tiles();
    let Some(id) = sq.sprites.into_iter().find(|&id| tiles.is_floor(id)) else {
        return false;
    };
    !matches!(
        tiles.sheet_of(id),
        Some(("blends_natural_01", 0 | 5..=7 | 64 | 69..=71 | 80 | 85..=87))
    )
}

impl Outdoor {
    // Clearing must precede the next extra-free draw, even outside the area
    // initially cleared by the scene. Installation waits for the save commit.
    pub(in crate::game) fn stamp_dirt(&mut self, game: &Game, at @ (x, y, z): At) {
        let Some(world) = &game.map else { return };
        if self.dirt.contains(&at) || !accepts(world, at) {
            return;
        }
        self.dirt.push(at);
        for near in [(x, y - 1, z), (x, y + 1, z), (x - 1, y, z), (x + 1, y, z)] {
            if !self.dirt.contains(&near) && accepts(world, near) {
                self.clean_squares.insert(near);
            }
        }
    }

    pub(super) fn stage_dirt(
        &self,
        game: &Game,
        world: &WorldMap,
        writes: &mut Vec<StoreWrite>,
    ) -> Result<Vec<Stamp>, &'static str> {
        let mut stamps = BTreeMap::<At, Stamp>::new();
        let tile = |i| {
            world
                .tiles()
                .sprite_id(&format!("blends_natural_01_{i}"))
                .ok_or("missing dirt tile")
        };
        for &at @ (x, y, z) in &self.dirt {
            if stamps.get(&at).is_some_and(|s| s.floor.is_some()) || !accepts(world, at) {
                continue;
            }
            let mut rng = Rng::new(game.zombie_seed ^ ((x as u64) << 32) ^ y as u64);
            let sprite = tile(if rng.below(4) == 0 {
                64
            } else {
                69 + rng.below(3)
            })?;
            stamps.insert(
                at,
                Stamp {
                    at,
                    floor: Some(sprite),
                    edges: vec![],
                },
            );
            for (dx, dy, base) in [(0, -1, 75), (0, 1, 72), (1, 0, 73), (-1, 0, 74)] {
                let near = (x + dx, y + dy, z);
                if !accepts(world, near) {
                    continue;
                }
                let row = match stamps.entry(near) {
                    std::collections::btree_map::Entry::Occupied(e) => e.into_mut(),
                    std::collections::btree_map::Entry::Vacant(e) => {
                        let saved = game
                            .inventory
                            .store()
                            .try_meta(&key(near))
                            .map_err(|_| "reading dirt edge")?;
                        e.insert(match saved {
                            Some(bytes) => {
                                serde_json::from_slice(&bytes).map_err(|_| "invalid dirt edge")?
                            }
                            None => Stamp {
                                at: near,
                                floor: None,
                                edges: vec![],
                            },
                        })
                    }
                };
                if row.floor.is_none() {
                    row.edges
                        .push(tile(if rng.below(4) == 0 { base } else { base + 4 })?);
                }
            }
        }
        for row in stamps.values() {
            writes.push(StoreWrite::put(
                Key::Meta(key(row.at)),
                serde_json::to_vec(row).map_err(|_| "encoding story dirt")?,
            ));
        }
        Ok(stamps.into_values().collect())
    }
}

#[test]
fn dirt_centers_and_edges_commit_with_the_scene() {
    let media = nec_game::find_media_dir().unwrap();
    let data = nec_game::GameData::load(&media, "Muldraugh, KY").unwrap();
    let (store, fail) =
        nec_game::fixtures::store_with_failure_injection(Box::new(nec_persist::MemoryStore::new()));
    let mut game = Game::new(data.inventory(store, 42));
    game.set_world(data.world.clone());
    game.load_topology(Some(&media)).unwrap();
    let scene = |game: &Game| {
        let mut scene = Outdoor::default();
        for at in [(3554, 6703, 0), (3555, 6703, 0), (3554, 6703, 0)] {
            scene.stamp_dirt(game, at);
        }
        assert_eq!(scene.dirt.len(), 2);
        assert!(scene.clean_squares.contains(&(3554, 6702, 0)));
        scene
    };
    let floor = |x, y| {
        let sq = data.world.square(x, y, 0).unwrap();
        let tile = sq
            .sprites
            .iter()
            .find(|&&id| data.world.tiles().is_floor(id))
            .unwrap();
        (*tile, sq.floor_overlays)
    };
    let old = floor(3554, 6703);
    let north = floor(3554, 6702);
    let marker = "story:zone:test:dirt";
    fail();
    assert!(scene(&game).publish(&mut game, marker, vec![]).is_err());
    assert_eq!(floor(3554, 6703), old);
    assert!(game
        .inventory
        .store()
        .meta_entries(PREFIX)
        .unwrap()
        .is_empty());
    scene(&game).publish(&mut game, marker, vec![]).unwrap();
    for x in [3554, 3555] {
        let (sprite, layers) = floor(x, 6703);
        assert!(matches!(
            data.world.tiles().sheet_of(sprite),
            Some(("blends_natural_01", 64 | 69..=71))
        ));
        assert!(layers.is_none());
    }
    let edge = floor(3554, 6702);
    assert_eq!(edge.0, north.0);
    let last = *edge.1.as_ref().unwrap().1.last().unwrap();
    assert!(matches!(
        data.world.tiles().sheet_of(last),
        Some(("blends_natural_01", 75 | 79))
    ));
    game.load_story_dirt().unwrap();
    assert_eq!(floor(3554, 6702), edge);
}
