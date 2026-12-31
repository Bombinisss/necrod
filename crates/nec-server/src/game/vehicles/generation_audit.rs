//! Opt-in distribution sample of real map parking, excluding the explicit test vehicle.
use super::*;

fn matches(items: &[ItemRecord], key: i32) -> usize {
    items
        .iter()
        .map(|item| {
            usize::from(item.key().is_some_and(|k| k.key_id == key))
                + item
                    .bag()
                    .map_or(0, |bag| matches(&bag.contents.items, key))
        })
        .sum()
}

#[test]
#[ignore = "large parking distribution sample, run with --ignored --nocapture"]
fn parking_population_sample() {
    let media = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
    let content = Arc::new(VehicleContent::load(&media, "Muldraugh, KY"));
    for seed in [4242, 4243, 42, 137] {
        let mut game = tests::stock_vehicle_game();
        game.zombie_seed = seed;
        let rules = VehicleRules {
            story_chance: 1,
            ..VehicleRules::default()
        };
        game.set_vehicle_content(content.clone(), rules).unwrap();
        let mut total = 0;
        for (x, y) in [(8100, 11500), (10600, 9800), (11900, 6900), (12600, 2100)] {
            for cx in x / 8 - 45..x / 8 + 45 {
                for cy in y / 8 - 45..y / 8 + 45 {
                    let placements = content.parked((cx, cy), 4, seed);
                    if placements.is_empty() {
                        continue;
                    }
                    total += placements.len();
                    game.seed_vehicle_chunk(cx, cy);
                }
            }
        }
        let mut cars = 0;
        for id in 2..=game.vehicles.last_durable {
            let v = &game.vehicles.live[&game.vehicles.ids[&id]].saved;
            assert!((0..content.scripts[&v.script].skins.max(1) as i32).contains(&v.skin));
            let glove = game
                .inventory
                .store()
                .meta(&format!("m8:vehicle-container:{id}:GloveBox"))
                .map_or(0, |b| {
                    matches(&ItemContainerData::decode(&b).unwrap().items, v.key_id)
                });
            let ignition = usize::from(v.ignition.is_some());
            let driver = v
                .parts
                .get("DoorFrontLeft")
                .map_or(-1, |p| i32::from(p.door_locked));
            let battery = v
                .parts
                .get("Battery")
                .and_then(installed_item)
                .and_then(|item| {
                    let delta = game
                        .inventory
                        .catalog()
                        .info(item.registry_id())?
                        .script
                        .use_delta?;
                    Some(item.base_fields()?.uses.unwrap_or(1) as f32 * delta)
                })
                .unwrap_or(-1.);
            let fuel = v.parts.get("GasTank").and_then(|p| p.fuel).unwrap_or(-1.);
            let condition = v.parts.get("Engine").map_or(-1, |p| p.condition);
            let [rust, h, s, b] = v.color();
            println!("CAR,{seed},{},{},{},{},{h},{s},{b},{rust},{glove},{ignition},{driver},{battery},{fuel},{condition},{}",
                v.position[0],v.position[1],v.script,v.skin,v.engine_quality);
            assert!(glove + ignition <= 1);
            cars += 1;
        }
        println!("SAMPLE {seed} eligible={total} created={cars}");
        assert!(cars > 100);
    }
}

#[test]
fn parked_neighbor_exclusions_are_real_footprint_overlaps() {
    let media = nec_game::find_media_dir().unwrap();
    let content = Arc::new(VehicleContent::load(&media, "Muldraugh, KY"));
    for (seed, y, model) in [(42,11249,"Base.CarTaxi2"),(137,11264,"Base.StepVan")] {
        let mut game = tests::stock_vehicle_game();
        game.zombie_seed = seed;
        let rules=VehicleRules { story_chance: 1, ..VehicleRules::default() };
        game.set_vehicle_content(content.clone(),rules).unwrap();
        let chunk = (8200/8,y/8);
        let placement=content.parked(chunk,4,seed).into_iter()
            .find(|p|p.spawn.script==model && p.spawn.position[0].floor()==8200. && p.spawn.position[1].floor()==y as f32).unwrap();
        let script=&content.scripts[model];
        let mut candidate=sample(&placement.spawn,1000,script,&mut game.inventory,rules,None);
        candidate.quaternion=placement.rotation;
        assert!(!game.vehicles.parking_overlap(&candidate,script));
        game.seed_vehicle_chunk(chunk.0-1,chunk.1);
        assert!(game.vehicles.parking_overlap(&candidate,script),"{seed}/{model}");
        game.seed_vehicle_chunk(chunk.0,chunk.1);
        assert!(!game.vehicles.spawns.contains(&placement.spawn.key));
    }
}

#[test]
fn legacy_parked_skin_repair_preserves_valid_overrides_and_paint() {
    let mut game = tests::stock_vehicle_game();
    let content = game.vehicles.content.clone();
    for (id, name, index) in [
        (2, "Base.PickUpTruckMccoy", 2),
        (3, "Base.PickUpVanMccoy", 2),
        (4, "Base.TrailerAdvert", 8),
    ] {
        let spawn = Spawn {
            script: name.into(),
            key: format!("legacy-{id}"),
            position: [10.5, 10.5, 0.],
            facing_east: true,
        };
        let mut saved = sample(&spawn, id, &content.scripts[name], &mut game.inventory,
            VehicleRules::default(), None);
        saved.skin = index;
        saved.paint = Some([0.3, 0.6, 0.7]);
        game.inventory.store_mut().commit(&[saved.write().unwrap()]).unwrap();
    }
    for _ in 0..2 {
        let loaded = Vehicles::load(content.clone(), VehicleRules::default(), &mut game.inventory).unwrap();
        for (id, expected) in [(2, 0), (3, 0), (4, 8)] {
            let saved = &loaded.live[&loaded.ids[&id]].saved;
            assert_eq!(saved.skin, expected);
            assert_eq!(saved.paint, Some([0.3, 0.6, 0.7]));
            game.inventory.store_mut().commit(&[saved.write().unwrap()]).unwrap();
        }
    }
}

#[test]
fn profession_spawn_natural_racers_share_claim_across_restart() {
    // At seed 4243 two separate racetrack stalls independently roll #58.
    let media = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
    let content = Arc::new(VehicleContent::load(&media, "Muldraugh, KY"));
    let path = std::env::temp_dir().join(format!("necrod-race-{}.db", crate::server_nanos()));
    let store = || Box::new(nec_persist::SqliteStore::open(&path).unwrap());
    let open = |store: Box<dyn nec_persist::Store>| {
        let mut game = tests::stock_vehicle_game_with_store(store);
        game.zombie_seed = 4243;
        game.set_world(Arc::new(nec_game::WorldMap::open(&media, "Muldraugh, KY").unwrap()));
        game.set_vehicle_content(content.clone(), VehicleRules {
            spawn_rate: 5, story_chance: 1, ..VehicleRules::default()
        }).unwrap();
        game
    };
    let claim = "story:profession:Base.RaceCar58";
    let (db, fail) = nec_game::fixtures::store_with_commit_failure_on(store(), Key::Meta(claim.into()));
    let mut game = open(db);
    fail();
    game.seed_vehicle_chunk(1605, 803);
    assert!(game.inventory.store().meta(claim).is_none());
    assert!(!game.vehicles.seeded_chunks.contains(&(1605, 803)));
    game.seed_vehicle_chunk(1605, 803);
    assert!(game.inventory.store().meta(claim).is_some());
    game.inventory.store_mut().flush().unwrap();
    drop(game);
    for _ in 0..2 {
        let mut game = open(store());
        game.seed_vehicle_chunk(1605, 804);
        game.seed_vehicle_chunk(1605, 803);
        let mut racers: Vec<_> = game.vehicles.live.values().map(|car| &car.saved)
            .filter(|s| s.script.starts_with("Base.RaceCar")).collect();
        racers.sort_by_key(|s| s.durable);
        assert_eq!(racers.len(), 2);
        assert_eq!(racers[0].script, "Base.RaceCar58");
        assert!(racers[0].parts["SeatFrontLeft"].item.is_some());
        assert!(racers[0].parts["SeatFrontRight"].item.is_none());
        assert_eq!(racers[1].script, "Base.RaceCarBurnt");
        assert!(game.inventory.store().meta(claim).is_some());
        game.inventory.store_mut().flush().unwrap();
    }
    std::fs::remove_file(path).unwrap();
}

#[test]
fn installed_model_creation_and_repair_inventory_census() {
    let mut game = tests::stock_vehicle_game();
    let content = game.vehicles.content.clone();
    let mut rng = nec_game::loot::Rng::new(1024);
    let mut typed = 0;
    let mut absent = 0;
    let mut errors = Vec::new();
    for script in content.scripts.values() {
        for repaired in [false, true] {
            let spawn = Spawn {
                script: script.name.clone(),
                key: if repaired { "command:2" } else { "natural" }.into(),
                position: [10., 10., 0.],
                facing_east: true,
            };
            let saved = sample(&spawn, 2, script, &mut game.inventory,
                VehicleRules::default(), Some(&mut rng));
            for part in &script.parts {
                let present = installed_item(&saved.parts[&part.name]).is_some();
                let expected = !part.items.is_empty() && (repaired || !part.empty_on_create);
                if expected != present {
                    errors.push((&script.name, &part.name, repaired, &part.items));
                }
                if !repaired && !part.items.is_empty() {
                    typed += 1;
                    absent += usize::from(!present);
                }
            }
        }
    }
    eprintln!("{} models, {typed} typed slots, {absent} initially absent", content.scripts.len());
    assert!(errors.is_empty(), "{errors:?}");
    assert_eq!(absent, 19);
}

#[test]
fn repaired_racer_radios_use_raw_types_while_normal_creation_replaces_makeshift() {
    let mut game = tests::stock_vehicle_game();
    let content = game.vehicles.content.clone();
    let mut rng = nec_game::loot::Rng::new(73);
    let radios = ["Base.RadioBlack", "Base.RadioRed", "Base.RadioMakeShift"]
        .map(|name| game.inventory.catalog().lookup(name).unwrap());
    for model in ["Base.RaceCar12", "Base.CarNormal", "Base.ModernCar"] {
        let spawn = Spawn { script: model.into(), key: "command:2".into(),
            position: [10., 10., 0.], facing_east: true };
        let mut bins = [0; 3];
        for _ in 0..3000 {
            let saved = sample(&spawn, 2, &content.scripts[model], &mut game.inventory,
                VehicleRules::default(), Some(&mut rng));
            let radio = installed_item(&saved.parts["Radio"]).unwrap();
            bins[radios.iter().position(|&reg| reg == radio.registry_id()).unwrap()] += 1;
        }
        eprintln!("{model} radio black/red/makeshift {bins:?}");
        match model {
            "Base.RaceCar12" => assert!(bins.iter().all(|n| (875..1125).contains(n))),
            "Base.CarNormal" => assert!(bins[0] > bins[1] && bins[1] > 0 && bins[2] == 0),
            _ => assert_eq!(bins, [0, 3000, 0]),
        }
    }
}

#[test]
fn profession_spawn_weights_unique_commit_and_repair() {
    let (store, fail) = nec_game::fixtures::store_with_failure_injection(
        Box::new(nec_persist::MemoryStore::new()));
    let mut game = tests::stock_vehicle_game_with_store(store);
    let media = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
    let content = Arc::new(VehicleContent::load(&media, "Muldraugh, KY"));
    game.set_vehicle_content(content.clone(), VehicleRules { spawn_rate: 1, ..VehicleRules::default() }).unwrap();
    let police = content.spawn_models("Base.CarLightsPolice", 10650, 9465, false);
    assert_eq!(police, ["Base.CarLightsKST", "Base.ModernCarLightsMeadeSheriff",
        "Base.CarLightsMuldraughPolice"]);
    assert_eq!(content.spawn_models("Base.StepVan_Mechanic", 10650, 9465, false),
        ["Base.VanKorshunovs", "Base.VanMobileMechanics"]);
    let original = &content.scripts["Base.RaceCarBurnt"];
    let mut counts = BTreeMap::new();
    let mut rng = nec_game::loot::Rng::new(3942);
    for _ in 0..100_000 {
        let mut writes = vec![];
        let picked = game.spawn_script(&content, original, (12840, 6428), &mut rng, &mut writes).unwrap();
        *counts.entry(&picked.name).or_insert(0) += 1;
        assert_eq!(writes.len(), usize::from(picked.name != original.name));
    }
    eprintln!("racecar choices before claims {counts:?}");
    assert_eq!(counts.len(), 4);
    assert!(counts.values().all(|n| (24000..26000).contains(n)));
    for suffix in ["12", "34", "58"] {
        let script = &content.scripts[&format!("Base.RaceCar{suffix}")];
        let mut spawn = Spawn { script: original.name.clone(), key: "parked".into(),
            position: [12840., 6428., 0.], facing_east: true };
        let saved = sample(&spawn, 2, script, &mut game.inventory, VehicleRules::default(), Some(&mut rng));
        assert_eq!(saved.script, script.name);
        assert!(saved.parts["SeatFrontLeft"].item.is_some());
        spawn.key = "command:2".into();
        let repaired = sample(&spawn, 2, script, &mut game.inventory, VehicleRules::default(), Some(&mut rng));
        for part in ["SeatFrontRight", "Radio", "HeadlightLeft", "HeadlightRight",
            "HeadlightRearLeft", "HeadlightRearRight"] {
            assert!(saved.parts[part].item.is_none(), "{} {part}", script.name);
            assert!(repaired.parts[part].item.is_some());
        }
    }
    game.set_world(Arc::new(nec_game::WorldMap::open(&media, "Muldraugh, KY").unwrap()));
    game.vehicle_chunk(1, 1330, 1182);
    game.vehicle_chunk(1, 1329, 1182);
    let command = "addvehicle RaceCarBurnt 10640,9463,0";
    game.zombie_seed = (1..100).find(|seed| {
        let mut rng = nec_game::loot::Rng::new(seed ^ 2u64.wrapping_mul(0x9e3779b97f4a7c15));
        rng.below(4) != 0
    }).unwrap();
    fail();
    assert_eq!(game.console_command(command), "Could not save vehicle.");
    let claims = |game: &Game| game.inventory.store().meta_entries("story:profession:Base.RaceCar").unwrap().len();
    assert_eq!(claims(&game), 0);
    assert_eq!(game.console_command(command), "Vehicle spawned");
    assert_eq!(claims(&game), 1);
    for _ in 0..32 {
        assert_eq!(game.console_command(command), "Vehicle spawned");
    }
    game.set_vehicle_content(content, VehicleRules::default()).unwrap();
    assert_eq!(claims(&game), 3);
    for suffix in ["12", "34", "58"] {
        let model = format!("Base.RaceCar{suffix}");
        assert_eq!(game.vehicles.live.values().filter(|v| v.saved.script == model).count(), 1);
    }
}

#[test]
fn engine_features_follow_stock_creation_and_installed_muffler() {
    let mut game = tests::stock_vehicle_game();
    let content = game.vehicles.content.clone();
    // Natural examples from the stock 42.23.0 client, plus repair.
    for (model, quality, power, muffler, condition, noise) in [
        ("PickUpTruck", 50, 3200, "ModernCarMuffler2", 100, 44),
        ("SmallCar02", 49, 2822, "OldCarMuffler1", 55, 40),
        ("CarNormal", 51, 3264, "OldCarMuffler1", 43, 62),
        ("RaceCar12", 100, 7000, "NormalCarMuffler3", 100, 45),
    ] {
        let spawn = Spawn {
            script: format!("Base.{model}"),
            key: "features".into(),
            position: [10.5, 10.5, 0.],
            facing_east: true,
        };
        let script = &content.scripts[&spawn.script];
        let mut saved = sample(&spawn, 2, script, &mut game.inventory, VehicleRules::default(), None);
        saved.engine_quality = quality;
        let part = saved.parts.get_mut("Muffler").unwrap();
        let reg = game.inventory.catalog().lookup(&format!("Base.{muffler}")).unwrap();
        let mut item = game.inventory.build_item(reg, 52013).unwrap();
        item.set_condition(condition).unwrap();
        part.item = Some(item.into_bytes());
        part.condition = i32::from(condition);
        let mut fields = Vec::new();
        game.engine_fields(&mut fields, script, 0, &saved);
        let mut wire = Reader::new(&fields[1..]);
        assert_eq!(wire.i32().unwrap(), i32::from(quality));
        assert_eq!(wire.i32().unwrap(), noise, "{model}");
        assert_eq!(wire.i32().unwrap(), power, "{model}");
        saved.parts.get_mut("Muffler").unwrap().item = None;
        assert_eq!(game.engine_loudness(script, &saved), script.engine_loudness);
        saved.engine_quality = 1;
        assert_eq!(saved.engine_power(script), script.power * 3 / 5);
        saved.engine_quality = 63;
        assert_eq!(saved.engine_power(script), script.power);
    }
}

#[test]
fn paint_and_battery_follow_stock_bands() {
    use generation::{charge, paint};
    let mut rng = nec_game::loot::Rng::new(0x6719);
    let mut script = Script::default();
    let mut bands = [0; 5];
    for _ in 0..100_000 {
        let [h, s, v] = paint(&script, false, &mut rng);
        assert!((0.0..=1.).contains(&h));
        let band = if s >= 0.85 && h <= 0.03 && (0.55..=0.85).contains(&v) {
            0
        } else if s >= 0.85 && (0.55..=0.61).contains(&h) && (0.65..=0.75).contains(&v) {
            1
        } else if s <= 0.1 && h == 0.15 && (0.7..=0.8).contains(&v) {
            2
        } else if s <= 0.1 && (0.1..=0.25).contains(&v) {
            3
        } else if (0.6..=0.75).contains(&s) && (0.3..=0.7).contains(&v) {
            4
        } else {
            panic!("unexpected tint {h}/{s}/{v}")
        };
        bands[band] += 1;
        assert_eq!(charge(true, false, 6000., 12, &mut rng), 1.);
        assert_eq!(charge(false, false, 6000., 1, &mut rng), 0.);
        assert_eq!(charge(false, false, 0., 12, &mut rng), 0.);
        assert!((0.8..=1.).contains(&charge(false, true, 6000., 12, &mut rng)));
    }
    eprintln!("paint n=100000 red blue light dark mixed {bands:?}");
    for (n, expected) in bands
        .into_iter()
        .zip([20000_i32, 12000, 35000, 22000, 11000])
    {
        assert!((n - expected).abs() < 750);
    }
    script.forced_color = Some([0.75, -1., 0.4]);
    assert_eq!(paint(&script, true, &mut rng), [0., 0.1, 0.9]);
    let [h, _, v] = paint(&script, false, &mut rng);
    assert_eq!([h, v], [0.75, 0.4]);
}

#[test]
fn natural_parking_key_failure_retry_and_cold_reload() {
    let media = nec_game::find_media_dir().unwrap();
    let data = nec_game::GameData::load(&media, "Muldraugh, KY").unwrap();
    let content = Arc::new(VehicleContent::load(&media, "Muldraugh, KY"));
    let path = std::env::temp_dir().join(format!("necrod-parking-{}.db", crate::server_nanos()));
    let store = || Box::new(nec_persist::SqliteStore::open(&path).unwrap());
    let open = |db: Box<dyn nec_persist::Store>, seed| {
        let mut game = Game::new(data.inventory(db, seed));
        game.set_world(data.world.clone());
        game.set_sandbox(
            data.population
                .sandbox
                .clone()
                .overridden_by("KeyLootNew = 4,"),
        );
        game.zombie_seed = seed;
        game.set_vehicle_content(
            content.clone(),
            VehicleRules {
                locked_car: 1,
                story_chance: 1,
                ..VehicleRules::default()
            },
        )
        .unwrap();
        game
    };
    let (db, fail) = nec_game::fixtures::store_with_commit_failure_on(
        store(),
        Key::Meta(format!("{RECORD_PREFIX}1")),
    );
    let mut game = open(db, 4242);
    let mut chunks = Vec::new();
    for x in 1600..1616 {
        for y in 264..272 {
            if !content.parked((x, y), 4, 4242).is_empty() {
                chunks.push((x, y));
            }
        }
    }
    let (cx, cy) = chunks[0];
    fail();
    game.seed_vehicle_chunk(cx, cy);
    assert!(game.vehicles.live.is_empty());
    assert!(game
        .inventory
        .store()
        .meta_entries("m8:vehicle")
        .unwrap()
        .is_empty());
    for &(x, y) in &chunks {
        game.seed_vehicle_chunk(x, y);
    }
    let n = game.vehicles.live.len();
    let keys = game
        .vehicles
        .live
        .values()
        .filter(|v| v.saved.ignition.is_some())
        .count();
    eprintln!("parking recovery {n} cars, {keys} ignition keys");
    assert!(n > 10 && keys > 0 && keys < n);
    assert!(game.vehicles.live.values().all(|v| v.saved.paint.is_some()));
    let records = |g: &Game| {
        g.inventory
            .store()
            .meta_entries("m8:vehicle")
            .unwrap()
            .into_iter()
            .collect::<BTreeMap<_, _>>()
    };
    let original = records(&game);
    drop(game);
    let mut game = open(store(), 4242);
    for &(x, y) in chunks.iter().rev() {
        game.seed_vehicle_chunk(x, y);
    }
    assert_eq!(n, game.vehicles.live.len());
    assert_eq!(records(&game), original);
    assert_eq!(
        keys,
        game.vehicles
            .live
            .values()
            .filter(|v| v.saved.ignition.is_some())
            .count()
    );
    drop(game);
    std::fs::remove_file(path).unwrap();
}

#[test]
fn traffic_jam_first_visit_overlap_and_retry() {
    let media = nec_game::find_media_dir().unwrap();
    let data = nec_game::GameData::load(&media, "Muldraugh, KY").unwrap();
    let content = Arc::new(VehicleContent::load(&media, "Muldraugh, KY"));
    let path = std::env::temp_dir().join(format!("necrod-jam-{}.db", crate::server_nanos()));
    let db = || Box::new(nec_persist::SqliteStore::open(&path).unwrap());
    let open = |store: Box<dyn nec_persist::Store>, seed| {
        let mut game = Game::new(data.inventory(store, seed));
        game.set_world(data.world.clone());
        game.zombie_seed = seed;
        game.set_vehicle_content(
            content.clone(),
            VehicleRules {
                story_chance: 1,
                spawn_rate: 2,
                ..VehicleRules::default()
            },
        )
        .unwrap();
        game
    };
    let (store, fail) = nec_game::fixtures::store_with_commit_failure_on(
        db(),
        Key::Meta("m8:parking:1574:130".into()),
    );
    let mut game = open(store, 4242);
    let mut chunks = Vec::new();
    for x in 1574..1576 {
        for y in 130..148 {
            chunks.push((x, y));
        }
    }
    let raw: usize = chunks
        .iter()
        .map(|&chunk| content.traffic(chunk, 4242).len())
        .sum();
    fail();
    game.seed_vehicle_chunk(1574, 130);
    assert!(!game.vehicles.seeded_chunks.contains(&(1574, 130)));
    let retry_ids = game.vehicles.spawns.clone();
    assert!(!retry_ids.is_empty());
    for &(x, y) in &chunks {
        game.seed_vehicle_chunk(x, y);
    }
    assert!(retry_ids.is_subset(&game.vehicles.spawns));
    let cars = &game.vehicles.live;
    let n = cars.len();
    let burnt = cars
        .values()
        .filter(|v| v.saved.script.contains("Burnt"))
        .count();
    eprintln!("jam {raw} candidates {n} accepted {burnt} burnt");
    assert!(n > 20 && n < raw && burnt > 0 && burnt < n);
    assert_eq!(n, game.vehicles.spawns.len());
    for (&id, v) in cars {
        assert!(v.saved.spawn.starts_with("jam:") && !v.saved.alarms);
        if v.saved.script.contains("Burnt") {
            assert!(v.saved.ignition.is_none());
        }
        let [x, y, _] = v.position();
        let a = v
            .footprint(&content.scripts[&v.saved.script], [x, y], 0.)
            .unwrap();
        for other in cars.range(..id).map(|(_, other)| other) {
            let b = other
                .footprint(&content.scripts[&other.saved.script], [x, y], 0.)
                .unwrap();
            assert!(!fire_crew::overlap(a, b));
        }
    }
    game.vehicles.rules.traffic_jam = false;
    for y in 126..130 {
        game.seed_vehicle_chunk(1574, y);
    }
    game.vehicles.rules.enabled = false;
    for y in 126..130 {
        game.seed_vehicle_chunk(1575, y);
    }
    assert_eq!(n, game.vehicles.live.len());
    let original = game.vehicles.spawns.clone();
    drop(game);
    let mut game = open(db(), 4243);
    game.vehicles.rules.spawn_rate = 5;
    for y in (126..148).rev() {
        for x in 1574..1576 {
            game.seed_vehicle_chunk(x, y);
        }
    }
    assert_eq!(original, game.vehicles.spawns);
    assert_eq!(n, game.vehicles.live.len());
    drop(game);
    std::fs::remove_file(path).unwrap();
}

// Scan actual committed destinations rather than inferring a missing key from
// the glove box. Only resident availability is staged. All cars use map stalls.
#[test]
#[ignore = "real-map key census with cold SQLite reload"]
fn parking_key_census() {
    use crate::game::outdoor::Outdoor;
    let media = nec_game::find_media_dir().unwrap();
    let data = nec_game::GameData::load(&media, "Muldraugh, KY").unwrap();
    let content = Arc::new(VehicleContent::load(&media, "Muldraugh, KY"));
    let mut total = [0usize; 6];
    for (seed, rate) in [(4242, 0.4), (137, 0.), (42, 1.)] {
        let path = std::env::temp_dir().join(format!("necrod-key-{}.db", crate::server_nanos()));
        let open = || {
            let mut game = Game::new(data.inventory(
                Box::new(nec_persist::SqliteStore::open(&path).unwrap()),
                seed,
            ));
            game.set_world(data.world.clone());
            game.key_names = data.key_names.clone();
            game.set_outfits(data.outfit_items.clone(), data.population.table.clone());
            game.live_population = Arc::new(data.population.clone());
            game.set_sandbox(
                data.population
                    .sandbox
                    .clone()
                    .overridden_by(&format!("KeyLootNew = {rate},")),
            );
            assert_eq!(game.sandbox.loot_rates.key(), rate);
            game.zombie_seed = seed;
            game.set_vehicle_content(
                content.clone(),
                VehicleRules {
                    story_chance: 1,
                    traffic_jam: false,
                    ..VehicleRules::default()
                },
            )
            .unwrap();
            game.load_ordinary_zombies().unwrap();
            game
        };
        let mut game = open();
        let mut chunks = vec![];
        let mut sites = BTreeSet::new();
        let mut residents = Outdoor::default();
        let mut rng = nec_game::loot::Rng::new(seed);
        for (x, y) in [(8100, 11500), (10600, 9800), (11900, 6900), (12600, 2100)] {
            for cx in x / 8 - 45..x / 8 + 45 {
                for cy in y / 8 - 45..y / 8 + 45 {
                    let proposals = content.parked((cx, cy), 4, seed);
                    let Some(p) = proposals.first() else { continue };
                    if chunks.len() % 7 == 0 {
                        let [x, y, _] = p.spawn.position;
                        residents
                            .actor(&game, (x as i32, y as i32, 0), "OfficeWorker", 0, &mut rng)
                            .unwrap();
                    }
                    chunks.push((cx, cy));
                    for a in cx - 2..=cx + 2 {
                        for b in cy - 2..=cy + 2 {
                            sites.insert((a, b));
                        }
                    }
                }
            }
        }
        residents
            .publish(&mut game, "story:test:parking-residents", vec![])
            .unwrap();
        for &(x, y) in &chunks {
            game.seed_vehicle_chunk(x, y);
        }
        let census = |game: &mut Game| {
            let mut ids = BTreeMap::new();
            for live in game.vehicles.live.values() {
                let v = &live.saved;
                assert!(v.door_key.is_none());
                assert!(ids.insert(v.key_id, (v.durable, 0usize, 0)).is_none());
            }
            let reg = game.inventory.catalog().lookup("Base.CarKey").unwrap();
            let mut add = |items: &[ItemRecord], location: usize| {
                for item in items {
                    let bag = item.bag();
                    let nested = bag
                        .as_ref()
                        .map(|b| b.contents.items.as_slice())
                        .unwrap_or_default();
                    for k in std::iter::once(item)
                        .chain(nested)
                        .filter(|k| k.registry_id() == reg)
                    {
                        let Some(key) = k.key() else { continue };
                        if let Some((_, slot, id)) = ids.get_mut(&key.key_id) {
                            assert!(k.saved_display_name().is_some_and(|s|s.starts_with("Vehicle Key - ")));
                            assert!(k.packed_rgb().is_some());
                            assert_eq!(*slot, 0, "duplicate key {}", key.key_id);
                            *slot = location;
                            *id = k.id();
                        }
                    }
                }
            };
            for live in game.vehicles.live.values() {
                let v = &live.saved;
                if let Some(raw) = v.ignition.clone() {
                    let k = ItemRecord::from_bytes(raw).unwrap();
                    assert_eq!(k.key().unwrap().key_id, v.key_id);
                    add(&[k], 1);
                }
                if let Some(raw) = game
                    .inventory
                    .store()
                    .meta(&format!("m8:vehicle-container:{}:GloveBox", v.durable))
                {
                    add(&ItemContainerData::decode(&raw).unwrap().items, 2);
                }
            }
            for &(wx, wy) in &sites {
                for (_, items) in game.inventory.floor_items_in_chunk(wx, wy) {
                    for i in items {
                        add(&[i.record], 3);
                    }
                }
                for slot in game
                    .inventory
                    .store()
                    .object_container_slots(wx, wy)
                    .unwrap()
                {
                    let raw = game.inventory.store().get(&slot).unwrap();
                    add(&ItemContainerData::decode(&raw).unwrap().items, 4);
                }
            }
            for keys in game.story_keys.values() {
                add(keys, 5);
            }
            for id in game.vehicles.live.keys().copied().collect::<Vec<_>>() {
                let v = &game.vehicles.live[&id].saved;
                let key = v.key_id;
                let issued = ids[&key].1 != 0;
                assert_eq!(v.key_spawned, issued, "{} {key}", v.script);
                game.outbox.clear();
                game.send_vehicle_full(1, id, 100);
                let full = &game.outbox.iter().find(|m| m.kind == PacketType::VehicleFullUpdate).unwrap().payload;
                // BaseVehicle.save after position, moving object, z and rotation.
                let mut wire = Reader::new(&full[61..]);
                assert_eq!(wire.utf().unwrap(), game.vehicles.live[&id].saved.script);
                wire.i32().unwrap(); // skin
                wire.u8().unwrap(); // engine
                for _ in 0..6 { wire.i32().unwrap(); } // durability, loudness, quality
                assert_eq!(wire.i32().unwrap(), key);
                assert_eq!(wire.u8().unwrap(), u8::from(issued));
            }
            ids
        };
        game.inventory.store_mut().flush().unwrap();
        let before = census(&mut game);
        let mut bins = [0usize; 6];
        for (_, slot, _) in before.values() {
            bins[*slot] += 1;
            total[*slot] += 1;
        }
        eprintln!("parking key seed={seed} rate={rate} n={} none ignition glove floor storage zombie {bins:?}",before.len());
        assert!(before.len() > 350 && bins[4] > 0 && bins[5] > 0);
        if rate == 0. {
            assert_eq!(&bins[1..4], &[0, 0, 0]);
        }
        drop(game);
        let mut game = open();
        for &(x, y) in chunks.iter().rev() {
            game.seed_vehicle_chunk(x, y);
        }
        let after = census(&mut game);
        assert_eq!(before.len(), after.len());
        for (key, row) in before {
            assert_eq!(after.get(&key), Some(&row), "key {key}");
        }
        drop(game);
        std::fs::remove_file(path).unwrap();
    }
    assert!(total.iter().all(|n| *n > 0));
}
