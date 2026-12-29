//! Publish a complete road scene or leave it eligible for retry.
use super::*;
use crate::game::outdoor::{at, Outdoor, Resident};
use nec_game::{
    loot::Rng,
    vehicle_content::{RoadContext, RoadKind, RoadLayout},
};
mod contents;

// Vehicles.Create.GasTank. Lua ZombRand truncates its endpoints to integers.
fn road_fuel(rules: VehicleRules, capacity: f32, good: bool, rng: &mut Rng) -> f32 {
    if rules.easy {
        return capacity;
    }
    let cap = capacity as u32;
    if cap == 0 {
        return 0.;
    }
    if !good && rng.below(100) > [0, 20, 45, 95][rules.chance_has_gas as usize] {
        return 0.;
    }
    let mut draw = |lo: u32, hi: u32| lo + rng.below(hi.saturating_sub(lo).max(1));
    if good {
        return draw(cap * 2 / 3, cap) as f32;
    }
    let (lo, hi) = match rules.gas {
        1 => (1, draw(2, cap / 5)),
        2 => (1, draw(4, cap / 4)),
        4 => (draw(5, cap / 2), draw(cap / 2, cap)),
        5 => (draw(8, cap / 2), cap),
        _ => (draw(3, cap / 3), draw(cap / 3, cap / 2)),
    };
    draw(lo, hi).min(cap) as f32
}

impl Game {
    // Zone.hasWaterSquare inspects every loaded chunk intersecting the
    // bounding box, including squares outside the street outline.
    fn road_zone_clear(&mut self, bounds: [i32; 4], origin: (i32, i32)) -> Result<bool, String> {
        let key = crate::game::replenishment::zone_record("Nav", bounds);
        if self.inventory.store().try_meta(&format!("{key}:built")).map_err(|e| e.to_string())?.is_some() {
            return Ok(false);
        }
        let [x, y, w, h] = bounds;
        let map = self.map.as_ref().unwrap();
        for cx in x.div_euclid(8)..=(x + w - 1).div_euclid(8) {
            for cy in y.div_euclid(8)..=(y + h - 1).div_euclid(8) {
                if (cx, cy) != origin && !self.server_cell_loaded(cx * 8, cy * 8) {
                    continue;
                }
                let revision = map.chunk_layout_revision(cx, cy);
                let cached = self.vehicles.road_water.get(&(cx, cy));
                let wet = if let Some(&(_, wet)) = cached.filter(|v| v.0 == revision) {
                    wet
                } else {
                    let chunk = match map.lookup_chunk(cx, cy) {
                        nec_world::ChunkLookup::NoMap => continue,
                        nec_world::ChunkLookup::Failed(e) => return Err(e),
                        nec_world::ChunkLookup::Chunk(chunk) => chunk,
                    };
                    let ground = chunk.squares.iter().filter(|s| s.z == 0);
                    let tiles = map.tiles();
                    let wet = ground.clone().count() < 64
                        || ground.into_iter().any(|sq| tiles.is_water_floor(&sq.sprites));
                    self.vehicles.road_water.insert((cx, cy), (revision, wet));
                    wet
                };
                if wet {
                    return Ok(false);
                }
            }
        }
        Ok(true)
    }

    pub(super) fn road_story(&mut self, chunk: (i32, i32)) -> bool {
        let rules = self.vehicles.rules;
        let content = self.vehicles.content.clone();
        let roads = content.roads(chunk);
        if roads.is_empty() {
            return true;
        }
        let Some(map) = self.map.clone() else {
            return true;
        };
        let tiles = map.tiles();
        for road in roads {
            match self.resume_outdoor(&road.key) {
                Ok(true) => continue,
                Err(reason) => {
                    eprintln!("{}: {reason}", road.key);
                    return false;
                }
                Ok(false) => {}
            }
            if rules.story_chance == 1
                || self.vehicles.live.values().any(|v| v.chunk() == chunk)
                || self.vehicles.spawns.contains(&format!("{}:0", road.key))
            {
                continue;
            }
            let Some(mut rng) = road.roll(chunk, self.zombie_seed, rules.story_chance) else {
                continue;
            };
            let [x, y, w, h] = road.bounds;
            let [a, b] = road.center(chunk, 5.).map(|v| v.floor() as i32);
            if (a.div_euclid(8), b.div_euclid(8)) != chunk {
                continue;
            }
            match self.road_zone_clear(road.zone_bounds(), chunk) {
                Ok(true) => {}
                Ok(false) => continue,
                Err(reason) => {
                    eprintln!("{}: {reason}", road.key);
                    return false;
                }
            }
            let Some(terrain) = map.chunk(chunk.0, chunk.1) else {
                continue;
            };
            let mut road_surface = false;
            let mut invalid = false;
            for sq in terrain.squares.iter().filter(|s| s.z == 0) {
                let at = (chunk.0 * 8 + sq.x as i32, chunk.1 * 8 + sq.y as i32, 0);
                if (x..x + w).contains(&at.0) && (y..y + h).contains(&at.1) {
                    if !self.objects_on_site(at).is_empty() {
                        invalid = true;
                        break;
                    }
                    road_surface |= sq.sprites.iter().any(|&id| tiles.is_story_road(id));
                }
            }
            if invalid || !road_surface {
                continue;
            }
            let mut ctx = RoadContext {
                day: (self.world_age / 24.) as f32
                    + 30. * f32::from(self.sandbox.time_since_apocalypse.saturating_sub(1)),
                farm: content.road_near_ranch(a, b),
                municipal: content.profession_region(a, b).is_some(),
                paved: map.square(a, b, 0).is_some_and(|sq| {
                    sq.sprites.iter().any(|&sprite| {
                        tiles.sheet_of(sprite).is_some_and(|(sheet, i)| {
                            sheet.starts_with("blends_street")
                                && !(sheet == "blends_street_01"
                                    && matches!(i, 16 | 21 | 48 | 53 | 54 | 55))
                        })
                    })
                }),
                ..Default::default()
            };
            if let Some(zones) = self.foraging.as_mut() {
                // RandomizedVehicleStoryBase.isValid probes a 30 by 30 grid,
                // using the preferred zone, not every overlapping biome.
                'scan: for dx in -15..15 {
                    for dy in -15..15 {
                        let Ok(zone) = zones.ground_zone(a + dx * 10, b + dy * 10) else {
                            return false;
                        };
                        let Some(zone) = zone else { continue };
                        match zone.name.as_ref() {
                            "Farm" | "FarmLand" => {
                                ctx.farm = true;
                                ctx.vegetation = true;
                            }
                            "Ranch" => ctx.farm = true,
                            "Forest" | "DeepForest" => ctx.vegetation = true,
                            "TownZone" | "TrailerPark" => ctx.town = true,
                            _ => {}
                        }
                        if ctx.farm && ctx.town {
                            break 'scan;
                        }
                    }
                }
            }
            let Some(kind) = road.choose(ctx, &mut rng) else {
                continue;
            };
            let Some(layout) = content.road_layout(kind, road, chunk, &mut rng) else {
                continue;
            };
            if layout.cars.iter().any(|car| {
                let [x, y, _] = car.spawn.position;
                self.vehicles.live.values().any(|v| {
                    let [a, b, _] = v.position();
                    (x - a).hypot(y - b) < 5.
                }) || map
                    .square(x.floor() as i32, y.floor() as i32, 0)
                    .is_none_or(|sq| !tiles.is_walkable_floor(&sq.sprites))
            }) {
                continue;
            }
            return self.commit_road_story(&road.key, road.width(), layout, &mut rng);
        }
        true
    }

    pub(in crate::game) fn debug_road(
        &mut self, x: i32, y: i32, kind: RoadKind, key: &str, mut rng: Rng,
    ) -> std::io::Result<()> {
        let chunk = (x.div_euclid(8), y.div_euclid(8));
        let content = self.vehicles.content.clone();
        let Some(zones) = self.foraging.as_mut() else { return Ok(()) };
        let Some(zone) = zones.ground_zone(x, y)? else { return Ok(()) };
        let Some(road) = content.debug_story_road(chunk, zone) else {
            return Ok(());
        };
        if !road.fits_story(kind) {
            return Ok(());
        }
        if let Some(layout) = content.road_layout(kind, &road, chunk, &mut rng) {
            if !self.commit_road_story(key, road.width(), layout, &mut rng) {
                return Err(std::io::Error::other("debug vehicle story publication failed"));
            }
        }
        Ok(())
    }

    fn commit_road_story(
        &mut self,
        key: &str,
        width: i32,
        mut layout: RoadLayout,
        rng: &mut nec_game::loot::Rng,
    ) -> bool {
        let content = self.vehicles.content.clone();
        let mut writes = Vec::new();
        if layout.kind == RoadKind::UtilityVehicle && layout.utility == 4 {
            let car = &mut layout.cars[0];
            let [x, y, _] = car.spawn.position;
            for alternate in [false, true] {
                let models = content.carpenter_models(x.floor() as i32, y.floor() as i32, alternate);
                if models.is_empty() { break; }
                let model = &models[rng.below(models.len() as u32) as usize];
                let Some(script) = content.scripts.get(model) else { break };
                // CheckSwap retries a used unique via Alternate once. The
                // alternate branch does not claim another unique record.
                if !alternate && content.unique_profession_model(model) {
                    let tag = format!("story:profession:{model}");
                    match self.inventory.store().try_meta(&tag) {
                        Ok(Some(_)) => continue,
                        Err(_) => return false,
                        Ok(None) => writes.push(StoreWrite::put(Key::Meta(tag), vec![1])),
                    }
                }
                car.spawn.script = model.clone();
                car.skin = rng.below(script.skins.max(1) as u32) as i32;
                break;
            }
        }
        if let Some(unique) = &layout.unique {
            let tag = format!("story:profession:{unique}");
            match self.inventory.store().try_meta(&tag) {
                Ok(Some(_)) => return true,
                Err(_) => return false,
                Ok(None) => writes.push(StoreWrite::put(Key::Meta(tag), vec![1])),
            }
        }
        let cars = &layout.cars;
        let mut records = Vec::new();
        let mut id = self.vehicles.last_durable;
        if self
            .vehicles
            .last_runtime
            .checked_add(cars.len() as i16)
            .is_none()
        {
            return false;
        }
        // Keep condition draws independent of crew, cargo and animal draws.
        let mut wear = Rng::new(rng.clone().next_u64());
        for car in cars {
            let Some(script) = content.scripts.get(&car.spawn.script) else {
                return false;
            };
            let Some(next) = id.checked_add(1) else {
                return false;
            };
            id = next;
            let mut saved = sample(
                &car.spawn,
                id,
                script,
                &mut self.inventory,
                self.vehicles.rules,
                Some(rng),
            );
            saved.quaternion = car.rotation;
            saved.skin = car.skin;
            saved.blood = car.blood;
            saved.alarms = false;
            use RoadKind::*;
            let (quality, damage) = match layout.kind {
                ChangingTire | DeadEnd | RichJerk | Plonkies => (0.7, 40),
                RegionalProfessionVehicle => (1.3, 10),
                _ if car.smashed => (0.5, 60),
                _ => (0.2, 70),
            };
            // Replacement wrecks keep BaseVehicle's constructor draw.
            saved.rusty = match layout.kind {
                ChangingTire | DeadEnd | RichJerk | Plonkies | RegionalProfessionVehicle => false,
                _ if car.smashed => wear.below(2) == 1,
                _ => wear.below(100) < 70,
            };
            for part in saved.parts.values_mut() {
                part.condition = fire_crew::general_part_condition(
                    &mut wear, quality, damage, self.vehicles.rules.general_condition,
                );
            }
            if car.smashed {
                saved.engine_quality = 0;
                if let Some(engine) = saved.parts.get_mut("Engine") {
                    engine.condition = 0;
                }
                if let Some(glove) = saved.parts.get_mut("GloveBox") {
                    glove.item = None;
                    glove.condition = 0;
                }
            }
            records.push(saved);
        }
        if let Some(i) = layout.trailer {
            records[0].towing = Some(Edge {
                to: records[i].durable,
                first: "trailer".into(),
                second: "trailer".into(),
            });
        }
        let Ok((mut scene, carrier)) = self.road_contents(&layout, width, &mut records, rng) else {
            return false;
        };
        for (i, saved) in records.iter_mut().enumerate() {
            use RoadKind::*;
            // VehiclePart.setCondition also changes the item that can later
            // be uninstalled. Include the final failed wheel from road_contents.
            for part in saved.parts.values_mut() {
                if let Some(mut item) = installed_item(part) {
                    if item.set_condition(part.condition as u8).is_none() {
                        return false;
                    }
                    part.item = Some(item.into_bytes());
                }
            }
            let script = &content.scripts[&saved.script];
            let rules = self.vehicles.rules;
            let good = fire_crew::zone_car::create_locks(saved, script, rules, rng);
            let car = &cars[i];
            // Only a model picked from a distribution has a vehicle type.
            // A replacement wreck loses that type and has a disabled engine.
            if !car.smashed && saved.parts.contains_key("Engine") {
                saved.engine_quality = if rules.easy {
                    100
                } else {
                    let base = car.zone_quality.map_or(100, |quality| {
                        (script.engine_quality as f32 * quality) as i32 + wear.below(20) as i32 - 10
                    });
                    (base + wear.below(10) as i32 - 5).clamp(0, 100) as u8
                };
            }
            if let Some(tank) = saved.parts.get_mut("GasTank").filter(|p| p.item.is_some()) {
                let fuel = if matches!(layout.kind, DeadEnd | RichJerk | Plonkies) {
                    0.
                } else {
                    road_fuel(rules, tank_capacity(&self.inventory, tank), good, &mut wear)
                };
                tank.set_fuel(fuel);
            }
            let trailer = Some(i) == layout.trailer;
            let secondary = i == 1 && !trailer;
            let crashed = !trailer && !(secondary && matches!(layout.kind,
                AmbulanceCrash | TrailerCrash | AnimalTrailerOnRoad));
            // The first car's occupants already exist when the other car arrives.
            // Towed livestock trailers are added before the farmer.
            let staged = if secondary { scene.lead_crew } else { 0 };
            let distribution = match (layout.kind, i) {
                (AnimalTrailerOnRoad, 0) => Some("Rancher"),
                (ConstructionSite, 0) => Some("ConstructionWorker"),
                (UtilityVehicle, 0) if layout.utility == 0 => Some("ConstructionWorker"),
                (UtilityVehicle, 0) if layout.utility == 4 => Some("Carpenter"),
                (DeadEnd, 0) => Some("Evacuee"),
                (RichJerk, 0) => Some("Rich"),
                _ => None,
            };
            if let Err(why) = self.scene_car_cargo(
                saved, script, None, distribution, crashed, staged, &mut scene, rng, &mut writes,
            ) {
                eprintln!("{key}: {why}");
                return false;
            }
        }
        if layout.kind == RoadKind::AnimalTrailerOnRoad {
            let Some(i) = layout.trailer else { return false };
            if let Err(why) = self.prepare_trailer_family(&mut scene.residents, &mut writes) {
                eprintln!("{key}: {why}");
                return false;
            }
            if let Err(why) = self.road_trailer_cargo(&mut records[i], &scene, rng, &mut writes) {
                eprintln!("{key}: {why}");
                return false;
            }
        }
        for saved in &records {
            let Ok(write) = saved.write() else {
                return false;
            };
            writes.push(write);
        }
        if let Some((car, actor)) = carrier {
            if self.give_story_key(&records[car], actor).is_err() {
                return false;
            }
        }
        let mut patients = Vec::new();
        if layout.kind == RoadKind::AmbulanceCrash {
            for p in &scene.packets {
                let index = nec_game::outfit_table::unpack(p.outfit_id).1;
                if self.live_population.table.name_at(index as usize) == Some("HospitalPatient") {
                    patients.push(p.id);
                    self.ensure_zombie_appearance(p.id, p.outfit_id);
                    if let Some((_, look)) = self.zombie_appearances.get_mut(&p.id) {
                        look.ambulance_dressings(self.inventory.catalog(), rng);
                    }
                }
            }
        }
        let body_key = scene.residents.iter().any(|r| matches!(r, Resident::CrashVictim { key: Some(_), .. }));
        let Ok(queue) = scene.publish(self, key, writes) else {
            for id in patients {
                self.zombie_appearances.remove(&id);
            }
            if let Some((_, actor)) = carrier {
                self.story_keys.remove(&actor);
            }
            return false;
        };
        self.reserve_trailer_family(&queue);
        if body_key || carrier.is_some() {
            self.road_key_issued.insert(layout.kind);
        }
        let mut lead = None;
        for (index, saved) in records.into_iter().enumerate() {
            self.vehicles.last_durable = saved.durable;
            self.vehicles.spawns.insert(saved.spawn.clone());
            let runtime = self
                .vehicles
                .add(saved, &mut self.inventory)
                .expect("preflighted road car");
            if index == 0 {
                lead = Some(runtime);
            }
            if Some(index) == layout.trailer {
                self.vehicles.live.get_mut(&runtime).unwrap().towed_by = lead;
            }
        }
        self.finish_outdoor(key, &queue)
            .map_err(|why| eprintln!("{key}: {why}"))
            .is_ok()
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use nec_game::fixtures::store_with_failure_injection;
    use std::path::Path;
    #[test]
    fn road_story_checks_the_whole_loaded_nav_zone() {
        let media = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
        let data = nec_game::GameData::load(&media, "Muldraugh, KY").unwrap();
        let path = std::env::temp_dir().join(format!(
            "necrod-road-zone-{}-{}.db",
            std::process::id(),
            std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()
        ));
        let open = || {
            let store = nec_persist::SqliteStore::open(&path).unwrap();
            let mut game = Game::new(data.inventory(Box::new(store), 19));
            game.set_world(data.world.clone());
            game
        };
        let mut game = open();
        game.load_foraging(Some(&media), &data.game_map, "", 19).unwrap();
        let bounds = [11512, 9603, 195, 6];
        let origin = (11524 / 8, 9606 / 8);
        game.positions.insert(1, (11666.5, 9606.5, 0.));
        assert!(game.road_zone_clear(bounds, origin).unwrap());
        let packet = [11666_i32, 9606, 0].map(i32::to_be_bytes).concat();
        game.on_constructed_zone(1, &packet);
        assert!(!game.road_zone_clear(bounds, origin).unwrap());
        drop(game);
        let mut game = open();
        assert!(!game.road_zone_clear(bounds, origin).unwrap());
        assert!(game.road_zone_clear([11545, 9690, 6, 506], (11548 / 8, 9820 / 8)).unwrap());

        let content = VehicleContent::load(&media, "Muldraugh, KY");
        let bridge = [12309, 6689, 14, 64];
        let dry = (1539, 837);
        assert!(content.roads(dry).iter().any(|r| r.zone_bounds() == bridge));
        let wet = data.world.chunk(1538, 840).unwrap();
        assert!(wet.squares.iter().any(|s| s.z == 0 && data.world.tiles().is_water_floor(&s.sprites)));
        assert!(game.road_zone_clear(bridge, dry).unwrap());
        let cell = (1538 / 8, 840 / 8);
        game.loaded_server_cells.insert(cell);
        assert!(!game.road_zone_clear(bridge, dry).unwrap());
        game.loaded_server_cells.remove(&cell);
        assert!(game.road_zone_clear(bridge, dry).unwrap());
        drop(game);
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn road_story_selection_and_atomic_retry() {
        let media = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
        let data = nec_game::GameData::load(&media, "Muldraugh, KY").unwrap();
        let content = Arc::new(VehicleContent::load(&media, "Muldraugh, KY"));
        let chunk = (11525 / 8, 9606 / 8);
        let road = content
            .roads(chunk)
            .iter()
            .find(|r| r.bounds == [11512, 9603, 195, 6])
            .unwrap();
        assert!(road.horizontal);
        assert_eq!(road.center(chunk, 7.), [11524., 9606.]);
        // Live 42.22.2 uses streets.xml, not the overlapping objects.lua Nav.
        assert!(!content.roads(chunk).iter().any(|r| r.bounds == [11509, 9603, 130, 7]));
        for (x, y, bounds) in [
            (11548, 9820, [11545, 9690, 6, 506]),
            (10592, 11700, [10585, 11197, 14, 512]),
        ] {
            assert!(content.roads((x / 8, y / 8)).iter().any(|r| r.bounds == bounds));
        }
        assert!(content.roads((12596 / 8, 1076 / 8)).is_empty());
        assert!(road.roll(chunk, 42, 1).is_none());
        let mut counts = [0; 3];
        let mut smashed = None;
        for seed in 0..1024 {
            let mut rng = road.roll(chunk, seed, 7).unwrap();
            let ctx = RoadContext {
                paved: true,
                municipal: content.profession_region(11524, 9606).is_some(),
                ..Default::default()
            };
            let kind = road.choose(ctx, &mut rng).unwrap();
            if !matches!(kind, RoadKind::CarCrash | RoadKind::BurntCar) {
                continue;
            }
            let scene = content
                .road_layout(kind, road, chunk, &mut rng)
                .unwrap()
                .cars;
            if scene.len() == 1 {
                counts[0] += 1;
                continue;
            }
            let a = scene[0].spawn.position;
            let b = scene[1].spawn.position;
            assert_eq!((a[0] - b[0]).abs(), 3.5);
            assert_eq!(a[1], b[1]);
            if scene[0].blood[0] == 100 {
                counts[1] += 1;
                assert_eq!(scene[1].blood[2] + scene[1].blood[3], 100);
                if scene[0].spawn.script.contains("SmashedFront") {
                    smashed = Some(seed);
                }
            } else {
                counts[2] += 1;
            }
        }
        assert!(counts.iter().all(|&n| n > 0), "{counts:?}");
        let seed = smashed.unwrap();
        let (store, fail) = store_with_failure_injection(Box::new(nec_persist::MemoryStore::new()));
        let mut game = Game::new(data.inventory(store, 123));
        game.set_world(data.world.clone());
        let rules = VehicleRules::default().overlay("VehicleStoryChance = 7,");
        game.set_vehicle_content(content.clone(), rules).unwrap();
        game.set_zombie_seed(seed);
        fail();
        assert!(!game.road_story(chunk));
        assert!(game.vehicles.live.is_empty());
        assert!(game
            .inventory
            .store()
            .meta_entries(RECORD_PREFIX)
            .unwrap()
            .is_empty());
        game.prepare_adjacent_roads(std::iter::once(chunk));
        assert!(game.vehicles.seeded_chunks.contains(&chunk));
        assert!(game.vehicles.loaded.is_empty());
        game.vehicle_chunk(1, chunk.0, chunk.1);
        assert!(game.vehicles.loaded[&1].contains(&chunk));
        assert_eq!(game.vehicles.live.len(), 2);
        assert!(game.vehicles.live.values().all(|v| !v.saved.alarms));
        let wreck = &game.vehicles.live[&1].saved;
        assert_eq!(wreck.engine_quality, 0);
        assert_eq!(wreck.parts["Engine"].condition, 0);
        if let Some(glove) = wreck.parts.get("GloveBox") {
            assert_eq!(glove.condition, 0);
            assert!(glove.item.is_none());
        }
        game.set_vehicle_content(content, rules).unwrap();
        assert!(game.road_story((chunk.0 + 2, chunk.1)));
        assert_eq!(
            game.inventory
                .store()
                .meta_entries(RECORD_PREFIX)
                .unwrap()
                .len(),
            2
        );
    }
}

#[cfg(test)]
mod checks;
