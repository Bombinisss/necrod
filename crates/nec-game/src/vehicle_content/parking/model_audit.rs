use super::*;

// Optional live reference exported by the unmodified stock script manager
// and VehicleZoneDistribution. Keep the fixture outside the game assets.
#[test]
fn installed_model_skin_distribution() {
    let c = VehicleContent::load(&crate::find_media_dir().unwrap(), "Muldraugh, KY");
    let p = &c.parking;
    let mut invalid = Vec::new();
    if let Some(path) = std::env::var_os("NECROD_STOCK_VEHICLE_TABLE") {
        let src = std::fs::read_to_string(path).unwrap();
        let mut rows = 0;
        let mut zones = 0;
        for line in src.lines() {
            let f = line.split('|').collect::<Vec<_>>();
            match f[0] {
                "MODEL" => {
                    let z = &p.zones[f[1]];
                    let model = z.models.iter().find(|m| m.0 == f[2]);
                    let skins = c.scripts.get(f[2]).map(|s| s.skins);
                    if !model.is_some_and(|m| {
                        m.1 == f[3].parse::<i32>().unwrap() && m.2 == f[4].parse::<f32>().unwrap()
                    }) || skins != f[5].parse().ok()
                    {
                        invalid.push(format!("{line} private={model:?} skins={skins:?}"));
                    }
                    rows += 1;
                }
                "ZONE" => {
                    let z = &p.zones[f[1]];
                    assert_eq!(z.models.len(), f[2].parse::<usize>().unwrap(), "{line}");
                    assert_eq!((z.is_special, z.is_burnt), (f[3] == "true", f[4] == "true"));
                    assert_eq!(
                        (z.normal, z.special, z.burnt, z.rate),
                        (
                            f[5].parse().ok(),
                            f[6].parse().ok(),
                            f[7].parse().unwrap_or(0),
                            f[8].parse().ok()
                        ),
                        "{line}"
                    );
                    zones += 1;
                }
                _ => {}
            }
        }
        assert_eq!((rows, zones), (944, 55));
        eprintln!("checked {rows} stock rows in {zones} tables");
    }
    for name in ["luxuryDealership", "middleClass"] {
        assert!(p.zones.contains_key(name));
        assert!(!p.zones.contains_key(&name.to_lowercase()));
    }
    let mut total = 0;
    let mut bins = 0;
    for (zone_id, (name, z)) in p.zones.iter().enumerate() {
        let mut rng = Rng::new(782 + zone_id as u64);
        let mut counts = BTreeMap::new();
        let mut bad = 0;
        let draws = 100_000;
        for _ in 0..draws {
            let (model, skin) = c.road_model(name, &mut rng).unwrap();
            if !(0..c.scripts[&model].skins.max(1) as i32).contains(&skin) {
                bad += 1;
            }
            *counts.entry((model, skin)).or_insert(0_u32) += 1;
        }
        if bad > 0 {
            invalid.push(format!("{name}: {bad} invalid skins"));
        }
        let sum = z.models.iter().map(|m| f64::from(m.2)).sum::<f64>();
        for (model, index, weight) in &z.models {
            let skins = c.scripts[model].skins.max(1) as i32;
            let choices = if (0..skins).contains(index) {
                *index..*index + 1
            } else {
                0..skins
            };
            let prob = f64::from(*weight) / sum / choices.len() as f64;
            let mean = prob * f64::from(draws);
            let tolerance = 6.0 * (mean * (1.0 - prob)).sqrt() + 1.;
            for skin in choices {
                let found = counts.remove(&(model.clone(), skin)).unwrap_or_default();
                if (f64::from(found) - mean).abs() > tolerance {
                    invalid.push(format!(
                        "{name}/{model} skin {skin}: expected {mean:.2}, got {found}"
                    ));
                }
                bins += 1;
            }
        }
        total += draws;
    }
    eprintln!("tables={} draws={total} bins={bins}", p.zones.len());
    assert!(invalid.is_empty(), "{invalid:#?}");
}

#[test]
fn stock_zone_replacements_before_model_selection() {
    let p = Parking::load(&crate::find_media_dir().unwrap());
    // VehicleType.getRandomVehicleType first substitutes burnt (80:20).
    // A special that becomes normal can subsequently select any special,
    // including its original table. Business aliases each occupy one slot.
    let mut rng = Rng::new(0x4243);
    for (name, base, normal, burnt, random_special) in [
        ("parkingstall", 0.95, 0., 0., 0.05),
        ("junkyard", 0.57, 0., 0.4, 0.03),
        ("police", 0.30, 0.665, 0., 0.035),
        ("business", 0.20, 0.76, 0., 0.04),
        ("trailerpark", 0.8, 0., 0.2, 0.),
    ] {
        let mut expected = BTreeMap::new();
        for (key, prob) in [
            (name, base),
            ("parkingstall", normal),
            ("normalburnt", burnt * 0.8),
            ("specialburnt", burnt * 0.2),
        ] {
            *expected.entry(key).or_insert(0.0_f64) += prob;
        }
        assert_eq!(p.specials.len(), 16);
        for key in &p.specials {
            *expected.entry(key.as_str()).or_default() += random_special / 16.;
        }
        let mut seen = HashMap::new();
        for _ in 0..100_000 {
            let selected = p.choose(name, &mut rng).unwrap();
            *seen.entry(std::ptr::from_ref(selected)).or_insert(0_u32) += 1;
        }
        for (key, prob) in expected {
            let count = seen.remove(&std::ptr::from_ref(&p.zones[key])).unwrap_or(0);
            let mean = 100_000. * prob;
            if prob > 0. {
                eprintln!("ZONE {name} -> {key} {count} expected={mean:.1}");
            }
            assert!(
                (f64::from(count) - mean).abs() <= 6. * (mean * (1. - prob)).sqrt() + 1.,
                "{name}/{key} {count}/{mean}"
            );
        }
        assert!(seen.is_empty());
    }
}

#[test]
fn trailer_park_secondary_uses_resolved_square_and_inclusive_gate() {
    let mut c = VehicleContent::load(&crate::find_media_dir().unwrap(), "");
    c.parking.add("test", "", "trailerpark", [10, 10, 0, 5, 3]);
    let mut ordinary = 0;
    let mut extras = 0;
    for seed in 0..100_000 {
        let v = c.parked((1, 1), 5, seed);
        if v.is_empty() {
            continue;
        }
        let first = &v[0];
        assert!(!first.secondary);
        if first.part_damage == 20 {
            ordinary += 1;
        }
        if let Some(extra) = v.get(1) {
            assert_eq!(v.len(), 2);
            assert_eq!(first.part_damage, 20);
            assert!(extra.secondary && extra.spawn.facing_east);
            assert_eq!(
                extra.spawn.position,
                [first.spawn.position[0].floor(), 11.5, 0.]
            );
            assert_ne!(extra.spawn.key, first.spawn.key);
            extras += 1;
        }
    }
    eprintln!("trailer park eligible={ordinary} secondary={extras}");
    assert!((25_000..28_000).contains(&ordinary));
    assert!((extras as f64 - ordinary as f64 * 0.11).abs() < 300.);
}
