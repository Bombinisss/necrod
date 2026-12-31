//! The nonpositive health path calls IsoChunk.AddCorpses once per attempt.
//! This is chunk population, not a death event for an existing online ID.
use super::{Game, Rng};
use nec_game::inventory::prepare_human_corpse_inventory;
use nec_proto::lifecycle::{CorpseInventory, DeadBody, visual_with_marks};

fn selected(intensity: u8, selection: u8, uniform: bool, rng: &mut Rng) -> bool {
    // IsoMetaChunk.getZombieIntensity(true), then the chunk's 0.1 scale.
    let (scale, range) = match selection {
        1 => (4., 500),
        2 => (3., 588),
        3 => (2., 666),
        5 => (0.35, 1500),
        6 => return false,
        _ => (1., 1000),
    };
    let density = if uniform { 128. } else { f32::from(intensity) } * 0.5 * scale / 255.;
    if rng.below(3) == 0 {
        return false;
    }
    let intensity = if (rng.below(range) as f32) < density * 5. {
        12.
    } else {
        0.06 + 11.94 * density
    };
    let n = intensity * 0.1;
    if n < 1. {
        (rng.below(100) as f32) < n * 100.
    } else {
        rng.below(n.floor() as u32) > 0
    }
}

impl Game {
    fn horde_body_clear(&self, x: i32, y: i32) -> bool {
        self.corpse_area_clear((x, y, 0))
    }

    pub(in crate::game) fn corpse_area_clear(&self, (x, y, z): (i32, i32, i32)) -> bool {
        let Some(map) = self.map.as_ref() else { return false };
        let room = map.room_id_at(x, y, z);
        // The southeast corner owns both inward edges. The north and west
        // neighbors each own one more, checked by isSomethingTo(NW).
        // Four free squares with those edges open cannot be an isolated
        // square or two-square pocket. isFree(false) ignores occupants.
        [(0, 0), (0, -1), (-1, 0), (-1, -1)].into_iter().all(|(dx, dy)| {
            let at = (x + dx, y + dy, z);
            if map.room_id_at(at.0, at.1, z) != room {
                return false;
            }
            let Some(sq) = self.site(at) else { return false };
            let sprites = sq.sprites.into_iter().chain(self.object_rows(at).iter().map(|o| o.sprite));
            map.tiles().corpse_square_edges(sprites)
                .is_some_and(|[north, west]| (dy != 0 || !north) && (dx != 0 || !west))
        })
    }

    pub(super) fn horde_corpse(
        &mut self, x: i32, y: i32, rng: &mut Rng,
    ) -> Result<Option<(i32, i32, u32)>, String> {
        let Some(map) = self.map.as_ref() else {
            return Ok(None);
        };
        let (wx, wy) = (x.div_euclid(8), y.div_euclid(8));
        let Some(chunk) = map.chunk(wx, wy) else {
            return Ok(None);
        };
        if !selected(
            chunk.intensity,
            self.sandbox.zombies.stock_options().0,
            self.sandbox.population_timing.uniform_distribution,
            rng,
        ) {
            return Ok(None);
        }
        // Stock samples 0..10 even on eight-tile chunks, discarding misses.
        for _ in 0..99 {
            let (dx, dy) = (rng.below(10) as i32, rng.below(10) as i32);
            if dx >= 8 || dy >= 8 {
                continue;
            }
            let (x, y) = (wx * 8 + dx, wy * 8 + dy);
            if !self.horde_body_clear(x, y) {
                continue;
            }
            let skeleton =
                rng.below(15u32.saturating_sub(self.sandbox.time_since_apocalypse.into())) == 0;
            let count = self.place_horde_body(x, y, skeleton, rng)?;
            return Ok(Some((x, y, count)));
        }
        Ok(None)
    }

    fn place_horde_body(
        &mut self,
        x: i32,
        y: i32,
        skeleton: bool,
        rng: &mut Rng,
    ) -> Result<u32, String> {
        self.place_incidental_body((x, y, 0), skeleton, rng, None)
    }

    // IsoGridSquare.addCorpse is also called directly by RBTrashed. Only
    // IsoChunk.AddCorpses adds feeders and a second blood and fake-dead roll.
    pub(in crate::game) fn place_incidental_body(
        &mut self,
        (x, y, z): (i32, i32, i32),
        skeleton: bool,
        rng: &mut Rng,
        story_progress: Option<(nec_world::BuildingId, nec_persist::StoreWrite)>,
    ) -> Result<u32, String> {
        self.place_scene_body((x,y,z), skeleton, rng, story_progress, None)
    }

    pub(in crate::game) fn place_scene_body(
        &mut self,
        (x, y, z): (i32, i32, i32),
        skeleton: bool,
        rng: &mut Rng,
        story_progress: Option<(nec_world::BuildingId, nec_persist::StoreWrite)>,
        group: Option<(i32, [f32; 2], f32)>,
    ) -> Result<u32, String> {
        self.place_story_body((x,y,z), skeleton, rng, story_progress.map(|(id, write)| (Some(id), write)), group, None, None)
    }

    pub(in crate::game) fn place_story_body(
        &mut self,
        (x, y, z): (i32, i32, i32),
        skeleton: bool,
        rng: &mut Rng,
        story_progress: Option<(Option<nec_world::BuildingId>, nec_persist::StoreWrite)>,
        group: Option<(i32, [f32; 2], f32)>,
        random_body: Option<([f32; 2], f32, crate::game::StoryBodyKind)>,
        household: Option<&[String]>,
    ) -> Result<u32, String> {
        let story = story_progress.is_some();
        let human = random_body.is_some_and(|p| p.2 == crate::game::StoryBodyKind::Human);
        let [dx,dy] = random_body.map_or_else(||group.map_or([0.,0.], |g| g.1), |p|p.0);
        let position = [x as f32 + dx, y as f32 + dy, z as f32];
        let (square, object_id) = self
            .next_corpse(position)
            .ok_or("no available corpse slot")?;
        let room = self.site((x, y, z)).and_then(|sq| sq.room);
        let mut zombie = self.live_population.zombie_at(&self.sandbox, -1, (x, y), room.as_deref(), rng);
        zombie.z = Some(z as i8);
        use crate::game::StoryBodyKind::{Bathroom, CrashVictim, Dressed, Marked, RoadVictim, Worn};
        // createRealZombieAlways rolls building and vehicle keys before
        // createRandomDeadBody dresses the actor. Keep the spawn identity
        // for eligibility while saving the final costume on the corpse.
        let dressed = match random_body {
            Some((_, _, Dressed(_, id) | Worn(_, Some(id)) | CrashVictim(Some(id), ..))) => id,
            _ => zombie.outfit_id,
        };
        let outfit = group.map_or(dressed, |g| g.0);
        let (female, _, _) = nec_game::outfit_table::unpack(outfit);
        // Negative IDs are never allocated to living ordinary zombies.
        self.ensure_zombie_appearance(-1, outfit);
        let (_, mut look) = self
            .zombie_appearances
            .remove(&-1)
            .ok_or("missing corpse outfit")?;
        if skeleton {
            look = Default::default()
        } else if human {
            look.overlay("ZedDmg_HEAD_Bullet", self.inventory.catalog());
        } else if random_body.is_some() && !matches!(random_body, Some((_, _, CrashVictim(..)))) {
            let count = if let Some((_, _, Marked(count) | RoadVictim { marks: count, .. } | Bathroom(count) | Dressed(count, _) | Worn(count, _))) = random_body {
                usize::from(count)
            } else if household.is_some() && random_body.is_some_and(|p| matches!(p.2, crate::game::StoryBodyKind::Room | crate::game::StoryBodyKind::Personal)) {
                0
            } else if random_body.is_some_and(|p| p.2 == crate::game::StoryBodyKind::Safehouse) {
                3 + rng.below(4) as usize
            } else {
                5 + rng.below(5) as usize
            };
            look.story_corpse_blood(count, self.sandbox.clothing_degradation, self.inventory.catalog(), rng);
        } else if group.is_none() {
            look.corpse_wear(self.sandbox.clothing_degradation, self.inventory.catalog(), rng);
        }
        // HumanVisual resolves a negative index independently on each client.
        // PopTemplateManager offers four skins per sex and rot stage.
        // RBBurntCorpse places the skeleton directly from a spawned zombie
        // with an explicit pose and skin zero. Incidental skeletons use skin one.
        let burnt_skeleton = random_body.is_some_and(|p| p.2 == crate::game::StoryBodyKind::Burnt);
        let skin = if !skeleton {
            rng.below(4) as i8
        } else if burnt_skeleton {
            0
        } else if random_body.is_some_and(|p| p.2 == crate::game::StoryBodyKind::Devoured) {
            2
        } else if random_body.is_some() {
            1 + rng.below(2) as i8
        } else if story {
            1
        } else {
            2
        };
        let visual = visual_with_marks(skin, &look.hair, &look.marks);
        let CorpseInventory {
            container: mut items,
            worn,
            attached,
        } = if group.is_some() {
            // createCorpse(IsoZombie) transfers the current container without
            // running onKilled, so deferred loot and clothing are absent.
            self.inventory.dress_outfit(Vec::new(), Vec::new())
        } else {
            self.inventory.dress_outfit(look.garments, look.attachments)
        };
        if matches!(random_body, Some((_, _, Worn(..)))) {
            for (_, index) in &worn {
                if let Some(item) = items.items.get_mut(*index as usize) {
                    self.wear_story_clothing(item, rng, [0, 25, 50, 50]);
                }
            }
        }
        let mut writes: Vec<_> = story_progress.iter().map(|p| p.1.clone()).collect();
        let mut ring_car = None;
        if let Some((_, _, CrashVictim(_, Some(key_id), style))) = random_body {
            items.items.push(self.styled_vehicle_key(key_id, style).map_err(|e| e.to_string())?);
        } else if group.is_none() && story && !skeleton && !human && !matches!(random_body, Some((_, _, CrashVictim(..)))) {
            self.assign_key_before_exploration(&zombie, story_progress.as_ref().and_then(|p| p.0));
            let upgrade = self.stage_zombie_car_key(&zombie, &mut writes);
            let original = self.zombie_keys.remove(&zombie.id);
            if let Some((id, ring)) = upgrade? {
                ring_car = Some(id);
                items.items.push(ring);
            } else if let Some(key) = original {
                items.items.push(key);
            }
        }
        let household = if matches!(random_body, Some((_, _, crate::game::StoryBodyKind::Personal))) {
            items.items.extend(self.personal_inventory(household.unwrap_or_default(), rng)
                .ok_or("invalid personal scene inventory")?);
            None
        } else {
            household
        };
        for name in household.unwrap_or_default() {
            if matches!(random_body, Some((_, _, Bathroom(_)))) {
                items.items.extend(self.bathroom_inventory(name, rng)
                    .ok_or_else(|| format!("invalid bathroom inventory for {name}"))?);
                continue;
            }
            let uid = self.inventory.allocate_container_id();
            if let Some(item) = self.inventory.household_prop(name, uid) {
                items.items.push(item);
            }
        }
        prepare_human_corpse_inventory(&mut items, female);
        let body = DeadBody {
            position,
            female,
            descriptor: None,
            was_zombie: !human,
            persistent_outfit_id: if skeleton || human { 0 } else { outfit },
            visual: &visual,
            object_id,
            container_id: self.inventory.allocate_container_id(),
            inventory: &items,
            worn: &worn,
            attached: &attached,
            fall_on_front: false,
            angle: random_body.map(|p| p.1).or_else(||group.map(|g|g.2)).unwrap_or_else(|| rng.below(8) as f32 * std::f32::consts::FRAC_PI_4),
            death_time: self.world_age as f32,
            reanimate_time: -1.,
        };
        let (count, crawling, fake_dead) = if group.is_some() || human || (skeleton && random_body.is_some()) {
            (0, false, false)
        } else if matches!(random_body, Some((_, _, CrashVictim(..)))) {
            let fake = rng.below(10) == 0 && self.sandbox.disable_fake_dead != 3;
            (0, fake, fake)
        } else if random_body.is_some() {
            let chance = match random_body {
                Some((_, _, RoadVictim { crawler_chance, .. })) => u32::from(crawler_chance),
                Some((_, _, crate::game::StoryBodyKind::Shop)) => 5,
                _ => 0,
            };
            let (crawl, fake) = random_body_pose(chance, self.sandbox.disable_fake_dead, rng);
            (0, crawl, fake)
        } else if story {
            let fake = !skeleton && rng.below(10) == 0;
            (0, fake && rng.below(5) == 0, fake && self.sandbox.disable_fake_dead != 3)
        } else {
            corpse_rolls(skeleton, self.sandbox.disable_fake_dead, rng)
        };
        let mut saved = body.encode_appearance_with_pose(crawling, fake_dead);
        if skeleton {
            DeadBody::decay_human(&mut saved, body.death_time, 3, Some(skin as u8))
                .map_err(|_| "invalid skeleton")?;
        } else if !story {
            // Chunk population first reaches the client in the next chunk blob.
            // Start at the expiry tick's fresh stage so it doesn't publish a
            // stage-zero correction against a still absent static object.
            DeadBody::decay_human(&mut saved, body.death_time, 1, None)
                .map_err(|_| "invalid fresh corpse")?;
        }
        let notify = if story && self.has_streamed_recipient((x, y, z)) {
            let body = DeadBody::encode_saved(&saved, &items).map_err(|_| "invalid corpse inventory")?;
            Some(nec_proto::lifecycle::corpse_packet(object_id, -1, x, y, z as i8, &body))
        } else { None };
        self.inventory
            .add_encoded_corpse(square, saved, object_id.0, &items, writes)
            .map_err(|_| "corpse save failed")?;
        if let Some(id) = ring_car {
            self.publish_vehicle_key_claim(id);
        }
        if let Some(payload) = notify {
            self.announce_streamed_floor_item((x,y,z), nec_proto::PacketType::AddCorpseToMap, payload);
        }
        // A group member uses createCorpse(IsoZombie), not addCorpse().
        if group.is_some() || random_body.is_some() {
            return Ok(0);
        }
        for _ in 0..if story { 1 } else { 2 } {
            let mut n = if rng.below(10) == 0 { 50 } else { 14 };
            if rng.below(40) == 0 {
                n = 100
            }
            self.add_typed_floor_blood((0..n).map(|_| {
                let mut offset = || rng.below(3000) as f32 / 1000. - 1.5;
                (
                    [x as f32 + offset(), y as f32 + offset(), z as f32],
                    rng.below(20) as u8,
                    None,
                )
            }));
        }
        self.corpse_vermin((x, y, z), rng);
        Ok(count)
    }
}

// RandomizedWorldBase.createRandomDeadBody first rolls the caller's
// crawler chance, then rolls again only for a body that was not fake-dead.
fn random_body_pose(chance: u32, disable: u8, rng: &mut Rng) -> (bool, bool) {
    let crawler = rng.below(100) < chance;
    let fake = crawler || rng.below(20) == 0;
    (crawler || (fake && rng.below(5) == 0), fake && disable != 3)
}

fn corpse_rolls(skeleton: bool, disable: u8, rng: &mut Rng) -> (u32, bool, bool) {
    // IsoChunk clears IsoGridSquare.addCorpse's fake flag but leaves its
    // independent crawling roll intact. Only the second roll can wake.
    let mut crawling = !skeleton && rng.below(10) == 0 && rng.below(5) == 0;
    let count = feeding_count(skeleton, rng);
    let fake = !skeleton && count == 0 && rng.below(10) == 0;
    if fake && rng.below(5) == 0 {
        crawling = true;
    }
    (count, crawling, fake && disable != 3)
}

fn feeding_count(skeleton: bool, rng: &mut Rng) -> u32 {
    if rng.below(if skeleton { 6 } else { 3 }) == 0 {
        1 + rng.below(3)
    } else {
        0
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn road_victim_initial_and_fallback_crawler_rolls() {
        for chance in [0, 5, 10, 30] {
            let mut rng = Rng::new(8274);
            let mut disabled = Rng::new(8274);
            let mut counts = [0i32; 2];
            for _ in 0..100_000 {
                let (crawl, fake) = random_body_pose(chance, 1, &mut rng);
                assert!(!crawl || fake);
                assert_eq!(random_body_pose(chance, 3, &mut disabled), (crawl, false));
                counts[0] += i32::from(crawl);
                counts[1] += i32::from(fake);
            }
            let initial = chance as i32 * 1000;
            let fallback = (100_000 - initial) / 20;
            assert!((counts[0] - initial - fallback / 5).abs() < 600, "{counts:?}");
            assert!((counts[1] - initial - fallback).abs() < 600, "{counts:?}");
        }
    }

    #[test]
    fn fake_dead_is_separate_from_crawling_and_excludes_feeders_and_skeletons() {
        for mode in 1..=3 {
            let mut rng = Rng::new(72);
            let mut poses = [0; 4];
            for _ in 0..10000 {
                let (feeders, crawl, fake) = corpse_rolls(false, mode, &mut rng);
                assert!(!fake || feeders == 0);
                poses[usize::from(crawl) + 2 * usize::from(fake)] += 1;
                let (_, crawl, fake) = corpse_rolls(true, mode, &mut rng);
                assert!(!crawl && !fake);
            }
            assert!(poses[0] > 0 && poses[1] > 0);
            assert_eq!(poses[2] > 0, mode != 3);
            assert_eq!(poses[3] > 0, mode != 3);
        }
    }

    #[test]
    fn feeding_rolls_include_smaller_skeleton_chance_and_one_to_three_neighbors() {
        for (skeleton, expected) in [(false, 2000), (true, 1000)] {
            let mut rng = Rng::new(123);
            let mut counts = [0i32; 4];
            for _ in 0..18000 {
                counts[feeding_count(skeleton, &mut rng) as usize] += 1;
            }
            assert!(counts[1..].iter().all(|n| (n - expected).abs() < 180), "{counts:?}");
        }
    }
    #[test]
    fn horde_body_clearance_matches_stock_ground_floor() {
        let media = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
        let mut game = Game::new(nec_game::fixtures::World::new().inventory);
        game.set_world(std::sync::Arc::new(
            nec_game::WorldMap::open(&media, "Muldraugh, KY").unwrap(),
        ));
        // Both stock clients agreed on the floor, edge and room predicates
        // in two 32x32 regions. Each row starts at the most significant bit.
        let first: [u32; 32] = [
            0x8cc1ffb7, 0x8ce1c037, 0x8ce1c037, 0x9fe1c037,
            0x80000037, 0xf03fc037, 0xffffc037, 0xffffc037,
            0xffffc037, 0xffffc037, 0xfffffff7, 0xfffffff7,
            0xfffffff7, 0xfffffff7, 0xfffffff7, 0xfffffff7,
            0xfffffff7, 0xf9fffff7, 0xf9fffff7, 0xfffffff7,
            0xe3fffff7, 0x03fffff7, 0xcbfffff7, 0xcbfffff7,
            0xfbfffff7, 0x3bfffff7, 0x3bfffff7, 0x03fffff7,
            0x03fffff7, 0x0bfffff7, 0x0bfffff7, 0x0bfffff7,
        ];
        let second: [u32; 32] = [
            0xffffffff, 0xffffffff, 0xffffffff, 0xffffffff,
            0xffffffff, 0x00000000, 0xffffffff, 0xfffffc1c,
            0xfffffc1c, 0xffff001f, 0x0fff011f, 0x0fff001f,
            0x2ffc381f, 0x0fff037f, 0xffff037f, 0x3ffc007f,
            0x3fff03ff, 0xffff03ff, 0xffffffff, 0xffffffff,
            0xfff1ffff, 0xffe07fff, 0xffe07fff, 0xfff87fff,
            0xfff9ffff, 0xffffffff, 0xffffffff, 0xffffffff,
            0xffffffff, 0xffffffff, 0xffffffff, 0xffffffff,
        ];
        let mut differences = Vec::new();
        for (left, top, rows) in [(10608, 9440, first), (10728, 9400, second)] {
            for (dy, mask) in rows.into_iter().enumerate() {
                for dx in 0..32 {
                    let (x, y) = (left + dx, top + dy as i32);
                    let allowed = mask & (1 << (31 - dx)) != 0;
                    if game.horde_body_clear(x, y) != allowed {
                        differences.push((x, y, allowed));
                    }
                }
            }
        }
        assert!(differences.is_empty(), "{differences:?}");
        for (x, y, reason) in [
            (10606, 9430, "wall"),
            (10613, 9435, "waterPiped"),
            (10614, 9435, "different room"),
            (10616, 9435, "door"),
            (10630, 9435, "bed"),
            (10659, 9435, "tree"),
            (10620, 9444, "window"),
            (10745, 9409, "stairs"),
        ] {
            assert!(!game.horde_body_clear(x, y), "{reason}");
        }
        // The three stock placements still passed the same square probes
        // after streaming the populated chunk back to both clients.
        let mut rng = Rng::new(2026);
        for (x, y) in [(10617, 9440), (10621, 9447), (10623, 9440)] {
            game.place_horde_body(x, y, false, &mut rng).unwrap();
            assert!(game.horde_body_clear(x, y));
        }
    }

    #[test]
    fn horde_corpse_lottery_and_durable_placement() {
        let mut rng = Rng::new(2026);
        assert!(!(0..100).any(|_| selected(255, 6, true, &mut rng)));
        let count = (0..1000)
            .filter(|_| selected(255, 5, false, &mut rng))
            .count();
        assert!((90..210).contains(&count));
        let mut game = Game::new(nec_game::fixtures::World::new().inventory);
        for (x, skeleton) in [(12, false), (13, true)] {
            game.place_horde_body(x, 12, skeleton, &mut rng).unwrap();
            assert_eq!(game.inventory.corpses_on(x, 12, 0), 1);
            let square = nec_persist::CorpseSquare {
                x,
                y: 12,
                z: 0,
                index: 0,
            };
            let data = game
                .inventory
                .store()
                .get(&nec_persist::Key::CorpseAppearance(square))
                .unwrap();
            let body = DeadBody::saved_human(&data).unwrap().unwrap();
            assert_eq!(body.skeleton, skeleton);
            assert!((0..4).contains(&body.skin_texture_index));
            if skeleton {
                assert_eq!(body.skin_texture_index, 2);
            }
            assert!(body.was_zombie);
        }
        game.loaded_server_cells.insert((0, 0));
        assert_eq!(game.loaded_corpses().len(), 2);
        game.outbox.clear();
        game.tick_corpse_expiry(1000);
        assert!(!game.outbox.iter().any(|m| m.kind == nec_proto::PacketType::ObjectChange));
        assert_eq!(game.zombies.len(), 0);
        assert!(!game.floor_blood_splats(1, 1).is_empty());
    }
}
