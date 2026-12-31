use super::*;

fn installed() -> LootTables {
    LootTables::from_items_dir(&crate::find_media_dir().unwrap().join("lua/server/Items")).unwrap()
}

#[test]
fn installed_room_caps_and_required_lists_apply_to_separate_containers() {
    let tables = installed();
    for (tile, expected) in [
        ("furniture_storage_02_8", "PoliceStorageGuns"),
        ("furniture_storage_02_4", "PoliceStorageArmor"),
    ] {
        let mut counts = HashMap::new();
        let matches = |_, names: &[String]| names.iter().any(|s| s == tile);
        let settings = Roll {
            location: Some(&matches),
            ..Roll::unmodified(1.)
        };
        tables.fill_room(
            Some("policegunstorage"),
            "locker",
            &mut Rng::new(42),
            settings,
            Some(&mut counts),
            &mut |_, _| Spawn::Added,
        );
        assert_eq!(counts, HashMap::from([(expected.into(), 1)]));
    }
    let mut mixed = HashMap::new();
    for expected in ["PoliceStorageAmmunition", "PoliceStorageArmor"] {
        tables.fill_room(
            Some("policestorage"),
            "locker",
            &mut Rng::new(42),
            Roll {
                location: Some(&|_, names| names.iter().any(|s| s == "furniture_storage_02_4")),
                ..Roll::unmodified(1.)
            },
            Some(&mut mixed),
            &mut |_, _| Spawn::Added,
        );
        assert_eq!(mixed.get(expected), Some(&1));
    }
    for (room, expected) in [
        (
            "gymstorage",
            &[
                "SportStorageBalls",
                "SportStorageRacquets",
                "SportStorageWeights",
            ][..],
        ),
        ("attic", &["CrateTools", "CrateToolsOld"][..]),
    ] {
        let mut counts = HashMap::new();
        let mut rng = Rng::new(42);
        for _ in 0..60 {
            tables.fill_room(
                Some(room),
                "cardboardbox",
                &mut rng,
                Roll::unmodified(1.),
                Some(&mut counts),
                &mut |_, _| Spawn::Added,
            );
        }
        for list in expected {
            assert_eq!(counts.get(*list), Some(&1), "{room}/{list}");
        }
    }
    let mut rng = Rng::new(42);
    let mut counts = HashMap::new();
    for _ in 0..2 {
        tables.fill_room(
            Some("policestorage"),
            "locker",
            &mut rng,
            Roll::unmodified(1.),
            Some(&mut counts),
            &mut |_, _| Spawn::Added,
        );
    }
    assert_eq!(counts["PoliceStorageGuns"], 1);
    assert_eq!(counts["PoliceStorageAmmunition"], 1);
    let mut counts = HashMap::new();
    for _ in 0..60 {
        tables.fill_room(
            Some("policestorage"),
            "unlisted",
            &mut rng,
            Roll::unmodified(1.),
            Some(&mut counts),
            &mut |_, _| Spawn::Added,
        );
    }
    assert_eq!(counts["PoliceEvidence"], 1);
    assert_eq!(counts["PoliceFileBox"], 59);
}

#[test]
fn installed_cabinets_boxes_and_police_storage_use_stock_pools() {
    let tables = installed();
    for (room, kind, list, lo, hi) in [
        ("all", "cardboardbox", "CrateRandomJunk", 105, 165),
        (
            "policeoffice",
            "filingcabinet",
            "PoliceFilingCabinet",
            920,
            980,
        ),
        ("policearchive", "filingcabinet", "PoliceEvidence", 25, 75),
        (
            "policestorage",
            "metal_shelves",
            "PoliceStorageAmmunition",
            450,
            550,
        ),
        (
            "policegunstorage",
            "locker",
            "PoliceStorageAmmunition",
            1000,
            1000,
        ),
        ("clothingstore", "unlisted", "ClothingRack", 1000, 1000),
        ("all", "filingcabinet", "FilingCabinetGeneric", 1000, 1000),
    ] {
        let mut chosen = 0;
        let mut delivered = 0;
        for seed in 1..=1000 {
            let mut counts = HashMap::new();
            let mut items = 0;
            tables.fill_room(
                Some(room),
                kind,
                &mut Rng::new(seed),
                Roll::unmodified(1.),
                Some(&mut counts),
                &mut |_, _| {
                    items += 1;
                    Spawn::Added
                },
            );
            if counts.contains_key(list) {
                chosen += 1;
                delivered += items;
            }
        }
        assert!(
            (lo..=hi).contains(&chosen),
            "{room}/{kind}: {chosen} {list}"
        );
        assert!(delivered > 0, "{list}");
    }
    assert!(tables.procedural["FilingCabinetGeneric"]
        .items
        .contains(&("Clipboard".into(), 10.)));
    assert!(tables.procedural["PoliceStorageAmmunition"]
        .items
        .contains(&("Bullets9mmBox".into(), 50.)));
}

#[test]
fn installed_handbags_and_zombie_pockets_use_updated_weights() {
    let tables = installed();
    for name in ["Handbag", "Purse"] {
        let bag = &tables.story_bags[name];
        for (item, weight) in [
            ("NutritionistMag", 0.05),
            ("CigarettePack", 3.),
            ("CigaretteSingle", 3.),
        ] {
            assert!(bag.items.contains(&(item.into(), weight)), "{name}/{item}");
        }
    }
    for kind in ["inventorymale", "inventoryfemale"] {
        let mut rng = Rng::new(20261218);
        let mut packs = 0;
        let mut singles = 0;
        for _ in 0..20_000 {
            tables.fill(None, kind, &mut rng, &mut |item, _| {
                match item {
                    "CigarettePack" => packs += 1,
                    "CigaretteSingle" => singles += 1,
                    _ => (),
                };
                Spawn::Added
            });
        }
        assert!((860..1140).contains(&packs), "{kind} packs {packs}");
        assert!((310..490).contains(&singles), "{kind} singles {singles}");
    }
}

#[test]
fn installed_vehicle_magazines_roll_in_the_authored_parts() {
    let data = vehicles::VehicleLoot::load(&crate::find_media_dir().unwrap());
    for (model, part, weight) in [
        ("StepVan_SouthEasternHosp", "GloveBox", 0.05),
        ("StepVanAirportCatering", "GloveBox", 0.05),
        ("StepVan_MarineBites", "GloveBox", 0.05),
        ("StepVan_MobileLibrary", "TruckBed", 0.5),
        ("StepVan_MobileLibrary", "TrailerTrunk", 0.5),
    ] {
        let mut rng = Rng::new(100);
        let dist = &data.choose(model, 0, 0, &mut rng).expect(model)[part];
        assert!(
            dist.items.contains(&("NutritionistMag".into(), weight)),
            "{model}/{part}"
        );
        let mut hits = 0;
        for _ in 0..10000 {
            vehicles::VehicleLoot::fill(dist, &mut rng, Roll::unmodified(1.), |item, _| {
                if item == "NutritionistMag" {
                    hits += 1;
                }
                Spawn::Added
            });
        }
        assert!(hits > 0, "{model}/{part}");
    }
}

#[test]
fn changed_4223_containers_resolve_and_can_produce_stock_items() {
    let media = crate::find_media_dir().unwrap();
    let data = crate::GameData::load(&media, "Muldraugh, KY").unwrap();
    let tables = &data.loot;
    for (room, kind) in [
        ("all", "cardboardbox"),
        ("attic", "cardboardbox"),
        ("captainoffice", "filingcabinet"),
        ("captainoffice", "locker"),
        ("changeroom", "cardboardbox"),
        ("clothingstore", "other"),
        ("detectiveoffice", "filingcabinet"),
        ("evidenceroom", "filingcabinet"),
        ("gymstorage", "cardboardbox"),
        ("interrogationroom", "filingcabinet"),
        ("policearchive", "filingcabinet"),
        ("policeoffice", "filingcabinet"),
        ("policegunstorage", "filingcabinet"),
        ("policegunstorage", "locker"),
        ("policegunstorage", "metal_shelves"),
        ("policegunstorage", "militarylocker"),
        ("policegunstorage", "other"),
        ("policestorage", "filingcabinet"),
        ("policestorage", "locker"),
        ("policestorage", "metal_shelves"),
        ("policeswat", "filingcabinet"),
    ] {
        let distribution = &tables.rooms[room].containers[kind];
        assert!(!distribution.procedural_lists.is_empty());
        for entry in &distribution.procedural_lists {
            assert!(
                tables.procedural.contains_key(&entry.name),
                "{room}/{kind}: {}",
                entry.name
            );
        }
        let mut delivered = std::collections::HashSet::new();
        let container = if kind == "other" { "unlisted" } else { kind };
        for seed in 1..=256 {
            tables.fill_room(
                Some(room),
                container,
                &mut Rng::new(seed),
                Roll::unmodified(1.0),
                Some(&mut HashMap::new()),
                &mut |name, _| {
                    if data.items.lookup(name).is_some() {
                        delivered.insert(name.to_owned());
                        Spawn::Added
                    } else {
                        Spawn::Unsupported
                    }
                },
            );
        }
        assert!(!delivered.is_empty(), "{room}/{kind}");
        if room == "changeroom" {
            assert!(delivered.contains("Hat_Sweatband") && delivered.contains("BathTowel"));
        }
    }
}

fn car_key_paths<'a>(
    tables: &'a LootTables,
    mut pending: Vec<(String, &'a Distribution)>,
) -> (std::collections::BTreeSet<String>, usize) {
    use std::collections::{BTreeSet, HashSet};
    let mut seen = HashSet::new();
    let mut keys = BTreeSet::new();
    while let Some((path, dist)) = pending.pop() {
        let root = path.split('/').next().unwrap().to_owned();
        if !seen.insert((root.clone(), std::ptr::from_ref(dist))) {
            continue;
        }
        for (item, _) in &dist.items {
            let name = item.strip_prefix("Base.").unwrap_or(item);
            if name == "CarKey" {
                if keys.insert(root.clone()) {
                    eprintln!("car key reachable via {path}");
                }
            }
            if let Some(nested) = tables.story_bags.get(name) {
                pending.push((format!("{path}/{name}"), nested));
            }
        }
        for list in &dist.procedural_lists {
            pending.push((
                format!("{path}/{}", list.name),
                &tables.procedural[&list.name],
            ));
        }
        for nested in [dist.junk.as_deref(), dist.bags.as_deref()]
            .into_iter()
            .flatten()
        {
            pending.push((path.clone(), nested));
        }
    }
    (keys, seen.len())
}

#[test]
fn installed_story_bag_vehicle_key_paths() {
    let data = crate::GameData::load(&crate::find_media_dir().unwrap(), "Muldraugh, KY").unwrap();
    let tables = &data.loot;
    let (keys, count) = car_key_paths(
        tables,
        tables
            .story_bags
            .iter()
            .map(|(name, d)| (name.clone(), d))
            .collect(),
    );
    eprintln!(
        "bags={} lists={count} keys={keys:?}",
        tables.story_bags.len()
    );
    for name in [
        "Bag_FannyPackFront",
        "Tacklebox",
        "Briefcase",
        "Bag_Satchel_Leather",
        "Handbag",
        "Purse",
    ] {
        assert!(keys.contains(name), "{name}");
    }
    // Explicit prefills that still use the no-picker helper must not be
    // allowed to mint an unbound key after a change to the installed tables.
    for name in [
        "Bag_BurglarBag",
        "Bag_MoneyBag",
        "Bag_WeaponBag",
        "Bag_SurvivorBag",
        "Bag_FoodCanned",
        "Bag_MedicalBag",
        "Bag_ProtectiveCaseBulkyAmmo",
    ] {
        assert!(tables.story_bags.contains_key(name), "{name}");
        assert!(!keys.contains(name), "requires vehicle picker: {name}");
    }
}

#[test]
fn installed_stash_vehicle_key_paths() {
    use std::collections::BTreeSet;
    let data = crate::GameData::load(&crate::find_media_dir().unwrap(), "Muldraugh, KY").unwrap();
    let tables = &data.loot;
    let mut roots = BTreeSet::new();
    let mut bags = BTreeSet::new();
    let mut pending = Vec::new();
    for stash in data.world.stashes().values() {
        let Some(table) = stash.spawn_table.as_deref() else {
            continue;
        };
        if roots.insert(table) {
            let room = &tables.rooms[table];
            for (name, dist) in &room.containers {
                pending.push((format!("{table}/{name}"), dist));
            }
        }
        // ItemSpawner runs the bag's own list after the cache-specific draw.
        for container in &stash.containers {
            let Some(item) = container.item.as_deref() else {
                continue;
            };
            let name = item.strip_prefix("Base.").unwrap_or(item);
            bags.insert(name);
            if let Some(dist) = tables.stash_bag(table, name, container.kind.as_deref()) {
                pending.push((format!("standalone {name}/{table}"), dist));
            }
            if let Some(dist) = tables.story_bags.get(name) {
                pending.push((format!("standalone {name}"), dist));
            }
        }
    }
    let (keys, count) = car_key_paths(tables, pending);
    eprintln!(
        "stashes={} tables={roots:?} bags={bags:?} lists={} keys={keys:?}",
        data.world.stashes().len(),
        count
    );
    assert_eq!(
        (data.world.stashes().len(), roots.len(), bags.len()),
        (125, 11, 4)
    );
    assert_eq!(
        keys,
        BTreeSet::from(
            ["GunCache1", "ShotgunCache1", "SurvivorCacheBigBuilding"].map(str::to_owned)
        )
    );
}
