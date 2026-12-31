use super::*;
use RoadKind::*;
const CREWS: [&str; 7] = [
    "ConstructionWorker",
    "Police",
    "Fireman",
    "Ranger",
    "ConstructionWorker",
    "Postal",
    "Fossoil",
];
impl Game {
    pub(super) fn road_contents(
        &mut self,
        l: &RoadLayout,
        width: i32,
        cars: &mut [Saved],
        rng: &mut Rng,
    ) -> Result<(Outdoor, Option<(usize, i16)>), &'static str> {
        let mut scene = Outdoor::default();
        let enabled = self.sandbox.zombies.stock_options().0 != 6;
        let content = self.vehicles.content.clone();
        let pool = cars.first().map_or(&[][..], |v| {
            content.scripts[&v.script].zombie_types.as_slice()
        });
        let crew = |fallback: &'static str, rng: &mut Rng| {
            if pool.is_empty() {
                fallback
            } else {
                pool[rng.below(pool.len() as u32) as usize].as_str()
            }
        };
        let mut groups = Vec::new();
        let mut bodies = 0;
        let mut marks = 10;
        match l.kind {
            CarCrash if rng.below(10) < 4 => groups.push((0, 2 + rng.below(3), crew("", rng), 50)),
            AmbulanceCrash => {
                groups.push((0, 1 + rng.below(2), "AmbulanceDriver", 50));
                groups.push((0, 1 + rng.below(2), "HospitalPatient", 50));
            }
            PoliceBlockade | PoliceBlockadeShooting => {
                let shooting = l.kind == PoliceBlockadeShooting;
                for (i, car) in cars.iter_mut().take(2).enumerate() {
                    if rng.below(3) == 0 {
                        car.headlights = true;
                        car.lightbar = 2;
                    }
                    let types = &content.scripts[&car.script].zombie_types;
                    let outfit = if shooting && !types.iter().any(|t| t == "Police_SWAT") {
                        "PoliceRiot"
                    } else {
                        types
                            .get(rng.below(types.len() as u32) as usize)
                            .map(String::as_str)
                            .unwrap_or("Police")
                    };
                    groups.push((i, 2 + rng.below(2), outfit, if shooting { 0 } else { 50 }));
                }
                if shooting {
                    bodies = 7 + rng.below(8);
                    for (pos, sprite) in barricade(l, width) {
                        scene.prop(self, pos, sprite);
                    }
                }
            }
            BanditRoad => {
                groups.push((0, 3 + rng.below(3), "Bandit", 50));
                groups.push((1, 3 + rng.below(2), "", 50));
                bodies = 3 + rng.below(3);
                marks = 6;
            }
            CarCrashCorpse => {
                bodies = 1;
                marks = 35;
            }
            FlippedCrash | CrashHorde => {
                bodies = 2 + rng.below(2);
                if l.kind == CrashHorde {
                    groups.push((0, 12 + rng.below(8), "", 50));
                }
            }
            TrailerCrash if rng.below(10) < 4 => groups.push((0, 2 + rng.below(3), "", 50)),
            AnimalTrailerOnRoad if rng.below(100) < 80 => groups.push((0, 1, "Farmer", 50)),
            UtilityVehicle => {
                groups.push((
                    0,
                    2 + rng.below(3),
                    crew(CREWS[l.utility], rng),
                    if matches!(l.utility, 0 | 4) { 0 } else { 50 },
                ));
                // In 42.22.2 the spawner never stores vehicle1 for the
                // subsequent tool and trailer elements (see road_layout).
            }
            ConstructionSite => {
                groups.push((0, 2 + rng.below(3), crew("ConstructionWorker", rng), 0));
                groups.push((0, 1, "Foreman", 0));
                // Only the manhole rotates with the road. Stock then uses
                // the four adjacent grid squares, even on a diagonal street.
                let (x, y, z) = at(l.point(l.side * 1.5, 1.5));
                scene.prop(self, (x, y, z), "street_decoration_01_15");
                for (dx, dy) in [(1, 0), (-1, 0), (0, 1), (0, -1)] {
                    scene.prop(self, (x + dx, y + dy, z), "street_decoration_01_26");
                }
                let tools = [
                    "Base.PickAxe",
                    "Base.Shovel",
                    "Base.Shovel2",
                    "Base.Hammer",
                    "Base.LeadPipe",
                    "Base.PipeWrench",
                    "Base.Sledgehammer",
                    "Base.Sledgehammer2",
                ];
                for _ in 0..rng.below(3) {
                    scene.item(self, tool_offset(bag_site(l, rng)), tools[rng.below(8) as usize]);
                }
            }
            ChangingTire | DeadEnd | Plonkies | RichJerk => {
                // Only ChangingTire ties the wheel to the tool side.
                let right = if l.kind == ChangingTire { l.side > 0. } else { rng.below(2) == 0 };
                let part = if right {
                    "TireRearRight"
                } else {
                    "TireRearLeft"
                };
                if let Some(tire) = cars[0].parts.get_mut(part) {
                    if l.kind == ChangingTire {
                        tire.item = None;
                    } else {
                        tire.condition = 0;
                    }
                }
                match l.kind {
                    ChangingTire => {
                        groups.push((0, 2, "", 50));
                        let size = self.vehicles.content.scripts[&cars[0].script]
                            .parts
                            .iter()
                            .find(|p| p.name == part)
                            .and_then(|p| p.items.first())
                            .and_then(|n| n.chars().last())
                            .filter(char::is_ascii_digit)
                            .unwrap_or('1');
                        let tool = if rng.below(2) == 0 {
                            "Base.LugWrench"
                        } else {
                            "Base.TireIron"
                        };
                        for (i, name) in [
                            format!("Base.ModernTire{size}"),
                            format!("Base.OldTire{size}"),
                            tool.to_owned(),
                            "Base.Jack".into(),
                        ]
                        .iter()
                        .enumerate()
                        {
                            let (right, along) = [(0., 0.), (2., 0.), (0.8, -0.2), (1.2, 0.2)][i];
                            let pos = l.point(l.side * right, along).map(|p| {
                                p.floor() + p.fract().max(0.001)
                            });
                            let index = scene.edits.len();
                            scene.item(self, pos, name);
                            if i == 0 {
                                scene.stain(at(pos), rng.next_u64(), 10 + rng.below(10) as u8);
                            }
                            if i < 2 {
                                let Some(item) =
                                    scene.edits.get_mut(index).and_then(|e| e.insert.as_mut())
                                else {
                                    continue;
                                };
                                let info = self
                                    .inventory
                                    .catalog()
                                    .info(item.registry_id())
                                    .ok_or("missing story tire")?;
                                // InventoryItem.load clears the script maximum when absent.
                                let pressure = info.script.max_item_capacity;
                                item.set_max_capacity(pressure as i32)
                                    .ok_or("invalid story tire capacity")?;
                                if i == 0 {
                                    item.set_item_capacity(pressure)
                                        .ok_or("invalid replacement pressure")?;
                                }
                            }
                        }
                    }
                    Plonkies => {
                        groups.push((0, 1, "PlonkiesGuy", 0));
                        for _ in 0..2 + rng.below(3) {
                            let pos = bag_site(l, rng);
                            self.road_drop(&mut scene, pos, "Base.Plonkies", rng);
                        }
                    }
                    _ => {
                        let rich = l.kind == RichJerk;
                        if rich {
                            groups.push((
                                0,
                                1,
                                if rng.below(2) == 0 { "Classy" } else { "Gaudy" },
                                0,
                            ));
                        } else {
                            groups.push((0, 1 + rng.below(3), "Evacuee", 50));
                        }
                        for _ in 0..2 + rng.below(3) {
                            let pos = bag_site(l, rng);
                            self.road_clutter(&mut scene, pos, usize::from(rich), rng);
                            scene.stain(at(pos), rng.next_u64(), 10 + rng.below(10) as u8);
                        }
                        if rich || rng.below(4) == 0 {
                            let pos = bag_site(l, rng);
                            scene.stain(at(pos), rng.next_u64(), 10 + rng.below(10) as u8);
                            self.road_drop(
                                &mut scene,
                                pos,
                                if rich { "Base.Briefcase_Money" } else { "Base.FirstAidKit" },
                                rng,
                            );
                        }
                    }
                }
            }
            CarCrash
            | BurntCar
            | RegionalProfessionVehicle
            | CarCrashDeer
            | RoadKill
            | RoadKillSmall
            | AnimalOnRoad
            | TrailerCrash
            | AnimalTrailerOnRoad
            | HerdOnRoad => {}
        }
        if matches!(
            l.kind,
            CarCrashDeer
                | RoadKill
                | RoadKillSmall
                | AnimalOnRoad
                | HerdOnRoad
                | AnimalTrailerOnRoad
        ) {
            wildlife(&mut scene, l, cars, rng, |kind| self.road_young_type(kind));
            if l.kind == AnimalTrailerOnRoad {
                let (x, y, _) = at(l.point(0., 8.5));
                let mut occupied = HashSet::new();
                for resident in &mut scene.residents {
                    let Resident::Animal { at, .. } = resident else {
                        continue;
                    };
                    if let Some(site) = (0..20).find_map(|_| {
                        let spot = (
                            x + rng.below(10) as i32 - 5,
                            y + rng.below(10) as i32 - 5,
                            0,
                        );
                        (self.vermin_free(spot)
                            && cars.iter().all(|car| {
                                (car.position[0] - spot.0 as f32 - 0.5)
                                    .hypot(car.position[1] - spot.1 as f32 - 0.5)
                                    > 2.5
                            })
                            && occupied.insert(spot))
                        .then_some(spot)
                    }) {
                        *at = site;
                    }
                }
            }
        }
        if !enabled {
            return Ok((scene, None));
        }
        let world = self.map.clone().ok_or("missing road world")?;
        let mut carrier = None;
        for (car, n, outfit, female) in groups {
            let [x, y, _] = cars[car].position;
            let mut ids = Vec::new();
            for _ in 0..n {
                let site = (0..100).find_map(|_| {
                    let pos = (
                        x as i32 + rng.below(8) as i32 - 4,
                        y as i32 + rng.below(8) as i32 - 4,
                        0,
                    );
                    let sq = world.square(pos.0, pos.1, 0)?;
                    (world.tiles().is_walkable_floor(&sq.sprites)
                        && !self.vehicle_intersects_square(pos)
                        && cars.iter().all(|v| {
                            (v.position[0] - pos.0 as f32 - 0.5)
                                .hypot(v.position[1] - pos.1 as f32 - 0.5)
                                > 1.5
                        }))
                    .then_some(pos)
                });
                if let Some(site) = site {
                    ids.push(scene.actor(self, site, outfit, female, rng)?);
                }
            }
            if car == 0 {
                scene.lead_crew = scene.packets.len();
            }
            if carrier.is_none()
                && !ids.is_empty()
                && !self.road_key_issued.contains(&l.kind)
                && !content.scripts[&cars[car].script].never_spawn_key
                && l.kind != CrashHorde
            {
                carrier = Some((car, ids[rng.below(ids.len() as u32) as usize]));
            }
        }
        // In both flipped stories the first group becomes corpses before
        // the horde is spawned. Its deferred car key belongs in that group.
        let victims = matches!(l.kind, CrashHorde | FlippedCrash);
        let victim_key = (victims
            && !self.road_key_issued.contains(&l.kind)
            && !content.scripts[&cars[0].script].never_spawn_key)
            .then(|| rng.below(bodies));
        let victim_outfit = if l.kind == CrashHorde {
            crew("", rng)
        } else {
            ""
        };
        let wreck = victims.then(|| {
            let car = &cars[0];
            Live::new(0, car.clone(), &content.scripts[&car.script])
        });
        for index in 0..bodies {
            let origin = if let Some(wreck) = &wreck {
                // Both flipped stories kill a freshly spawned zombie. The
                // square draw is world-aligned even on a diagonal street.
                let [cx, cy, z] = wreck.tile();
                let script = &content.scripts[&cars[0].script];
                let Some((x, y, _)) = (0..100).find_map(|_| {
                    let pos = (cx + rng.below(8) as i32 - 4, cy + rng.below(8) as i32 - 4, z);
                    let sq = world.square(pos.0, pos.1, z)?;
                    (!world.tiles().is_water_floor(&sq.sprites)
                        && !self.vehicle_intersects_square(pos)
                        && !wreck.intersects_square(script, pos))
                    .then_some(pos)
                }) else {
                    continue;
                };
                [
                    x as f32 + rng.below(1000) as f32 / 1000.,
                    y as f32 + rng.below(1000) as f32 / 1000.,
                ]
            } else {
                let (x, y) = match l.kind {
                    PoliceBlockadeShooting => (
                        jitter(width as f32 / 2. - 1., rng),
                        l.side * (5. + blockade_stagger(width) + rng.below(3) as f32),
                    ),
                    BanditRoad => (jitter(3., rng), jitter(3., rng) - 1.5),
                    CarCrashCorpse => (0., -1.5 - rng.below(3) as f32),
                    _ => (jitter(4., rng), jitter(4., rng)),
                };
                l.point(x, y)
            };
            let burnt = cars[0].script.to_lowercase().contains("burnt");
            let seed = rng.next_u64();
            if matches!(l.kind, CrashHorde | FlippedCrash) {
                scene.stain(at(origin), seed, 10 + rng.below(10) as u8);
            } else {
                let [a, b, _] = cars[0].position;
                let [dx, dy] = [origin[0] - a, origin[1] - b];
                let direction = match l.kind {
                    PoliceBlockadeShooting if l.axis.cos().abs() > 0.7 => dy.atan2(0.),
                    PoliceBlockadeShooting => 0_f32.atan2(dx),
                    BanditRoad => dy.atan2(dx),
                    _ => l.axis + std::f32::consts::FRAC_PI_2,
                };
                scene.residents.push(Resident::RoadTrail {
                    origin,
                    direction,
                    seed,
                    count: if l.kind == PoliceBlockadeShooting {
                        5
                    } else {
                        15
                    },
                });
            }
            if victims && !burnt {
                let outfit = self.live_population.table.id(
                    victim_outfit,
                    rng.below(2) == 0,
                    nec_game::outfit_table::pick_variant(rng),
                );
                scene.residents.push(Resident::CrashVictim {
                    at: at(origin),
                    offset: origin.map(f32::fract),
                    seed: rng.next_u64(),
                    outfit,
                    key: (victim_key == Some(index)).then_some(cars[0].key_id),
                    style: (victim_key == Some(index)).then(|| self.vehicle_key_style(&cars[0])),
                });
                continue;
            }
            // Keep the spawned pose for burnt victims and unaligned float placements.
            // Save the draw alongside the resident so retries keep the same pose.
            let pose = match l.kind {
                FlippedCrash | CrashHorde => Some((rng.below(8) as f32 * std::f32::consts::FRAC_PI_4, 0)),
                PoliceBlockadeShooting => Some((rng.below(8) as f32 * std::f32::consts::FRAC_PI_4, 10)),
                CarCrashCorpse => Some((l.axis + std::f32::consts::FRAC_PI_2, 30)),
                BanditRoad => Some((rng.below(1 << 24) as f32 / (1 << 24) as f32 * std::f32::consts::TAU, 0)),
                _ => None,
            };
            scene.residents.push(Resident::Body {
                at: at(origin),
                pose: pose.map(|(angle, crawler_chance)| crate::game::outdoor::RoadPose {
                    offset: origin.map(f32::fract),
                    angle: angle.rem_euclid(std::f32::consts::TAU),
                    crawler_chance,
                }),
                seed: rng.next_u64(),
                burnt,
                marks,
            });
        }
        Ok((scene, carrier))
    }
    pub(super) fn road_trailer_cargo(
        &mut self,
        car: &mut Saved,
        scene: &Outdoor,
        rng: &mut Rng,
        writes: &mut Vec<StoreWrite>,
    ) -> Result<(), &'static str> {
        let content = self.vehicles.content.clone();
        let script = &content.scripts[&car.script];
        if let Some(door) = car.parts.get_mut("TrunkDoorOpened") {
            door.door_open = rng.below(3) == 0;
        }
        for part in &script.parts {
            let (item, count) = match part.name.as_str() {
                "TrailerAnimalFood" => match rng.below(3) {
                    0 => ("Base.AnimalFeedBag", 2 + rng.below(3)),
                    1 => ("Base.HayTuft", 15 + rng.below(35)),
                    _ => ("Base.GrassTuft", 15 + rng.below(35)),
                },
                "TrailerAnimalEggs" => {
                    let Some(egg) = scene.residents.iter().find_map(|r| match r {
                        Resident::TrailerAnimal { animal, trailer, .. } if *trailer == car.durable => {
                            self.trailer_layer(animal)
                        }
                        _ => None,
                    }) else {
                        continue;
                    };
                    (egg, 3 + rng.below(7))
                }
                _ => continue,
            };
            let Some((kind, _)) = &part.container else {
                continue;
            };
            let state = car
                .parts
                .get_mut(&part.name)
                .ok_or("missing trailer storage")?;
            state.initialize_storage(&self.inventory, part);
            let capacity = state
                .storage_capacity(part)
                .ok_or("missing trailer capacity")?;
            let key = Key::Meta(format!(
                "m8:vehicle-container:{}:{}",
                car.durable, part.name
            ));
            let existing = writes.iter().position(|write| write.key == key);
            let mut data = match existing.and_then(|i| writes[i].value.as_deref()) {
                Some(bytes) => {
                    ItemContainerData::decode(bytes).map_err(|_| "invalid trailer cargo")?
                }
                None => ItemContainerData::new(kind, capacity),
            };
            data.explored = true;
            let registry = self
                .inventory
                .catalog()
                .lookup(item)
                .ok_or("unknown road cargo")?;
            for _ in 0..count {
                let id = self.inventory.allocate_container_id();
                let mut record = self.inventory.build_item(registry, id).ok_or("invalid road cargo")?;
                if part.name == "TrailerAnimalEggs" {
                    record = self.road_egg(record, &scene.residents, rng)?;
                }
                data.items.push(record);
            }
            let write = StoreWrite::put(key, data.encode());
            if let Some(i) = existing {
                writes[i] = write;
            } else {
                writes.push(write);
            }
        }
        Ok(())
    }

    fn road_clutter(&mut self, scene: &mut Outdoor, pos: [f32; 2], idx: usize, rng: &mut Rng) {
        let pool = &self.clutter.roadside[idx];
        if let Some(name) = pool.get(rng.below(pool.len() as u32) as usize).cloned() {
            self.road_drop(scene, pos, &name, rng);
        }
    }

    fn road_drop(&mut self, scene: &mut Outdoor, pos: [f32; 2], name: &str, rng: &mut Rng) {
        // addItemOnGround uses the element square, not its fractional offset.
        let pos = pos.map(|v| v.floor() + 0.2 + rng.below(6000) as f32 / 10000.);
        if !self.inventory.story_item_allowed(&self.sandbox, name) {
            return;
        }
        // ItemSpawner fills once, then DeadEnd and RichJerk explicitly roll
        // the container distribution again against the remaining capacity.
        let inventory = &mut self.inventory;
        if inventory.catalog().lookup(name).and_then(|id| inventory.catalog().info(id))
            .is_some_and(|info| info.script.kind == "container")
        {
            let id = inventory.allocate_container_id();
            if let Some(item) = inventory.story_prop(name, id).filter(|item| item.bag().is_some()) {
                scene.bag_fills.insert(id, nec_game::inventory::SceneBag::Double([pos[0], pos[1], 0.]));
                scene.floor_record(pos, item);
                return;
            }
        }
        scene.item(self, pos, name);
    }
}

fn tool_offset(pos: [f32; 2]) -> [f32; 2] {
    pos.map(|v| v.max(v.floor() + 0.001))
}
// RVSPoliceBlockadeShooting offsets both the barrier and the victims by
// the longitudinal stagger of the vehicles on narrower roads.
fn blockade_stagger(width: i32) -> f32 {
    if width < 10 { 1. } else { 0. }
}

fn barricade(l: &RoadLayout, width: i32) -> impl Iterator<Item = ((i32, i32, i32), &'static str)> {
    let [x, y] = l.point(0., l.side * (2.5 + blockade_stagger(width)));
    // Stock floors the lower edge once and advances in world coordinates.
    // The shooting variant is only eligible on rectangular streets.
    let horizontal = l.axis.sin().abs() > 0.7;
    let half = width as f32 / 2.;
    let (a, b, _) = if horizontal { at([x, y - half]) } else { at([x - half, y]) };
    (0..width).map(move |i| {
        let pos = if horizontal { (a, b + i, 0) } else { (a + i, b, 0) };
        let sprite = if i == 0 || i == width - 1 {
            "street_decoration_01_26"
        } else if horizontal {
            "construction_01_9"
        } else {
            "construction_01_8"
        };
        (pos, sprite)
    })
}

#[test]
fn road_story_barricade_span_and_offset_follow_street_width() {
    use std::f32::consts::{FRAC_PI_2, PI};
    for width in 8..=14 {
        for axis in [0., FRAC_PI_2, PI, 3. * FRAC_PI_2] {
            for side in [-1., 1.] {
                let horizontal = axis == FRAC_PI_2 || axis == 3. * FRAC_PI_2;
                let mid = 100. + width as f32 / 2.;
                let layout = RoadLayout {
                    kind: PoliceBlockadeShooting,
                    center: if horizontal { [204., mid] } else { [mid, 204.] },
                    axis, side, cars: vec![], utility: 0, trailer: None, unique: None,
                };
                let positive = (axis == 0. || axis == 3. * FRAC_PI_2) == (side > 0.);
                let line = match (width < 10, positive) {
                    (true, true) => 207,
                    (true, false) => 200,
                    (false, true) => 206,
                    (false, false) => 201,
                };
                let row: Vec<_> = barricade(&layout, width).collect();
                assert_eq!(row.len(), width as usize);
                for (i, (pos, sprite)) in row.into_iter().enumerate() {
                    let v = 100 + i as i32;
                    assert_eq!(pos, if horizontal { (line, v, 0) } else { (v, line, 0) });
                    assert_eq!(sprite, if v == 100 || v == 99 + width {
                        "street_decoration_01_26"
                    } else if horizontal { "construction_01_9" } else { "construction_01_8" });
                }
            }
        }
    }
}

fn jitter(max: f32, rng: &mut Rng) -> f32 {
    max * (rng.below(2000) as f32 / 1000. - 1.)
}
fn bag_site(l: &RoadLayout, rng: &mut Rng) -> [f32; 2] {
    l.point(l.side * (1.5 + jitter(1.5, rng)), -1.5 + jitter(0.8, rng))
}
#[cfg(test)]
#[test]
fn road_story_double_bag_draws_ignore_the_pending_car() {
    use nec_game::loot::LootTables;
    let media = nec_game::find_media_dir().unwrap();
    let mut data = nec_game::GameData::load(&media, "Muldraugh, KY").unwrap();
    data.loot = LootTables::parse(
        "local distributionTable = { Briefcase = { rolls = 1, items = { 'CarKey', 10000, 'Pen', 10000 },
        junk = { rolls = 1, items = { 'Pencil', 10000 } } } }", "");
    let content = Arc::new(VehicleContent::load(&media, "Muldraugh, KY"));
    let mut game = Game::new(data.inventory(Box::new(nec_persist::MemoryStore::new()), 4242));
    game.set_world(data.world.clone());
    game.set_vehicle_content(content.clone(), VehicleRules::default()).unwrap();
    game.positions.insert(1, (10639., 10267., 0.));
    let spawn = Spawn { script: "Base.CarNormal".into(), key: "pending".into(),
        position: [10640., 10268., 0.], facing_east: true };
    let car = sample(&spawn, 1, &content.scripts[&spawn.script], &mut game.inventory, VehicleRules::default(), None);
    let lock = car.key_id;
    for loaded in [false, true] {
        let mut scene = Outdoor::default();
        let mut writes = if loaded { vec![] } else { vec![car.write().unwrap()] };
        game.road_drop(&mut scene,[10639.,10267.],"Base.Briefcase",&mut Rng::new(1));
        let claims = game.stage_scene_bags(&mut scene.edits,&scene.bag_fills,&mut writes).unwrap();
        assert_eq!(claims.len(),usize::from(loaded));
        let items = scene.edits[0].insert.as_ref().unwrap().bag().unwrap().contents.items;
        for kind in ["Base.Pen", "Base.Pencil"] {
            let reg = game.inventory.catalog().lookup(kind).unwrap();
            assert_eq!(items.iter().filter(|i|i.registry_id()==reg).count(),2);
        }
        assert_eq!(items.len(),4+usize::from(loaded));
        assert_eq!(items.iter().filter(|i|i.key().is_some_and(|k|k.key_id==lock)).count(),usize::from(loaded));
        if !loaded {
            game.vehicles.add(car.clone(), &mut game.inventory).unwrap();
        }
    }
}

#[cfg(test)]
#[test]
fn road_story_animal_draws_follow_stock_pools() {
    for (kind, pool_size) in [
        (AnimalOnRoad, 10),
        (HerdOnRoad, 10),
        (RoadKill, 5),
        (RoadKillSmall, 4),
        (CarCrashDeer, 1),
        (AnimalTrailerOnRoad, 14),
    ] {
        let layout = RoadLayout {
            kind,
            cars: Vec::new(),
            center: [50., 50.],
            axis: 0.,
            side: 1.,
            utility: 0,
            trailer: None,
            unique: None,
        };
        let mut breeds = HashSet::new();
        let mut empty = 0;
        let mut males = 0;
        for seed in 0..4096 {
            let mut scene = Outdoor::default();
            wildlife(&mut scene, &layout, &[], &mut Rng::new(seed), |_| None);
            let animals = scene
                .residents
                .iter()
                .filter_map(|row| match row {
                    Resident::Animal {
                        kind, breed, dead, ..
                    } => Some((kind.as_str(), breed.as_str(), *dead)),
                    _ => None,
                })
                .collect::<Vec<_>>();
            if animals.is_empty() {
                assert_eq!(kind, RoadKillSmall);
                assert!(scene.residents.is_empty());
                empty += 1;
                continue;
            }
            let (first, breed, dead) = animals[0];
            breeds.insert(breed.to_owned());
            assert!(animals.iter().all(|a| a.1 == breed));
            assert_eq!(
                dead,
                matches!(kind, RoadKill | RoadKillSmall | CarCrashDeer)
            );
            let male = matches!(
                first,
                "bull" | "boar" | "ram" | "cockerel" | "gobblers" | "rabbuck" | "buck"
            );
            males += usize::from(male);
            match kind {
                HerdOnRoad => {
                    assert!(male && (2..=6).contains(&animals.len()));
                    assert!(animals[1..]
                        .iter()
                        .all(|a| matches!(a.0, "cow" | "sow" | "ewe" | "hen")));
                }
                AnimalTrailerOnRoad => {
                    let (rest, sizes) = match first {
                        "bull" => ("cow", 1..2),
                        "ram" => ("ewe", 2..4),
                        "boar" => ("sow", 2..4),
                        "gobblers" => ("turkeyhen", 3..6),
                        "cockerel" => ("hen", 3..10),
                        "rabdoe" => ("rabbuck", 3..10),
                        _ => panic!("{first}"),
                    };
                    assert!(sizes.contains(&animals.len()));
                    assert!(animals[1..].iter().all(|a| a.0 == rest));
                }
                RoadKill => assert!(matches!(first, "bull" | "cow" | "boar" | "sow")),
                _ => assert_eq!(animals.len(), 1),
            }
        }
        assert_eq!(breeds.len(), pool_size, "{kind:?}");
        if kind == RoadKillSmall {
            assert!((700..950).contains(&empty));
        }
        if matches!(kind, AnimalOnRoad | RoadKill) {
            assert!((700..950).contains(&males));
        }
    }
}

pub(super) fn wildlife<'a>(
    scene: &mut Outdoor,
    l: &RoadLayout,
    cars: &[Saved],
    rng: &mut Rng,
    young: impl Fn(&str) -> Option<&'a str>,
) {
    let livestock = [
        ("cockerel", "hen", "rhodeisland"),
        ("cockerel", "hen", "leghorn"),
        ("bull", "cow", "angus"),
        ("bull", "cow", "simmental"),
        ("bull", "cow", "holstein"),
        ("boar", "sow", "landrace"),
        ("boar", "sow", "largeblack"),
        ("ram", "ewe", "suffolk"),
        ("ram", "ewe", "rambouillet"),
        ("ram", "ewe", "friesian"),
    ];
    let (male, female, breed) = match l.kind {
        CarCrashDeer => ("buck", "doe", "whitetailed"),
        RoadKillSmall => match rng.below(5) {
            0 => ("rabbuck", "rabdoe", "appalachian"),
            1 => ("rabbuck", "rabdoe", "cottontail"),
            2 => ("rabbuck", "rabdoe", "swamp"),
            // Stock offers grey, but neither sex map resolves it. The
            // dedicated handler skips the body and trail without a reroll.
            3 => return,
            _ => ("gobblers", "turkeyhen", "meleagris"),
        },
        AnimalTrailerOnRoad => match rng.below(6) {
            0 => livestock[2 + rng.below(3) as usize],
            1 => livestock[7 + rng.below(3) as usize],
            2 => livestock[5 + rng.below(2) as usize],
            3 => livestock[rng.below(2) as usize],
            4 => ("gobblers", "turkeyhen", "meleagris"),
            // RVSAnimalTrailerOnRoad puts the doe in the first slot.
            _ => (
                "rabdoe",
                "rabbuck",
                ["swamp", "appalachian", "cottontail"][rng.below(3) as usize],
            ),
        },
        // RVSRoadKill.getBreeds omits sheep even though its type map has them.
        RoadKill => livestock[2 + rng.below(5) as usize],
        AnimalOnRoad | HerdOnRoad => livestock[rng.below(10) as usize],
        _ => return,
    };
    let dead = matches!(l.kind, CarCrashDeer | RoadKill | RoadKillSmall);
    let count = match l.kind {
        HerdOnRoad => 2 + rng.below(5),
        AnimalTrailerOnRoad => match male {
            "bull" => 1,
            "ram" | "boar" => 2 + rng.below(2),
            "gobblers" => 3 + rng.below(3),
            _ => 3 + rng.below(7),
        },
        _ => 1,
    };
    let first_male = match l.kind {
        AnimalTrailerOnRoad | HerdOnRoad => true,
        AnimalOnRoad | RoadKill => rng.below(5) == 0,
        _ => rng.below(2) == 0,
    };
    // Stock decrements the remaining adult budget for each newborn.
    // A birth on the final iteration can take the total one over the draw.
    let mut budget = count;
    for i in 0..count {
        if i >= budget {
            break;
        }
        let kind = if i == 0 && first_male { male } else { female };
        let p = if dead {
            l.point(0., -1.5 - rng.below(3) as f32)
        } else if let Some(idx) = l.trailer {
            let [x, y, _] = cars[idx].position;
            [x, y]
        } else if i == 0 {
            l.center
        } else {
            l.point(jitter(2., rng), jitter(2., rng))
        };
        if dead {
            scene.residents.push(Resident::RoadTrail {
                origin: p,
                direction: l.axis + std::f32::consts::FRAC_PI_2,
                seed: rng.next_u64(),
                count: if l.kind == RoadKillSmall { 1 } else { 15 },
            });
        }
        scene.residents.push(Resident::Animal {
            at: at(p),
            kind: kind.into(),
            breed: breed.into(),
            seed: rng.next_u64(),
            dead,
            trailer: l.trailer.map(|idx| cars[idx].durable),
            tied: None,
        });
        if i > 0 && l.kind == AnimalTrailerOnRoad && rng.below(6) == 0 {
            if let Some(child) = young(kind) {
                scene.residents.push(Resident::Animal {
                    at: at(p),
                    kind: child.into(),
                    breed: breed.into(),
                    seed: rng.next_u64(),
                    dead: false,
                    trailer: l.trailer.map(|idx| cars[idx].durable),
                    tied: None,
                });
                budget -= 1;
            }
        }
    }
}
