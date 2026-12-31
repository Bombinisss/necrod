//! Road and zone scenes share a single publication boundary for scenery,
//! floor items and population. Each later body/animal advances the saved queue
//! in the same store write as its own record.
use super::Game;
mod dirt;
use nec_game::{inventory::ItemEdit, loot::Rng};
use nec_persist::{Key, StoreWrite};
use nec_proto::{inventory::ContainerId, zombie::ZombiePacket};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap, HashSet};
type At = (i32, i32, i32);
#[derive(Clone, Copy, Serialize, Deserialize)]
pub(super) struct RoadPose {
    pub offset: [f32; 2],
    pub angle: f32,
    pub crawler_chance: u8,
}

// Retain the original key appearance even if the car is repainted or
// removed before the saved crash-victim queue finishes.
#[derive(Serialize, Deserialize, PartialEq)]
pub(super) struct CrashKeyStyle {
    pub name: String,
    pub tint: [u8; 3],
}

#[derive(Serialize, Deserialize)]
pub(super) enum Resident {
    Body {
        at: At,
        seed: u64,
        burnt: bool,
        marks: u8,
        #[serde(default)]
        pose: Option<RoadPose>,
    },
    CrashVictim {
        at: At,
        #[serde(default)]
        offset: [f32; 2],
        seed: u64,
        outfit: Option<i32>,
        key: Option<i32>,
        #[serde(default)]
        style: Option<CrashKeyStyle>,
    },
    CampBody {
        at: At,
        seed: u64,
        marks: u8,
        outfit: Option<i32>,
        #[serde(default)]
        worn: bool,
    },
    RoadTrail {
        origin: [f32; 2],
        direction: f32,
        seed: u64,
        count: u8,
    },
    Splats {
        at: At,
        seed: u64,
        count: u8,
        #[serde(default)]
        cleaned: Vec<At>,
    },
    TrailerAnimal {
        animal: Box<super::animals::Record>,
        trailer: i32,
        seed: u64,
    },
    Animal {
        at: At,
        seed: u64,
        kind: String,
        breed: String,
        dead: bool,
        trailer: Option<i32>,
        #[serde(default)]
        tied: Option<(i32, i32)>,
    },
    Devoured {
        at: At,
        seed: u64,
    },
}
#[derive(Default)]
pub(super) struct Outdoor {
    // All XY-only drops in a zone story share the selected square's floor.
    pub level: i8,
    pub packets: Vec<ZombiePacket>,
    pub carrier_keys: std::collections::BTreeMap<i16, Vec<nec_proto::item::ItemRecord>>,
    pub lead_crew: usize,
    ids: HashSet<i16>,
    cursor: Option<i16>,
    pub residents: Vec<Resident>,
    pub stains: Vec<(At, u64, u8, usize)>,
    pub tiles: Vec<(At, i32)>,
    // Reserved during the layout pass, published only after a vehicle succeeds.
    pub car_props: Vec<(At, i32)>,
    pub edits: Vec<ItemEdit>,
    // Fill after scene-specific contents, before publishing any scene cars.
    pub(super) bag_fills: HashMap<i32, nec_game::inventory::SceneBag>,
    pub clean_squares: HashSet<At>,
    pub dirt: Vec<At>,
    pub clearing: Option<(At, [i32; 2])>,
    offsets: HashMap<i32, (f32, f32, f32)>,
}
pub(super) fn at([x, y]: [f32; 2]) -> At {
    (x.floor() as i32, y.floor() as i32, 0)
}
fn marker(key: &str, rest: &[Resident]) -> StoreWrite {
    StoreWrite::put(
        Key::Meta(key.to_owned()),
        serde_json::to_vec(rest).expect("integer scene records"),
    )
}
pub(super) fn cleared_vegetation(tiles: &nec_world::TileTable, id: i32) -> bool {
    // NaturePlants and NatureBush convert these to d_plants_1 and f_bushes_1
    // before cleanAreaForStory checks the sprite name on the stock server.
    !tiles.is_authored_groundcover(id)
        && !tiles.is_floor(id)
        && (tiles
            .sheet_of(id)
            .is_some_and(|(s, _)| s.contains("vegetation"))
            || matches!(tiles.class_of(id), Some(nec_world::ObjectClass::Tree(_))))
}
impl Outdoor {
    // cleanSquareForStory removes non-floor sprites even when erosion has
    // replaced the authored vegetation with a plant or bush sprite.
    pub fn clears_sprite(&self, tiles: &nec_world::TileTable, at: At, id: i32) -> bool {
        if self.clean_squares.contains(&at) {
            !tiles.is_floor(id) && tiles.sheet_of(id).is_some()
        } else {
            cleared_vegetation(tiles, id)
        }
    }
    pub fn actor(
        &mut self,
        game: &Game,
        (x, y, z): At,
        outfit: &str,
        female: u32,
        rng: &mut Rng,
    ) -> Result<i16, &'static str> {
        let id = game
            .allocate_population_id(
                self.cursor.get_or_insert(game.next_zombie_id),
                &mut self.ids,
            )
            .ok_or("story population full")?;
        let mut p = game
            .live_population
            .zombie_at(&game.sandbox, id, (x, y), None, rng);
        p.x = x as f32 + (2 + rng.below(6)) as f32 / 10.;
        p.y = y as f32 + (2 + rng.below(6)) as f32 / 10.;
        p.z = (z != 0).then_some(z as i8);
        p.dir_angle_rads = rng.below(8) as f32 * std::f32::consts::FRAC_PI_4;
        if !outfit.is_empty() {
            let sex = rng.below(100) < female;
            if let Some(value) = game.live_population.table.id(
                outfit,
                sex,
                nec_game::outfit_table::pick_variant(rng),
            ) {
                p.outfit_id = value;
            }
        }
        self.packets.push(p);
        Ok(id)
    }
    pub fn stain(&mut self, at: At, seed: u64, count: u8) {
        self.stains.push((at, seed, count, self.tiles.len()));
    }
    pub fn prop(&mut self, game: &Game, site: At, name: &str) {
        if let Some(id) = game.map.as_ref().and_then(|w| w.tiles().sprite_id(name)) {
            self.tiles.push((site, id));
        }
    }
    pub fn item(&mut self, game: &mut Game, pos: [f32; 2], name: &str) {
        self.place_item(game, pos, name, true);
    }
    pub fn place_item(&mut self, game: &mut Game, [x, y]: [f32; 2], name: &str, fill: bool) {
        if !game.inventory.story_item_allowed(&game.sandbox, name) {
            return;
        }
        let id = game.inventory.allocate_container_id();
        let Some(mut item) = super::story_clutter::story_item(&game.inventory, name, id, false)
        else {
            return;
        };
        if name.starts_with("Base.OldTire") {
            item.set_condition(0);
        }
        if fill && item.bag().is_some() {
            self.bag_fills.insert(id, nec_game::inventory::SceneBag::Ground([x, y, f32::from(self.level)]));
        }
        self.floor_record([x, y], item);
    }
    pub(super) fn storage_record(&mut self, container: ContainerId, item: nec_proto::item::ItemRecord) {
        // The story batch requires an entry for every insertion. Storage has no world offset.
        self.offsets.insert(item.id(), (0., 0., 0.));
        self.edits.push(ItemEdit { container, remove: None, insert: Some(item) });
    }
    pub(super) fn floor_record(&mut self, [x, y]: [f32; 2], item: nec_proto::item::ItemRecord) {
        self.offsets.insert(item.id(), (x.fract(), y.fract(), 0.));
        self.edits.push(ItemEdit {
            container: ContainerId::Floor {
                x: x.floor() as i32,
                y: y.floor() as i32,
                z: self.level,
                squares: vec![],
            },
            remove: None,
            insert: Some(item),
        });
    }
    // A parking stall has no story marker or new actors. Its vehicle record,
    // cargo, and any key outside the vehicle share one ordered commit.
    pub(super) fn commit_vehicle(mut self, game: &mut Game, mut writes: Vec<StoreWrite>) -> Result<(), &'static str> {
        for (&id, gifts) in &self.carrier_keys {
            let packet = game.zombies.packet(id).ok_or("missing vehicle key carrier")?;
            let mut keys = game.story_keys.get(&id).cloned().unwrap_or_default();
            keys.extend_from_slice(gifts);
            writes.push(game.ordinary_record_with_story_keys(packet, &keys)?);
        }
        let claims = game.stage_scene_bags(&mut self.edits, &self.bag_fills, &mut writes)?;
        game.inventory.commit_story_batch(&self.edits, writes, &self.offsets)
            .map_err(|_| "vehicle and key commit failed")?;
        for id in claims {
            game.publish_vehicle_key_claim(id);
        }
        for (id, keys) in self.carrier_keys {
            game.story_keys.entry(id).or_default().extend(keys);
        }
        game.publish_story_edits(&self.edits, &self.offsets);
        Ok(())
    }

    pub fn publish(
        mut self,
        game: &mut Game,
        key: &str,
        mut writes: Vec<StoreWrite>,
    ) -> Result<Vec<Resident>, &'static str> {
        let world = game.map.clone().ok_or("missing scene world")?;
        let dirt = self.stage_dirt(game, &world, &mut writes)?;
        let mut rows = BTreeMap::new();
        // Stock clears vegetation throughout the selected area and at each
        // individual prop. Keep the removals in the scene's atomic save.
        let mut clear = std::collections::BTreeSet::new();
        if let Some(((x, y, z), [w, h])) = self.clearing {
            for i in x - w / 2 - 1..x + w / 2 + 1 {
                for j in y - h / 2 - 1..y + h / 2 + 1 {
                    clear.insert((i, j, z));
                }
            }
        }
        clear.extend(self.clean_squares.iter().copied());
        let zone = key.starts_with("story:zone:");
        if zone {
            clear.extend(self.tiles.iter().map(|t| t.0));
        }
        let mut removals = Vec::new();
        let mut cleared = BTreeMap::new();
        let tiles = world.tiles();
        for at @ (x, y, z) in clear {
            if !game.object_rows(at).is_empty() {
                continue;
            }
            let Some(sq) = world.square(x, y, z) else {
                continue;
            };
            let mut retained = sq.sprites.clone();
            for (i, &id) in sq.sprites.iter().enumerate().rev() {
                if !self.clears_sprite(tiles, at, id) {
                    continue;
                }
                let index = i16::try_from(i).map_err(|_| "scene index overflow")?;
                let r = game
                    .stage_authored_removal(at, index, sq.legacy_object_index(i), id, &sq.sprites)
                    .map_err(|_| "scene clearing failed")?;
                writes.extend(r.writes);
                removals.push((at, index, r.object, r.laundry));
                retained.remove(i);
            }
            if retained.len() != sq.sprites.len() {
                cleared.insert(at, retained);
            }
        }
        // A later addTileObject calls cleanSquareForStory, which removes floor
        // blood within one square in the same chunk. Earlier tiles do not erase
        // marks added afterwards, even when both operations share one save.
        for (at, seed, count, start) in self.stains {
            let cleaned = self.tiles[start..]
                .iter()
                .map(|t| t.0)
                .filter(|pos| {
                    pos.0.div_euclid(8) == at.0.div_euclid(8)
                        && pos.1.div_euclid(8) == at.1.div_euclid(8)
                })
                .collect();
            self.residents.push(Resident::Splats {
                at,
                seed,
                count,
                cleaned,
            });
        }
        let placed = game.stage_scene_tiles(&world, self.tiles, &mut rows, 0, &cleared);
        writes.push(marker(key, &self.residents));
        // Existing carriers need an updated durable record in this same transaction.
        // New actors are serialized by commit_population_with below.
        for (&id, gifts) in &self.carrier_keys {
            if let Some(packet) = game.zombies.packet(id) {
                let mut keys = game.story_keys.get(&id).cloned().unwrap_or_default();
                keys.extend_from_slice(gifts);
                writes.push(game.ordinary_record_with_story_keys(packet, &keys)?);
            } else if !self.packets.iter().any(|p| p.id == id) {
                return Err("missing story carrier");
            }
        }
        let claims = game.stage_scene_bags(&mut self.edits, &self.bag_fills, &mut writes)?;
        for p in &self.packets {
            if let Some(keys) = self.carrier_keys.remove(&p.id) {
                game.story_keys.entry(p.id).or_default().extend(keys);
            }
        }
        game.commit_population_with(self.packets, writes, |game, writes| {
            let save = |inv: &mut nec_game::inventory::Inventory, records| {
                inv.commit_story_batch(&self.edits, records, &self.offsets)
            };
            if rows.is_empty() {
                save(&mut game.inventory, writes).map_err(|_| "outdoor story storage failed")
            } else {
                game.commit_topology_records(
                    rows.into_iter().collect(),
                    &[],
                    writes,
                    None,
                    |inv, records, _| save(inv, records),
                )
            }
        })?;
        for id in claims {
            game.publish_vehicle_key_claim(id);
        }
        for stamp in dirt { stamp.install(&world); }
        for (id, keys) in self.carrier_keys {
            game.story_keys.entry(id).or_default().extend(keys);
        }
        if let Some(cursor) = self.cursor {
            game.next_zombie_id = cursor;
        }
        for (at, index, object, laundry) in removals {
            game.finish_authored_removal(object, laundry);
            game.announce_streamed_floor_item(
                at,
                nec_proto::PacketType::RemoveItemFromSquare,
                nec_proto::inventory::encode_remove_item_from_square(at.0, at.1, at.2 as i8, index),
            );
        }
        game.publish_litter(placed);
        game.publish_story_edits(&self.edits, &self.offsets);
        Ok(self.residents)
    }
}
// RandomizedWorldBase.addTrailOfBlood creates moving particles. Resolve the
// lasting marks on a flat road at the dedicated server's 10 Hz update rate.
// Store the seed with the pending scene so retries use the same positions.
fn road_trail(origin: [f32; 2], direction: f32, count: u8, seed: u64)
    -> impl Iterator<Item = ([f32; 3], u8, Option<i16>)>
{
    let mut rng = Rng::new(seed);
    let mut marks = Vec::new();
    let (sin, cos) = direction.sin_cos();
    for _ in 0..count {
        let speed = rng.below(25000) as f32 / 10000. - 0.5;
        let mut vx = cos * speed + rng.below(4000) as f32 / 10000. - 0.2;
        let mut vy = sin * speed + rng.below(4000) as f32 / 10000. - 0.2;
        let [mut x, mut y] = origin;
        let (mut z, mut vz) = (0.2_f32, 0_f32);
        // IsoZombieGiblets.update samples before the physics step. The first
        // landing bounces, then subsequent steps settle on the floor.
        while z > 0. || vz > 0.015 {
            if z > 0. && rng.below(4) == 0 {
                marks.push(([x, y, 0.], rng.below(8) as u8, None));
            }
            let decay = 0.9_f32.powi(3);
            x += vx * (1. - decay) * 2.7;
            y += vy * (1. - decay) * 2.7;
            vx *= decay;
            vy *= decay;
            vz = (vz - 0.015).max(-0.05);
            z += vz * 1.2;
            if z < 0. {
                z = 0.;
                vz *= -0.5;
            }
        }
    }
    marks.into_iter()
}

#[test]
fn road_story_trails_replay_and_follow_the_scene_axis() {
    let origin = [32., 48.];
    let mut skipped = false;
    let mut present = false;
    for seed in 0..128 {
        let single = road_trail(origin, 0., 1, seed).count();
        skipped |= single == 0;
        present |= single > 0;
        let sample = |angle| road_trail(origin, angle, 15, seed).collect::<Vec<_>>();
        let east = sample(0.);
        assert_eq!(east, sample(0.));
        let west = sample(std::f32::consts::PI);
        assert_eq!(west.len(), east.len());
        for ((a, kind, _), (b, other, _)) in east.iter().zip(west.iter()) {
            assert_eq!(kind, other);
            assert!(*kind < 8);
            assert!((a[1] - b[1]).abs() < 0.001);
            assert!((a[1] - origin[1]).abs() < 0.55);
        }
    }
    assert!(present && skipped);
}

impl Game {
    pub(super) fn resume_outdoor(&mut self, key: &str) -> Result<bool, String> {
        let Some(bytes) = self
            .inventory
            .store()
            .try_meta(key)
            .map_err(|e| e.to_string())?
        else {
            return Ok(false);
        };
        let residents: Vec<Resident> = serde_json::from_slice(&bytes).map_err(|e| e.to_string())?;
        self.finish_outdoor(key, &residents)?;
        Ok(true)
    }
    pub(super) fn finish_outdoor(
        &mut self,
        key: &str,
        mut queue: &[Resident],
    ) -> Result<(), String> {
        while let Some((next, rest)) = queue.split_first() {
            let write = marker(key, rest);
            match next {
                Resident::RoadTrail { origin, direction, seed, count } => {
                    self.commit_floor_marks(road_trail(*origin, *direction, *count, *seed), vec![write])
                        .map_err(|e| e.to_string())?;
                }
                Resident::Splats {
                    at: (x, y, z),
                    seed,
                    count,
                    cleaned,
                } => {
                    let mut rng = Rng::new(*seed);
                    // IsoChunk.addBloodSplat drops attempts beyond the source chunk.
                    self.commit_floor_marks(
                        (0..*count).filter_map(|_| {
                            let px = *x as f32 + rng.below(65536) as f32 / 65536. - 0.5;
                            let py = *y as f32 + rng.below(65536) as f32 / 65536. - 0.5;
                            let kind = rng.below(8) as u8;
                            if cleaned.iter().any(|&(i, j, _)| {
                                (i - px.floor() as i32).abs() <= 1
                                    && (j - py.floor() as i32).abs() <= 1
                            }) {
                                return None;
                            }
                            ((px.floor() as i32).div_euclid(8) == x.div_euclid(8)
                                && (py.floor() as i32).div_euclid(8) == y.div_euclid(8))
                            .then_some(([px, py, *z as f32], kind, None))
                        }),
                        vec![write],
                    )
                    .map_err(|e| e.to_string())?;
                }
                Resident::CampBody { at, seed, .. }
                | Resident::CrashVictim { at, seed, .. }
                | Resident::Body { at, seed, .. }
                | Resident::Devoured { at, seed } => {
                    let mut rng = Rng::new(*seed);
                    use super::StoryBodyKind;
                    let style = match next {
                        Resident::CrashVictim { outfit, key, style, .. } => {
                            StoryBodyKind::CrashVictim(*outfit, *key, style.as_ref())
                        }
                        Resident::Devoured { .. } => StoryBodyKind::Devoured,
                        Resident::Body { burnt: true, .. } => StoryBodyKind::Burnt,
                        Resident::Body { marks, pose: Some(pose), .. } => StoryBodyKind::RoadVictim {
                            marks: *marks,
                            crawler_chance: pose.crawler_chance,
                        },
                        Resident::Body { marks, .. } => StoryBodyKind::Marked(*marks),
                        Resident::CampBody {
                            marks,
                            outfit,
                            worn: true,
                            ..
                        } => StoryBodyKind::Worn(*marks, *outfit),
                        Resident::CampBody { marks, outfit, .. } => outfit
                            .map_or(StoryBodyKind::Marked(*marks), |id| {
                                StoryBodyKind::Dressed(*marks, id)
                            }),
                        Resident::TrailerAnimal { .. } | Resident::Animal { .. } | Resident::Splats { .. } | Resident::RoadTrail { .. } => unreachable!(),
                    };
                    let (offset, angle) = match next {
                        Resident::Body { pose: Some(pose), .. } => (pose.offset, pose.angle),
                        Resident::CrashVictim { offset, .. } => (
                            *offset,
                            rng.below(8) as f32 * std::f32::consts::FRAC_PI_4,
                        ),
                        _ => ([0., 0.], rng.below(8) as f32 * std::f32::consts::FRAC_PI_4),
                    };
                    self.place_story_body(
                        *at,
                        matches!(style, StoryBodyKind::Burnt | StoryBodyKind::Devoured),
                        &mut rng,
                        Some((None, write)),
                        None,
                        Some((offset, angle, style)),
                        None,
                    )?;
                }
                Resident::TrailerAnimal { animal, trailer, seed } => {
                    self.finish_story_animal((**animal).clone(), false, Some(*trailer), &mut Rng::new(*seed), write)?;
                }
                Resident::Animal {
                    at,
                    kind,
                    breed,
                    seed,
                    dead,
                    trailer,
                    tied,
                } => {
                    self.place_story_animal(*at, kind, breed, *seed, *dead, *trailer, *tied, write)?
                }
            }
            queue = rest;
        }
        Ok(())
    }
}
