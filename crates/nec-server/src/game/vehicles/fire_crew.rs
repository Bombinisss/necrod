//! RBBurntFireman. Resume after the burn so spawn sites reflect the rubble.
use super::*;
mod bank;
mod patrol;
mod raid;
mod siege;
pub(super) mod zone_car;
use crate::game::stashes::encounters::actor_sites;
use nec_game::loot::Rng;
use nec_world::{BuildingId, WorldMap};

fn part_condition(rng: &mut Rng, quality: f32, setting: u8) -> i32 {
    general_part_condition(rng, quality, 70, setting)
}

// VehiclePart.setGeneralCondition(null, ...) adds 30 to the damage chance.
pub(super) fn general_part_condition(
    rng: &mut Rng, quality: f32, damage: u32, setting: u8,
) -> i32 {
    let damaged = damage >= 70 || rng.below(100) < 30 + damage;
    let mut draw = |a: f32, b: f32| a + (b - a) * rng.below(1_000_000) as f32 / 1_000_000.;
    let c = if damaged { draw(quality * 50., quality * 100.) } else { 100. };
    let adjusted = match setting {
        1 => {
            let high = draw(0.3, 0.9);
            c * (1. - draw(0.3, high))
        }
        2 => c * (1. - draw(0.1, 0.3)),
        4 => c * (1. + draw(0.2, 0.4)),
        5 => c * (1. + draw(0.5, 0.9)),
        _ => c,
    };
    adjusted.clamp(0., 100.) as i32
}

pub(super) fn overlap(a: [[f32; 2]; 4], b: [[f32; 2]; 4]) -> bool {
    // A clear center square alone doesn't exclude contact between the ends.
    [a, b].iter().all(|q| {
        (0..2).all(|i| {
            let dx = q[i + 1][0] - q[i][0];
            let dy = q[i + 1][1] - q[i][1];
            let span = |points: [[f32; 2]; 4]| {
                points
                    .into_iter()
                    .map(|[x, y]| dx * y - dy * x)
                    .fold((f32::INFINITY, f32::NEG_INFINITY), |(lo, hi), p| {
                        (lo.min(p), hi.max(p))
                    })
            };
            let (lo, hi) = span(a);
            let (other_lo, other_hi) = span(b);
            hi >= other_lo && other_hi >= lo
        })
    })
}

impl Game {
    pub(in crate::game) fn fire_vehicle_site(
        &mut self,
        world: &WorldMap,
        id: BuildingId,
    ) -> io::Result<Option<(i32, i32, bool)>> {
        let Some((a, b, c, d)) = world.building_bounds(id) else {
            return Ok(None);
        };
        let Some(last) = self.last_story_cell(&world.building_rooms(id)) else {
            return Ok(None);
        };
        let cutoff = self.story_cell_rank(last);
        let (cx, cy) = ((a + c + 1) / 2, (b + d + 1) / 2);
        // Stock exhausts each axis before trying the next. Only +Y takes addVehicle.
        for (dx, dy) in [(1, 0), (-1, 0), (0, 1), (0, -1)] {
            for step in 0..20 {
                let (x, y) = (cx + dx * step, cy + dy * step);
                if !self.server_cell_loaded(x, y)
                    || self.story_cell_rank((x.div_euclid(64), y.div_euclid(64))) > cutoff
                {
                    continue;
                }
                let Some(zones) = self.foraging.as_mut() else {
                    return Ok(None);
                };
                if !zones
                    .ground_zone(x, y)?
                    .is_some_and(|z| z.name.as_ref() == "Nav")
                {
                    continue;
                }
                let Some(sq) = world.square(x, y, 0) else {
                    continue;
                };
                let tiles = world.tiles();
                if !self.vehicle_intersects_square((x, y, 0))
                    && tiles.is_walkable_floor(&sq.sprites)
                    && !sq.sprites.iter().any(|&s| tiles.is_solid_trans(s))
                {
                    return Ok(Some((x, y, dy == 1)));
                }
            }
        }
        Ok(None)
    }

    fn story_vehicle(
        &mut self,
        name: &str,
        scene: &str,
        site: Option<(i32, i32, bool)>,
        id: BuildingId,
        rng: &mut Rng,
        writes: &mut Vec<StoreWrite>,
    ) -> io::Result<Option<Saved>> {
        let key = format!("{scene}:{}:{}:{}", id.cell.0, id.cell.1, id.index);
        self.stage_outdoor_car(name, scene, site, key, rng, writes, None)
    }

    fn stage_outdoor_car(
        &mut self,
        name: &str,
        scene: &str,
        site: Option<(i32, i32, bool)>,
        key: String,
        rng: &mut Rng,
        writes: &mut Vec<StoreWrite>,
        zone: Option<(crate::game::zone_stories::Kind, &mut crate::game::outdoor::Outdoor)>,
    ) -> io::Result<Option<Saved>> {
        let content = self.vehicles.content.clone();
        let Some(script) = content.scripts.get(name) else {
            return Ok(None);
        };
        let Some((x, y, add)) = site else {
            return Ok(None);
        };
        // RZSHunterCamp explicitly selects its vehicle square on ground level.
        let z = match zone.as_ref() {
            Some((crate::game::zone_stories::Kind::HunterCamp, _)) | None => 0,
            Some((_, scene)) => scene.level,
        };
        if zone.is_some() && self.site((x, y, i32::from(z))).is_none() {
            return Ok(None);
        }
        // An overlapping proposal must not reserve a unique script.
        let mut claims = Vec::new();
        let script = self.spawn_script(&content, script, (x, y), rng, &mut claims)?;
        let offset = if add { 0. } else { 0.5 };
        let spawn = Spawn {
            key,
            position: [x as f32 + offset, y as f32 + offset, f32::from(z)],
            script: name.into(),
            facing_east: false,
        };
        self.vehicles
            .last_runtime
            .checked_add(1)
            .ok_or_else(|| io::Error::other("no fire vehicle slot"))?;
        let durable = self
            .vehicles
            .last_durable
            .checked_add(1)
            .ok_or_else(|| io::Error::other("no fire vehicle identity"))?;
        let rules = self.vehicles.rules;
        let mut saved = sample(
            &spawn,
            durable,
            script,
            &mut self.inventory,
            rules,
            Some(rng),
        );
        let half = if add {
            (rng.below(8) as f32 * std::f32::consts::FRAC_PI_4 + rng.below(10000) as f32 / 10000.
                - 0.5)
                * 0.5
        } else {
            std::f32::consts::PI * rng.below(10000) as f32 / 10000.
        };
        saved.quaternion = [0., half.sin(), 0., half.cos()];
        saved.moved = add;
        let origin = [x as f32, y as f32];
        let candidate = Live::new(0, saved.clone(), script);
        if let Some(quad) = candidate.footprint(script, origin, 0.) {
            for other in self.vehicles.live.values().filter(|v| v.tile()[2] == i32::from(z)) {
                let Some(spec) = content.scripts.get(&other.saved.script) else {
                    continue;
                };
                if other
                    .footprint(spec, origin, 0.)
                    .is_some_and(|q| overlap(quad, q))
                {
                    return Ok(None);
                }
            }
        }
        for part in saved.parts.values_mut() {
            part.condition =
                part_condition(rng, if add { 0.2 } else { 0.3 }, rules.general_condition);
        }
        if scene == "escape-patrol" {
            saved.alarms = false;
        }
        writes.extend(claims);
        // Keep crew, key and container choices independent of condition draws.
        let mut wear = Rng::new(rng.clone().next_u64() ^ 0x57454152);
        let lock_rng = if zone.is_some() { &mut *rng } else { &mut wear };
        let good = zone_car::create_locks(&mut saved, script, rules, lock_rng);
        self.finish_story_parts(&mut saved, script, good, None, false, false, &mut wear)
            .ok_or_else(|| io::Error::other("invalid installed story vehicle item"))?;
        if let Some((kind, outdoor)) = zone {
            let original = std::mem::replace(&mut outdoor.level, z);
            let result = self.zone_car_cargo(&mut saved, script, kind, outdoor, rng, writes);
            outdoor.level = original;
            result?;
        } else {
            self.initial_vehicle_cargo(&mut saved, script, rng, false, writes)
                .map_err(|e| io::Error::other(format!("story vehicle cargo {e:?}")))?;
        }
        writes.push(saved.write()?);
        Ok(Some(saved))
    }

    pub(in crate::game) fn place_fire_crew(
        &mut self,
        id: BuildingId,
        seed: u64,
        site: Option<(i32, i32, bool)>,
        progress: StoreWrite,
    ) -> io::Result<()> {
        let world = self
            .map
            .clone()
            .ok_or_else(|| io::Error::other("missing fire crew map"))?;
        let mut rng = Rng::new(seed);
        let count = 1 + rng.below(3);
        let mut writes = vec![progress];
        let name = if rng.below(2) == 0 {
            "Base.PickUpVanLightsFire"
        } else {
            "Base.PickUpTruckLightsFire"
        };
        let car = self.story_vehicle(name, "firecrew", site, id, &mut rng, &mut writes)?;
        let mut packets = Vec::new();
        let mut cursor = self.next_zombie_id;
        let mut ids = HashSet::new();
        if self.sandbox.zombies.stock_options().0 != 6 {
            let rooms = world.building_rooms(id);
            let (_, room) = ["livingroom", "kitchen"]
                .into_iter()
                .find_map(|name| rooms.iter().find(|(_, r)| r.name == name))
                .ok_or_else(|| io::Error::other("missing fire crew room"))?;
            let sites = world.with_square_reads(|| actor_sites(self, &world, room).0);
            for _ in 0..count {
                let Some(&(x, y, z)) = sites.get(rng.below(sites.len() as u32) as usize) else {
                    break;
                };
                let online = self
                    .allocate_population_id(&mut cursor, &mut ids)
                    .ok_or_else(|| io::Error::other("no fire crew slot"))?;
                let mut packet = self.live_population.zombie_at(
                    &self.sandbox,
                    online,
                    (x, y),
                    Some(&room.name),
                    &mut rng,
                );
                packet.x = x as f32 + (2 + rng.below(6)) as f32 / 10.;
                packet.y = y as f32 + (2 + rng.below(6)) as f32 / 10.;
                packet.z = (z != 0).then_some(z as i8);
                packet.dir_angle_rads = rng.below(8) as f32 * std::f32::consts::FRAC_PI_4;
                // Both installed fire scripts name FiremanFullSuit first.
                packet.outfit_id = self
                    .live_population
                    .table
                    .id(
                        "FiremanFullSuit",
                        rng.below(100) < 35,
                        nec_game::outfit_table::pick_variant(&mut rng),
                    )
                    .ok_or_else(|| io::Error::other("missing FiremanFullSuit"))?;
                packets.push(packet);
            }
        }
        if let Some(saved) = car.as_ref().filter(|_| !packets.is_empty()) {
            self.give_story_key(saved, packets[rng.below(packets.len() as u32) as usize].id)?;
        }
        for packet in &packets {
            self.assign_key_before_exploration(packet, Some(id));
        }
        self.commit_population_batch(packets, writes)
            .map_err(io::Error::other)?;
        self.next_zombie_id = cursor;
        self.publish_story_vehicle(car);
        Ok(())
    }

    pub(super) fn give_story_key(&mut self, saved: &Saved, actor: i16) -> io::Result<()> {
        let key = self.create_vehicle_key(saved)?;
        self.story_keys.entry(actor).or_default().push(key);
        Ok(())
    }

    pub(in crate::game) fn bare_story_key(&mut self, key_id: i32) -> io::Result<ItemRecord> {
        let registry = self
            .inventory
            .catalog()
            .lookup("Base.CarKey")
            .ok_or_else(|| io::Error::other("missing Base.CarKey"))?;
        let key = ItemRecord::fresh_key(
            registry,
            self.inventory.allocate_container_id(),
            nec_proto::tails::KeyTail {
                key_id,
                number_of_key: 0,
            },
        );
        Ok(key)
    }

    pub(in crate::game) fn publish_zone_scene(
        &mut self,
        mut plan: crate::game::zone_stories::Plan<'_>,
        key: &str,
        kind: crate::game::zone_stories::Kind,
    ) -> io::Result<()> {
        let rng = &mut plan.rng;
        let car = plan.car;
        let mut writes = Vec::new();
        let mut saved = None;
        if let Some((model, x, y)) = car.filter(|_| self.vehicles.rules.enabled) {
            let name = if model.starts_with("Base.") {
                Some(model.to_owned())
            } else {
                self.vehicles.content.road_model(model, rng).map(|p| p.0)
            };
            if let Some(name) = name {
                saved = self.stage_outdoor_car(&name, "zone", Some((x,y,true)), format!("{key}:car"), rng, &mut writes, Some((kind,&mut plan.out)))?;
            }
        }
        let content = self.vehicles.content.clone();
        let vehicle = saved.as_ref().and_then(|saved| {
            let script = content.scripts.get(&saved.script)?;
            Some((Live::new(0, saved.clone(), script), script))
        });
        plan.finish_vehicle_camp(self, vehicle.is_some(), |at| {
            vehicle.as_ref().is_some_and(|(car, script)| car.intersects_square(script, at))
        }).map_err(io::Error::other)?;
        let mut scene = plan.out;
        let mut gave_key = false;
        if let Some(saved) = &saved {
            scene.tiles.append(&mut scene.car_props);
            if kind == crate::game::zone_stories::Kind::SexyTime
                && !self.story_zones.ambulance_key_given
                && vehicle.is_some_and(|(_, script)| !script.never_spawn_key)
            {
                if let Some(actor) = scene.packets.first() {
                    let key = self.create_vehicle_key(saved)?;
                    scene.carrier_keys.entry(actor.id).or_default().push(key);
                    gave_key = true;
                }
            }
        }
        let queue = scene.publish(self, key, writes).map_err(io::Error::other)?;
        self.story_zones.ambulance_key_given |= gave_key;
        self.publish_story_vehicle(saved);
        self.finish_outdoor(key, &queue).map_err(io::Error::other)
    }

    fn publish_story_vehicle(&mut self, car: Option<Saved>) {
        if let Some(saved) = car {
            self.vehicles.last_durable = saved.durable;
            self.vehicles.spawns.insert(saved.spawn.clone());
            self.vehicles
                .add(saved, &mut self.inventory)
                .expect("preflighted story vehicle");
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use nec_game::population::{ZombieCount, ZombiePopulation};
    #[test]
    fn fire_crew_vehicle_and_carrier() {
        let media = nec_game::find_media_dir().unwrap();
        let data = nec_game::GameData::load(&media, "Muldraugh, KY").unwrap();
        let content = Arc::new(VehicleContent::load(&media, "Muldraugh, KY"));
        let (store, fail) = nec_game::fixtures::store_with_failure_injection(Box::new(
            nec_persist::MemoryStore::new(),
        ));
        let mut game = Game::new(data.inventory(store, 52649515));
        let world = data.world.clone();
        game.set_outfits(data.outfit_items.clone(), data.population.table.clone());
        game.live_population = Arc::new(data.population.clone());
        game.set_world(world.clone());
        game.set_vehicle_content(content.clone(), VehicleRules::default())
            .unwrap();
        game.load_foraging(Some(&media), "Muldraugh, KY", "", 52649515)
            .unwrap();
        game.set_zombie_seed(52649515);
        game.sandbox.survivor_house_chance = 7;
        game.sandbox.maximum_looted = 0;
        game.sandbox.zombies = ZombiePopulation::Stock {
            selection: ZombieCount::Normal,
            multiplier: 0.,
        };
        game.load_topology(None).unwrap();
        game.load_fires("FireSpread=false").unwrap();
        let at = (12311, 2017, 0);
        game.positions.insert(1, (12291., 2017., 0.));
        let id = world.building_id_at(at.0, at.1, 0).unwrap();
        let (story, mut rng) = game.house_roll(id);
        assert_eq!(story, crate::game::special_buildings::Story::Fireman);
        let pending = game.fire_crew_decision(&world, id, rng.next_u64()).unwrap();
        let marker = format!("story:trashed:{}:{}:{}", id.cell.0, id.cell.1, id.index);
        game.burn_building_story(
            &world,
            world.building_bounds(id).unwrap(),
            70,
            &mut rng,
            vec![StoreWrite::put(Key::Meta(marker.clone()), pending.clone())],
        )
        .unwrap();
        fail();
        assert!(game.finish_story_bodies(id, &marker, &pending).is_err());
        assert!(game.vehicles.live.is_empty() && game.story_keys.is_empty());
        assert_eq!(game.inventory.store().meta(&marker).unwrap(), pending);
        game.prepare_trashed_building(id, at).unwrap();
        assert_eq!(game.vehicles.live.len(), 1);
        assert_eq!(game.story_keys.len(), 1);
        let car = &game.vehicles.live[&1].saved;
        assert_eq!(car.position, [12303.5, 2016.5, 0.]);
        assert!(!car.alarms && car.ignition.is_none() && car.door_key.is_none());
        assert!(car.parts.values().all(|p| (15..30).contains(&p.condition)));
        let expected = car.key_id;
        let mut restored = Game::new(game.inventory);
        restored.set_outfits(data.outfit_items.clone(), data.population.table.clone());
        restored.live_population = Arc::new(data.population.clone());
        restored.set_world(world.clone());
        restored
            .set_vehicle_content(content, VehicleRules::default())
            .unwrap();
        restored.load_ordinary_zombies().unwrap();
        restored.prepare_trashed_building(id, at).unwrap();
        assert_eq!(restored.vehicles.live.len(), 1);
        assert_eq!(restored.vehicles.live[&1].saved.key_id, expected);
        assert_eq!(restored.story_keys.len(), 1);
        let (&actor, key) = restored.story_keys.iter().next().unwrap();
        let key = key[0].clone();
        assert_eq!(key.key().unwrap().key_id, expected);
        let pkt = restored.zombies.packet(actor).unwrap();
        let pos = (pkt.x, pkt.y, pkt.z.unwrap_or(0));
        let corpse = restored.inventory.next_corpse_id().unwrap();
        restored.zombie_died(actor, pos, 1, 0.);
        let (_, contents, _) = restored
            .inventory
            .corpse_at(
                pos.0 as i32,
                pos.1 as i32,
                i32::from(pos.2),
                (corpse, nec_proto::lifecycle::DEAD_BODY_TYPE),
            )
            .unwrap();
        assert_eq!(contents.items.iter().filter(|v| **v == key).count(), 1);
        assert!(restored.story_keys.is_empty());
        restored.sandbox.zombies = ZombiePopulation::Stock {
            selection: ZombieCount::None,
            multiplier: 1.,
        };
        restored
            .load_foraging(Some(&media), "Muldraugh, KY", "", 52649515)
            .unwrap();
        restored.positions.insert(1, (13287., 2174., 0.));
        let other = world.building_id_at(13307, 2174, 0).unwrap();
        let site = restored.fire_vehicle_site(&world, other).unwrap();
        restored
            .place_fire_crew(
                other,
                42,
                site,
                StoreWrite::put(Key::Meta("other".into()), vec![0]),
            )
            .unwrap();
        let second = &restored.vehicles.live[&2].saved;
        assert_eq!(second.position, [13309., 2192., 0.]);
        assert!(second
            .parts
            .values()
            .all(|p| (10..20).contains(&p.condition)));
        assert!(restored.story_keys.is_empty());
        restored.positions.insert(1, (7960., 11402., 0.));
        let no_nav = world.building_id_at(7980, 11402, 0).unwrap();
        assert_eq!(restored.fire_vehicle_site(&world, no_nav).unwrap(), None);
        // The house streams before the road from the west, but after it from the east.
        let edge = world.building_id_at(10029, 13010, 0).unwrap();
        restored.positions.insert(1, (10009., 13010., 0.));
        assert_eq!(restored.fire_vehicle_site(&world, edge).unwrap(), None);
        restored.positions.insert(1, (10061., 13010., 0.));
        assert_eq!(
            restored.fire_vehicle_site(&world, edge).unwrap(),
            Some((10049, 13010, false))
        );
    }
    #[test]
    fn fire_crew_overlap_and_condition() {
        let a = [[0., 0.], [2., 0.], [2., 4.], [0., 4.]];
        assert!(overlap(a, [[1., 3.], [2., 2.], [5., 5.], [4., 6.]]));
        assert!(!overlap(a, [[3., 3.], [4., 2.], [7., 5.], [6., 6.]]));
        for option in 1..=5 {
            let mut rng = Rng::new(431);
            let mut baseline = Rng::new(431);
            let normal = part_condition(&mut baseline, 0.3, 3);
            let adjusted = part_condition(&mut rng, 0.3, option);
            assert_eq!(adjusted.cmp(&normal), option.cmp(&3));
        }
    }
}
