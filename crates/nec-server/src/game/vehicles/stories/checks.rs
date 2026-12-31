use super::*;
use RoadKind::*;
#[test]
fn road_story_gas_uses_chance_fill_level_and_shared_survivor_state() {
    let mut rng = Rng::new(47);
    let mut rules = VehicleRules::default();
    for level in 1..=6 {
        rules.gas = level;
        for chance in 1..=3 {
            rules.chance_has_gas = chance;
            let mut filled = 0;
            for _ in 0..1000 {
                let fuel = road_fuel(rules, 60., false, &mut rng);
                if fuel > 0. {
                    filled += 1;
                    assert!(fuel >= [0.,1.,1.,3.,5.,8.,3.][level as usize]);
                    assert!(fuel < [0.,12.,15.,30.,60.,60.,30.][level as usize]);
                }
                assert!((40.0..60.0).contains(&road_fuel(rules, 60., true, &mut rng)));
            }
            assert!((filled - [0i32,210,460,960][chance as usize]).abs() < 65);
        }
    }
    rules.easy = true;
    assert_eq!(road_fuel(rules, 60., false, &mut rng), 60.);
}

#[test]
fn road_story_all_registered_scenes_publish_with_completed_markers() {
    let media = nec_game::find_media_dir().unwrap();
    let data = nec_game::GameData::load(&media, "Muldraugh, KY").unwrap();
    let content = Arc::new(VehicleContent::load(&media, "Muldraugh, KY"));
    let chunk = (11525 / 8, 9606 / 8);
    let mut road = content
        .roads(chunk)
        .iter()
        .find(|r| r.bounds == [11512, 9603, 195, 6])
        .unwrap()
        .clone();
    // Use a wider rectangle to cover the full registration set on one map.
    road.bounds[3] = 8;
    let mut kinds = HashSet::new();
    for day in [30., 60.] {
        let ctx = RoadContext {
            day,
            paved: true,
            municipal: true,
            farm: true,
            vegetation: true,
            town: false,
        };
        for (kind, _) in road.candidates(ctx) {
            if !kinds.insert(kind) {
                continue;
            }
            let path = std::env::temp_dir().join(format!(
                "necrod-road-{kind:?}-{}-{}.db",
                std::process::id(),
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap()
                    .as_nanos()
            ));
            let open = || {
                let store = nec_persist::SqliteStore::open(&path).unwrap();
                let mut game = Game::new(data.inventory(Box::new(store), 523));
                game.key_names = data.key_names.clone();
                game.set_world(data.world.clone());
                game.set_outfits(data.outfit_items.clone(), data.population.table.clone());
                game.live_population = Arc::new(data.population.clone());
                game.clutter = crate::game::story_clutter::Clutter::load(&media).unwrap();
                game.set_vehicle_content(content.clone(), VehicleRules::default())
                    .unwrap();
                if matches!(
                    kind,
                    CarCrashDeer
                        | HerdOnRoad
                        | AnimalTrailerOnRoad
                        | AnimalOnRoad
                        | RoadKill
                        | RoadKillSmall
                ) {
                    game.load_animals(
                        Some(&media),
                        "Muldraugh, KY",
                        crate::game::animals::AnimalRules::default(),
                    )
                    .unwrap();
                }
                game
            };
            let mut game = open();
            let mut road = road.clone();
            let mut rng = Rng::new(8274);
            if kind == ConstructionSite {
                road.bounds[3] = 6;
                // Pick the south-side manhole so its south cone crosses y=9608.
                let seed = (1..=64).find(|&seed| {
                    let l = content.road_layout(kind, &road, chunk, &mut Rng::new(seed)).unwrap();
                    at(l.point(1.5 * l.side, 1.5)) == (11522, 9607, 0)
                }).unwrap();
                rng = Rng::new(seed);
                for actor in 1..=3 {
                    game.positions.insert(actor, (11524., 9606., 0.));
                }
                game.animal_chunk(1, chunk.0, chunk.1);
                game.animal_chunk(2, chunk.0, chunk.1 + 1);
                // Peer 3 is nearby but has yet to receive a baseline.
                game.outbox.clear();
            }
            let layout = content
                .road_layout(kind, &road, chunk, &mut rng)
                .unwrap_or_else(|| panic!("no layout for {kind:?}"));
            let (origin, axis, side) = (layout.center, layout.axis, layout.side);
            let n = layout.cars.len();
            let trailer = layout.trailer;
            assert!(
                game.commit_road_story(&road.key, road.width(), layout, &mut rng),
                "{kind:?}"
            );
            assert_eq!(game.vehicles.live.len(), n, "{kind:?}");
            assert_eq!(
                game.inventory
                    .store()
                    .try_meta(&road.key)
                    .unwrap()
                    .as_deref(),
                Some(&b"[]"[..]),
                "{kind:?}"
            );
            if let Some(i) = trailer {
                assert_eq!(game.vehicles.live[&(i as i16 + 1)].towed_by, Some(1));
                game.set_vehicle_content(content.clone(), VehicleRules::default())
                    .unwrap();
                assert_eq!(game.vehicles.live[&(i as i16 + 1)].towed_by, Some(1));
            }
            if matches!(kind, AnimalOnRoad | HerdOnRoad) {
                assert!(
                    game.sensor_animal_positions().count()
                        >= if kind == HerdOnRoad { 2 } else { 1 }
                );
            }
            if kind == ChangingTire {
                let mut tires = (0, 0);
                let mut placed = 0;
                let mut marks = 0;
                for x in chunk.0 - 1..=chunk.0 + 1 {
                    for y in chunk.1 - 1..=chunk.1 + 1 {
                        marks += game.floor_blood_splats(x, y).len();
                        for ((sx, sy, _), items) in game.inventory.floor_items_in_chunk(x, y) {
                            for it in items {
                                let item = it.record;
                                let info =
                                    game.inventory.catalog().info(item.registry_id()).unwrap();
                                let (right, along) = match info.full_type.as_ref() {
                                    "Base.LugWrench" | "Base.TireIron" => (0.8, -0.2),
                                    "Base.Jack" => (1.2, 0.2),
                                    name if name.starts_with("Base.ModernTire") => (0., 0.),
                                    name if name.starts_with("Base.OldTire") => (2., 0.),
                                    _ => continue,
                                };
                                let dx = (x * 8 + i32::from(sx)) as f32 + it.offset.0 - origin[0];
                                let dy = (y * 8 + i32::from(sy)) as f32 + it.offset.1 - origin[1];
                                let (s, c) = axis.sin_cos();
                                assert!((dx * c + dy * s - side * right).abs() < 0.003);
                                assert!((-dx * s + dy * c - along).abs() < 0.003);
                                assert!(it.offset.0 > 0. && it.offset.1 > 0.);
                                placed += 1;
                                if info.full_type.starts_with("Base.ModernTire")
                                    || info.full_type.starts_with("Base.OldTire")
                                {
                                    assert_eq!(
                                        item.base_fields().unwrap().max_capacity,
                                        Some(info.script.max_item_capacity as i32)
                                    );
                                }
                                if info.full_type.starts_with("Base.ModernTire") {
                                    assert!(info.script.max_item_capacity > 0.);
                                    assert_eq!(
                                        item.base_fields().unwrap().item_capacity,
                                        Some(info.script.max_item_capacity)
                                    );
                                    tires.0 += 1;
                                } else if info.full_type.starts_with("Base.OldTire") {
                                    assert_eq!(item.condition(), Some(0));
                                    tires.1 += 1;
                                }
                            }
                        }
                    }
                }
                assert_eq!(placed, 4);
                assert_eq!(tires, (1, 1));
                assert!((1..20).contains(&marks));
                let parts = &game.vehicles.live[&1].saved.parts;
                assert_eq!(
                    ["TireRearRight", "TireRearLeft"]
                        .iter()
                        .filter(|&&id| parts[id].item.is_none())
                        .count(),
                    1
                );
            }
            if kind == UtilityVehicle {
                assert_eq!(game.vehicles.live.len(), 1);
                for x in chunk.0 - 1..=chunk.0 + 1 {
                    for y in chunk.1 - 1..=chunk.1 + 1 {
                        for (_, items) in game.inventory.floor_items_in_chunk(x, y) {
                            for it in items {
                                assert!(it.record.key().is_some() || it.record.bag().is_some());
                            }
                        }
                    }
                }
            }
            if matches!(kind, RichJerk | DeadEnd | Plonkies) {
                let mut count = 0;
                let mut money = false;
                for x in chunk.0 - 1..=chunk.0 + 1 {
                    for y in chunk.1 - 1..=chunk.1 + 1 {
                        for (_, items) in game.inventory.floor_items_in_chunk(x, y) {
                            for it in items {
                                let item = &it.record;
                                let name = &game.inventory.catalog().info(item.registry_id()).unwrap().full_type;
                                if item.key().is_some() || name.contains("KeyRing") { continue; }
                                for offset in [it.offset.0, it.offset.1] {
                                    assert!((0.199..=0.801).contains(&offset), "{kind:?} {name} {offset}");
                                }
                                if name == "Base.Briefcase_Money" {
                                    let bag = item.bag().unwrap();
                                    assert!(!bag.contents.items.is_empty());
                                    let ids: HashSet<_> = bag.contents.items.iter().map(|i| i.id()).collect();
                                    assert_eq!(ids.len(), bag.contents.items.len());
                                    money = true;
                                }
                                count += 1;
                            }
                        }
                    }
                }
                assert_eq!(money, kind == RichJerk);
                assert!((2..=5).contains(&count), "{kind:?} {count}");
                let parts = &game.vehicles.live[&1].saved.parts;
                assert!(!game.vehicles.live[&1].saved.rusty);
                assert_eq!(parts["GasTank"].fuel, Some(0.));
                assert!(parts.values().any(|p| (35..70).contains(&p.condition)));
                assert_eq!(parts.values().filter(|p| p.condition == 0).count(), 1);
                assert!(
                    ["TireRearRight", "TireRearLeft"]
                        .iter()
                        .any(|&name| game.vehicles.live[&1]
                            .saved
                            .parts
                            .get(name)
                            .is_some_and(|p| p.condition == 0)),
                    "{kind:?}"
                );
            }
            for vehicle in game.vehicles.live.values() {
                for (id, part) in &vehicle.saved.parts {
                    if let Some(item) = installed_item(part) {
                        assert_eq!(item.condition(), Some(part.condition as u8), "{kind:?} {id}");
                    }
                }
            }
            let lead_carriers = |g: &Game| {
                let key_id = g.vehicles.live[&1].saved.key_id;
                g.story_keys.iter().flat_map(|(&actor, items)| {
                    items.iter().filter_map(move |item| {
                        item.key().filter(|k| k.key_id == key_id).map(|_| actor)
                    })
                }).collect::<Vec<_>>()
            };
            if matches!(
                kind,
                PoliceBlockade
                    | PoliceBlockadeShooting
                    | BanditRoad
                    | AmbulanceCrash
                    | UtilityVehicle
                    | ConstructionSite
                    | Plonkies
                    | DeadEnd
                    | RichJerk
                    | ChangingTire
            ) {
                assert_eq!(lead_carriers(&game).len(), 1, "{kind:?}");
            }
            if matches!(kind, AnimalTrailerOnRoad | TrailerCrash) {
                assert_eq!(lead_carriers(&game).len(), usize::from(!game.zombies.is_empty()));
            }
            let snapshot = |g: &Game| {
                let mut sites = Vec::new();
                for x in chunk.0 - 2..=chunk.0 + 2 {
                    for y in chunk.1 - 2..=chunk.1 + 2 {
                        let bodies = g
                            .inventory
                            .store()
                            .corpses_in_chunk(x, y)
                            .into_iter()
                            .map(|r| (r.square, r.appearance, r.inventory))
                            .collect::<Vec<_>>();
                        sites.push((
                            g.floor_blood_splats(x, y),
                            g.inventory.floor_items_in_chunk(x, y),
                            bodies,
                        ));
                    }
                }
                sites
            };
            let expected = snapshot(&game);
            if matches!(kind, CarCrashCorpse | BanditRoad | PoliceBlockadeShooting | FlippedCrash | CrashHorde) {
                let mut count = 0;
                let mut fractional = false;
                for (_, appearance, _) in expected.iter().flat_map(|(_, _, bodies)| bodies) {
                    let body = nec_proto::lifecycle::DeadBody::saved_human(appearance).unwrap().unwrap();
                    let [x, y, _] = body.position;
                    fractional |= x.fract() != 0. || y.fract() != 0.;
                    let (dx, dy) = (x - origin[0], y - origin[1]);
                    let (s, c) = axis.sin_cos();
                    let across = dx * c + dy * s;
                    let along = -dx * s + dy * c;
                    match kind {
                        FlippedCrash | CrashHorde => {
                            let wreck = &game.vehicles.live[&1];
                            let [cx, cy, z] = wreck.tile();
                            let site = (x.floor() as i32, y.floor() as i32, z);
                            assert!((cx - 4..cx + 4).contains(&site.0));
                            assert!((cy - 4..cy + 4).contains(&site.1));
                            assert!(!wreck.intersects_square(&content.scripts[&wreck.saved.script], site));
                            assert!((body.angle * 4.).sin().abs() < 0.001);
                        }
                        CarCrashCorpse => {
                            assert!(across.abs() < 0.002 && (-3.501..=-1.499).contains(&along));
                            assert!((body.angle - axis - std::f32::consts::FRAC_PI_2).cos() > 0.999);
                        }
                        BanditRoad => assert!(across.abs() <= 3.001 && (-4.501..1.501).contains(&along)),
                        PoliceBlockadeShooting => {
                            assert!(across.abs() <= 3.001 && (5.999..=8.001).contains(&(along * side)));
                            assert!((body.angle * 4.).sin().abs() < 0.001);
                        }
                        _ => unreachable!(),
                    }
                    count += 1;
                }
                assert!(fractional, "{kind:?}");
                assert!(match kind {
                    FlippedCrash | CrashHorde => (2..=3).contains(&count),
                    CarCrashCorpse => count == 1,
                    BanditRoad => (3..=5).contains(&count),
                    _ => (7..=14).contains(&count),
                });
            }
            let bandages = |g: &Game| {
                let mut result = Vec::new();
                for (id, (outfit, look)) in &g.zombie_appearances {
                    let index = nec_game::outfit_table::unpack(*outfit).1;
                    if data.population.table.name_at(index as usize) == Some("HospitalPatient") {
                        result.push((
                            g.zombies.ordinary_identity(*id).unwrap(),
                            look.marks
                                .overlays
                                .iter()
                                .filter(|v| v.full_type.contains("Bandage"))
                                .count(),
                        ));
                    }
                }
                result.sort();
                result
            };
            let dressings = bandages(&game);
            if kind == AmbulanceCrash {
                assert!(dressings.iter().any(|v| v.1 > 0), "{dressings:?}");
                let actor = lead_carriers(&game)[0];
                let index =
                    nec_game::outfit_table::unpack(game.zombies.packet(actor).unwrap().outfit_id).1;
                assert_eq!(
                    data.population.table.name_at(index as usize),
                    Some("AmbulanceDriver")
                );
                let repeated = content.road_layout(kind, &road, chunk, &mut rng).unwrap();
                let mut cars = (1..=2)
                    .map(|id| game.vehicles.live[&id].saved.clone())
                    .collect::<Vec<_>>();
                let (next, key) = game
                    .road_contents(&repeated, 8, &mut cars, &mut rng)
                    .unwrap();
                assert!(!next.packets.is_empty() && key.is_none());
                game.road_key_issued.remove(&kind);
                for model in ["Base.Trailer", "Base.TrailerCover", "Base.TrailerAdvert", "Base.SmallCarBurnt"] {
                    assert!(content.scripts[model].never_spawn_key);
                    cars[0].script = model.into();
                    let (_, key) = game.road_contents(&repeated, 8, &mut cars, &mut rng).unwrap();
                    assert!(key.is_none(), "{model}");
                }
            }
            if matches!(kind, CrashHorde | FlippedCrash) {
                let vehicle = &game.vehicles.live[&1].saved;
                let keys: Vec<_> = expected
                    .iter()
                    .flat_map(|(_, _, b)| b.iter())
                    .flat_map(|(_, _, bytes)| ItemContainerData::decode(bytes).unwrap().items)
                    .filter(|item| item.key().is_some_and(|k| k.key_id == vehicle.key_id))
                    .collect();
                for key in &keys {
                    let script = &content.scripts[&vehicle.script];
                    let model = script.car_model_name.as_deref()
                        .unwrap_or_else(|| vehicle.script.rsplit('.').next().unwrap());
                    let label = format!("Vehicle Key - {}", data.key_names.vehicle_name(model).unwrap_or(model));
                    assert_eq!(key.saved_display_name(), Some(label.as_str()));
                    assert_eq!(key.packed_rgb(), Some(super::super::editor::key_tint(vehicle.color())));
                    eprintln!("{kind:?} {label}");
                }
                assert!(game.story_keys.is_empty());
                assert_eq!(
                    keys.len(),
                    usize::from(!content.scripts[&vehicle.script].never_spawn_key),
                    "{kind:?} {}",
                    vehicle.script
                );
            }
            if matches!(
                kind,
                CarCrashCorpse
                    | BanditRoad
                    | PoliceBlockadeShooting
                    | DeadEnd
                    | RichJerk
                    | ChangingTire
                    | CrashHorde
                    | FlippedCrash
                    | RoadKill
                    | CarCrashDeer
            ) {
                assert!(
                    expected.iter().any(|(blood, _, _)| !blood.is_empty()),
                    "{kind:?}"
                );
            }
            if kind == AnimalTrailerOnRoad {
                let base = &game.vehicles.live[&(trailer.unwrap() as i16 + 1)].saved;
                let base = base.clone();
                let layout = content
                    .road_layout(kind, &road, chunk, &mut Rng::new(8274))
                    .unwrap();
                let cars = (1..=3)
                    .map(|i| game.vehicles.live[&i].saved.clone())
                    .collect::<Vec<_>>();
                let mut children = HashSet::new();
                for seed in 1..=256 {
                    let mut group = Outdoor::default();
                    let mut rng = Rng::new(seed);
                    super::contents::wildlife(&mut group, &layout, &cars, &mut rng, |k| {
                        game.road_young_type(k)
                    });
                    let mut previous = None;
                    for member in &group.residents {
                        let Resident::Animal {
                            kind,
                            breed,
                            trailer,
                            ..
                        } = member
                        else {
                            panic!()
                        };
                        assert_eq!(*trailer, Some(base.durable));
                        if matches!(
                            kind.as_str(),
                            "turkeypoult" | "lamb" | "piglet" | "chick" | "rabkitten"
                        ) {
                            let (parent, family) = previous.unwrap();
                            assert_eq!(game.road_young_type(parent), Some(kind.as_str()));
                            assert_eq!(breed, family);
                            children.insert(kind.clone());
                        }
                        previous = Some((kind.as_str(), breed));
                    }
                }
                assert_eq!(children.len(), 5);
                let mut scene = Outdoor::default();
                scene.residents.push(Resident::Animal {
                    at: (11524, 9606, 0),
                    kind: "hen".into(),
                    breed: "rhodeisland".into(),
                    seed: 42,
                    dead: false,
                    trailer: Some(base.durable),
                    tied: None,
                });
                game.prepare_trailer_family(&mut scene.residents, &mut Vec::new()).unwrap();
                let egg = game.road_egg_type("hen").unwrap().to_owned();
                let mut doors = HashSet::new();
                let mut feeds = HashSet::new();
                for seed in 1..64 {
                    let mut car = base.clone();
                    let mut writes = Vec::new();
                    game.road_trailer_cargo(&mut car, &scene, &mut Rng::new(seed), &mut writes)
                        .unwrap();
                    doors.insert(car.parts["TrunkDoorOpened"].door_open);
                    let mut ids = HashSet::new();
                    for part in ["TrailerAnimalFood", "TrailerAnimalEggs"] {
                        let key =
                            Key::Meta(format!("m8:vehicle-container:{}:{}", car.durable, part));
                        let w = writes.iter().find(|w| w.key == key).unwrap();
                        let data = ItemContainerData::decode(w.value.as_deref().unwrap()).unwrap();
                        assert!(data.explored && !data.items.is_empty());
                        for item in &data.items {
                            assert!(ids.insert(item.id()));
                            let name = &game
                                .inventory
                                .catalog()
                                .info(item.registry_id())
                                .unwrap()
                                .full_type;
                            if part == "TrailerAnimalEggs" {
                                assert_eq!(name, &egg);
                                assert!((3..10).contains(&data.items.len()));
                            } else {
                                feeds.insert(name.clone());
                                let count = match name.as_str() {
                                    "Base.AnimalFeedBag" => 2..5,
                                    "Base.HayTuft" | "Base.GrassTuft" => 15..50,
                                    _ => panic!("unexpected feed {name}"),
                                };
                                assert!(count.contains(&data.items.len()));
                            }
                        }
                    }
                }
                assert_eq!(doors.len(), 2);
                assert_eq!(feeds.len(), 3);
            }
            let props = |g: &Game| {
                let mut result = Vec::new();
                for x in 11520..11528 {
                    for y in 9604..9611 {
                        for row in g.object_rows((x, y, 0)) {
                            result.push((x, y, row.sprite));
                        }
                    }
                }
                result
            };
            let mut expected_props = vec![];
            if kind == ConstructionSite {
                let cone = data.world.tiles().sprite_id("street_decoration_01_26").unwrap();
                let cover = data.world.tiles().sprite_id("street_decoration_01_15").unwrap();
                expected_props = vec![
                    (11521, 9607, cone), (11522, 9606, cone), (11522, 9607, cover),
                    (11522, 9608, cone), (11523, 9607, cone),
                ];
                assert_eq!(props(&game), expected_props);
                let mut sent = vec![];
                for m in &game.outbox {
                    if m.kind != PacketType::AddItemToMap || m.payload.last() != Some(&0) {
                        continue;
                    }
                    let data = &m.payload;
                    let int = |i: usize| i32::from_be_bytes(data[i..i+4].try_into().unwrap());
                    let x = int(data.len() - 18);
                    let y = int(data.len() - 14);
                    assert!(m.target == Target::Player(if y < 9608 { 1 } else { 2 }));
                    sent.push((x, y, int(2)));
                }
                sent.sort();
                assert_eq!(sent, expected_props);
            }
            let before = game.zombies.len();
            let keys = game.story_keys.len();
            let animals = game.sensor_animal_positions().count();
            let vehicles = |g: &Game| {
                let mut records: Vec<_> = g
                    .vehicles
                    .live
                    .values()
                    .map(|v| {
                        (
                            v.saved.durable,
                            v.saved.script.clone(),
                            v.saved.key_id,
                            v.towed_by,
                            v.saved.rusty,
                            v.saved.engine_quality,
                            v.saved.parts.iter().map(|(id, p)| (id.clone(), p.condition))
                                .collect::<BTreeMap<_, _>>(),
                        )
                    })
                    .collect();
                records.sort();
                records
            };
            let saved = vehicles(&game);
            drop(game);
            let mut cold = open();
            cold.load_ordinary_zombies().unwrap();
            assert!(cold.resume_outdoor(&road.key).unwrap());
            assert!(cold.resume_outdoor(&road.key).unwrap());
            if kind == ConstructionSite {
                cold.load_topology(None).unwrap();
                assert_eq!(props(&cold), expected_props);
            }
            assert_eq!(cold.zombies.len(), before, "{kind:?}");
            assert_eq!(cold.story_keys.len(), keys, "{kind:?}");
            assert_eq!(cold.sensor_animal_positions().count(), animals, "{kind:?}");
            assert_eq!(vehicles(&cold), saved, "{kind:?}");
            assert_eq!(snapshot(&cold), expected, "{kind:?}");
            if kind == AmbulanceCrash {
                assert_eq!(bandages(&cold), dressings);
                assert!(cold.road_key_issued.is_empty());
                let actor = lead_carriers(&cold)[0];
                let gifts = cold.story_keys[&actor].clone();
                let p = cold.zombies.packet(actor).unwrap();
                let pos = (p.x, p.y, p.z.unwrap_or(0));
                let id = cold.inventory.next_corpse_id().unwrap();
                cold.zombie_died(actor, pos, 1, 0.);
                let (_, items, _) = cold
                    .inventory
                    .corpse_at(
                        pos.0 as i32,
                        pos.1 as i32,
                        i32::from(pos.2),
                        (id, nec_proto::lifecycle::DEAD_BODY_TYPE),
                    )
                    .unwrap();
                for key in gifts {
                    assert_eq!(items.items.iter().filter(|i| **i == key).count(), 1);
                }
                assert!(!cold.story_keys.contains_key(&actor));
            }
            if kind == AnimalTrailerOnRoad {
                // Fill beyond either model's capacity with the door closed. Stock
                // consults canAddAnimalInTrailer only while the door is open.
                let runtime = trailer.unwrap() as i16 + 1;
                let durable = cold.vehicles.live[&runtime].saved.durable;
                let place = |g: &mut Game, seed| {
                    let progress = StoreWrite::put(Key::Meta("test:escape".into()), vec![1]);
                    g.place_story_animal(
                        (11524, 9606, 0),
                        "bull",
                        "angus",
                        seed,
                        false,
                        Some(durable),
                        None,
                        progress,
                    )
                    .unwrap();
                };
                let counts = |g: &Game| {
                    (
                        g.sensor_animal_positions().count(),
                        g.inventory.corpses_on(11524, 9606, 0),
                    )
                };
                let baseline = counts(&cold);
                for open in [false, true] {
                    cold.vehicles
                        .live
                        .get_mut(&runtime)
                        .unwrap()
                        .saved
                        .parts
                        .get_mut("TrunkDoorOpened")
                        .unwrap()
                        .door_open = open;
                    if open {
                        for seed in 101..=140 {
                            place(&mut cold, seed);
                        }
                    } else {
                        for seed in 1..=12 {
                            place(&mut cold, seed);
                        }
                        assert_eq!(counts(&cold), baseline);
                    }
                }
                let after = counts(&cold);
                assert!(after.0 > baseline.0 && after.1 > baseline.1);
                assert_eq!(after.0 - baseline.0 + after.1 - baseline.1, 40);
                drop(cold);
                cold = open();
                assert_eq!(counts(&cold), after);
            }
            if kind == FlippedCrash {
                let legacy: Resident = serde_json::from_str(
                    r#"{"CrashVictim":{"at":[11524,9606,0],"seed":729,"outfit":null,"key":123}}"#
                ).unwrap();
                assert!(matches!(legacy, Resident::CrashVictim { key: Some(123), style: None, .. }));
                let car = &cold.vehicles.live[&1].saved;
                let wanted = cold.vehicle_key_style(car);
                let key = cold.styled_vehicle_key(car.key_id, None).unwrap();
                assert_eq!(key.saved_display_name(), Some(wanted.name.as_str()));
                assert_eq!(key.packed_rgb(), Some(wanted.tint));

                // Simulate an interrupted queue with a key whose car is gone.
                let mut pending = Outdoor::default();
                let id = 987654321;
                assert!(!cold.vehicles.live.values().any(|c| c.saved.key_id == id));
                pending.residents.push(Resident::CrashVictim {
                    at: (11524, 9606, 0),
                    offset: [0.5; 2],
                    seed: 729,
                    outfit: None,
                    key: Some(id),
                    style: Some(crate::game::outdoor::CrashKeyStyle {
                        name: "Vehicle Key - Original".into(),
                        tint: [33, 75, 120],
                    }),
                });
                pending.publish(&mut cold, "test:pending-key", vec![]).unwrap();
                drop(cold);
                cold = open();
                assert!(cold.resume_outdoor("test:pending-key").unwrap());
                let restored = snapshot(&cold);
                let keys: Vec<_> = restored.iter()
                    .flat_map(|(_, _, bodies)| bodies)
                    .flat_map(|(_, _, raw)| ItemContainerData::decode(raw).unwrap().items)
                    .filter(|item| item.key().is_some_and(|k| k.key_id == id))
                    .collect();
                assert_eq!(keys.len(), 1);
                assert_eq!(keys[0].saved_display_name(), Some("Vehicle Key - Original"));
                assert_eq!(keys[0].packed_rgb(), Some([33, 75, 120]));
                drop(cold);
                cold = open();
                assert!(cold.resume_outdoor("test:pending-key").unwrap());
                assert_eq!(snapshot(&cold), restored);
            }
            drop(cold);
            std::fs::remove_file(path).unwrap();
        }
    }
    assert_eq!(kinds.len(), 23);
}

#[test]
fn road_story_resolves_region_before_damage_and_claims_once_per_batch() {
    let media = nec_game::find_media_dir().unwrap();
    let content = VehicleContent::load(&media, "Muldraugh, KY");
    let game = super::super::tests::stock_vehicle_game();
    let chunk = (11525 / 8, 9606 / 8);
    let road = content.roads(chunk).iter().find(|r| r.bounds == [11512, 9603, 195, 6]).unwrap();
    let mut rng = Rng::new(5143);
    let mut layout = content.road_layout(CarCrash, road, chunk, &mut rng).unwrap();
    for (i, car) in layout.cars.iter_mut().enumerate() {
        car.smashed = false;
        car.spawn.script = "Base.PickUpTruck_Camo".into();
        car.spawn.position = if i == 0 { [13252., 3084., 0.] } else { [10643., 9462., 0.] };
        car.pending_face = Some(0);
    }
    let mut writes = vec![];
    assert!(game.resolve_road_models(&content, &mut layout, &mut rng, &mut writes));
    assert_eq!(layout.cars[0].spawn.script, "Base.PickUpTruckSmashedFront");
    assert!(layout.cars[0].smashed);
    assert_eq!(layout.cars[1].spawn.script, "Base.PickUpTruck_Camo");
    assert!(!layout.cars[1].smashed);
    assert!(writes.is_empty());
    let seed = (1..200).find(|&seed| {
        let mut r = Rng::new(seed);
        let first = r.below(4);
        first != 0 && first == r.below(4)
    }).unwrap();
    for car in &mut layout.cars {
        car.spawn.script = "Base.RaceCarBurnt".into();
        car.smashed = false;
    }
    assert!(game.resolve_road_models(&content, &mut layout, &mut Rng::new(seed), &mut writes));
    assert_eq!(writes.len(), 1);
    assert_ne!(layout.cars[0].spawn.script, "Base.RaceCarBurnt");
    assert_eq!(layout.cars[1].spawn.script, "Base.RaceCarBurnt");
}
