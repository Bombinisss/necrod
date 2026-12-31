use super::*;
use crate::lua_table::{table_after, Value};
use std::f32::consts::{FRAC_PI_2, PI};
use RoadKind::*;

impl Roads {
    pub(super) fn load_professions(&mut self, media: &Path) {
        let Ok(src) =
            std::fs::read_to_string(media.join("lua/server/Vehicles/ProfessionVehicles.lua"))
        else {
            return;
        };
        // Resolve definitions in source order. Aliases refer to the current
        // table, repeated models are weights, and later definitions win.
        let mut rest = src.as_str();
        while let Some((line, tail)) = rest.split_once('\n') {
            let current = rest;
            rest = tail;
            let Some((name, rhs)) = line.trim().strip_prefix("ProfessionVehicles.")
                .and_then(|s| s.split_once(" = ")) else { continue };
            if let Some(target) = rhs.strip_prefix("ProfessionVehicles.") {
                if let Some(pool) = self.swaps.get(target).cloned() {
                    self.swaps.insert(name.into(), pool);
                }
                continue;
            }
            if rhs != "{" { continue; }
            let Some(table) = table_after(current, &format!("ProfessionVehicles.{name} =")) else {
                continue;
            };
            let names = |values: Vec<Value>| values.into_iter().filter_map(|v| match v {
                Value::Str(s) => Some(s),
                _ => None,
            }).collect::<Vec<_>>();
            let mut regions = HashMap::new();
            for (region, list) in table.fields {
                if let Value::Table(models) = list {
                    regions.insert(region, names(models.array));
                }
            }
            if !regions.is_empty() {
                self.swaps.insert(name.into(), regions);
            }
            self.professions.insert(name.into(), names(table.array));
        }
    }
    pub(in crate::vehicle_content) fn index_regions(&mut self, src: &str) {
        for line in src
            .lines()
            .map(|s| s.split("--").next().unwrap_or_default())
            .filter(|s| s.contains("type = \"Region\""))
        {
            let Some(name) = line
                .split_once("name = \"")
                .and_then(|(_, s)| s.split_once('"'))
                .map(|(n, _)| n)
            else {
                continue;
            };
            if let [Some(x), Some(y), Some(0), Some(w), Some(h)] =
                [" x =", " y =", " z =", " width =", " height ="].map(|s| number_field(line, s))
            {
                self.regions.push((
                    [x, y, x.saturating_add(w), y.saturating_add(h)],
                    name.into(),
                ));
            }
        }
    }
}

pub struct RoadLayout {
    pub kind: RoadKind,
    pub cars: Vec<StoryCar>,
    pub center: [f32; 2],
    pub axis: f32,
    pub side: f32,
    pub utility: usize,
    pub trailer: Option<usize>,
    pub unique: Option<String>,
}
impl RoadLayout {
    pub fn point(&self, right: f32, along: f32) -> [f32; 2] {
        let (s, c) = self.axis.sin_cos();
        [
            self.center[0] + right * c - along * s,
            self.center[1] + right * s + along * c,
        ]
    }
}

fn hitch([x, _, z]: [f32; 3], yaw: f32) -> [f32; 2] {
    let (s, c) = yaw.sin_cos();
    [x * c + z * s, z * c - x * s]
}

impl VehicleContent {
    /// ProfessionVehicles.CheckSwap runs on the vehicle square.
    pub fn patrol_models(&self, x: i32, y: i32) -> &[String] {
        self.police_models(x, y, false)
    }

    // ProfessionVehicles.lua aliases PickUpVanLightsCarpenter to VanCarpenter.
    pub fn carpenter_models(&self, x: i32, y: i32, alternate: bool) -> &[String] {
        self.spawn_models("VanCarpenter", x, y, alternate)
    }

    pub fn spawn_models(&self, script: &str, x: i32, y: i32, alternate: bool) -> &[String] {
        let name = script.strip_prefix("Base.").unwrap_or(script);
        let Some(pool) = self.roads.swaps.get(name) else { return &[] };
        if alternate {
            pool.get("Alternate")
        } else {
            self.profession_region(x, y).and_then(|r| pool.get(r)).or_else(|| pool.get("General"))
        }.map(Vec::as_slice).unwrap_or_default()
    }

    pub fn unique_profession_model(&self, model: &str) -> bool {
        self.roads.professions.get("UniqueVehicles")
            .is_some_and(|models| models.iter().any(|name| name == model))
    }

    fn police_models(&self, x: i32, y: i32, van: bool) -> &[String] {
        let name = if van { "PickUpVanLightsPolice" } else { "CarLightsPolice" };
        self.spawn_models(name, x, y, false)
    }

    pub fn profession_region(&self, x: i32, y: i32) -> Option<&str> {
        self.roads
            .regions
            .iter()
            .find(|([a, b, c, d], _)| (*a..*c).contains(&x) && (*b..*d).contains(&y))
            .map(|(_, n)| n.as_str())
            .filter(|&n| n != "General")
    }

    pub fn smash_model(&self, script: &mut String, skin: &mut i32, index: usize) -> bool {
        let Some(face) = ["front", "rear", "left", "right"].get(index) else { return false };
        let Some(row) = self.roads.smashed.get(script) else { return false };
        let Some(replacement) = row.get(*face).filter(|s| self.scripts.contains_key(*s)) else {
            return false;
        };
        script.clone_from(replacement);
        if let Some(n) = row.get("skin").and_then(|s| s.parse::<i32>().ok()).filter(|v| *v >= 0) {
            *skin = n;
        }
        true
    }

    pub fn road_layout(
        &self,
        kind: RoadKind,
        road: &Road,
        chunk: (i32, i32),
        rng: &mut Rng,
    ) -> Option<RoadLayout> {
        let (center, axis) = road.frame(chunk, kind.length(), rng);
        let axis = axis + if rng.below(2) == 0 { PI } else { 0. };
        // These spawners rotate every element together. Their vehicles
        // point north in the unrotated frame, without independent jitter.
        let rotated = matches!(
            kind,
            ChangingTire | CarCrashCorpse | CarCrashDeer | RoadKill | RoadKillSmall
        );
        let axis = if rotated {
            axis + (rng.below(1 << 24) as f32 / (1 << 24) as f32 - 0.5) * PI / 3.
        } else {
            axis
        };
        let side = if rng.below(2) == 0 { 1. } else { -1. };
        let utility = if kind == UtilityVehicle {
            rng.below(7) as usize
        } else {
            0
        };
        let mut scene = RoadLayout {
            kind,
            cars: vec![],
            center,
            axis,
            side,
            utility,
            trailer: None,
            unique: None,
        };
        // Positions are in VehicleStorySpawner coordinates before the road rotation.
        let mut specs = vec![];
        let perpendicular = side * FRAC_PI_2;
        let edge = if side > 0. { 3 } else { 2 };
        match kind {
            CarCrash | AmbulanceCrash => {
                let hit = kind == CarCrash && rng.below(3) == 0;
                specs.push((
                    if kind == CarCrash {
                        "bad"
                    } else {
                        "Base.VanAmbulance"
                    },
                    0.,
                    1.,
                    PI,
                    hit.then_some(0),
                ));
                specs.push(("bad", 0., -2.5, perpendicular, hit.then_some(edge)));
            }
            BurntCar => specs.push(("normalburnt", 0., 0., PI, Some(3))),
            FlippedCrash | CrashHorde => {
                specs.push((
                    if rng.below(5) == 0 {
                        "normalburnt"
                    } else {
                        "bad"
                    },
                    0.,
                    0.,
                    PI,
                    Some(rng.below(4) as usize),
                ));
            }
            BanditRoad => {
                specs.push(("bad", 0., 2., PI, Some(0)));
                specs.push(("bad", 0., -1.5, perpendicular, None));
            }
            CarCrashCorpse | RoadKill | CarCrashDeer => specs.push(("bad", 0., 2.5, PI, Some(0))),
            RoadKillSmall | AnimalOnRoad | HerdOnRoad => {}
            UtilityVehicle => {
                specs.push((
                    [
                        "Base.VanUtility",
                        "police",
                        "fire",
                        "ranger",
                        "carpenter",
                        "postal",
                        "fossoil",
                    ][utility],
                    0.,
                    -2.,
                    PI,
                    None,
                ));
                // RVSUtilityVehicle clears storyParams and stores only zone.
                // Its subsequent elements require a vehicle1 parameter, but
                // the vehicle callback only sets a local variable (42.22.2).
            }
            TrailerCrash | AnimalTrailerOnRoad => {
                specs.push(("Base.PickUpVan", 0., -1.5, PI, Some(0)));
                specs.push(("bad", 0., -5., perpendicular, Some(edge)));
                let model = if kind == AnimalTrailerOnRoad {
                    ["Base.Trailer_Livestock", "Base.Trailer_Horsebox"][rng.below(2) as usize]
                } else if rng.below(6) == 0 {
                    "Base.TrailerAdvert"
                } else {
                    [
                        "Base.Trailer",
                        "Base.TrailerCover",
                        "Base.Trailer_Livestock",
                    ][rng.below(3) as usize]
                };
                scene.trailer = Some(2);
                specs.push((model, 0., 4., PI, None));
            }
            ConstructionSite => specs.push((
                ["Base.PickUpTruck", "Base.VanUtility"][rng.below(2) as usize],
                -side * 2.,
                0.,
                PI,
                None,
            )),
            DeadEnd => specs.push((
                [
                    "Base.CarNormal",
                    "Base.CarStationWagon",
                    "Base.CarStationWagon2",
                    "Base.SUV",
                ][rng.below(4) as usize],
                -side * 2.,
                0.,
                PI,
                None,
            )),
            RichJerk => specs.push(("Base.CarLuxury", -side * 2., 0., PI, None)),
            Plonkies => specs.push(("Base.StepVan_Plonkies", -side * 2., 0., PI, None)),
            ChangingTire => specs.push(("good", -side * 1.5, 0., PI, None)),
            PoliceBlockade | PoliceBlockadeShooting => {
                let (x, y) = if road.width() >= 10 {
                    (2.5, 0.)
                } else {
                    (1.5, 1.)
                };
                // The spawner chooses one family. CheckSwap resolves each car separately.
                let van = rng.below(3) == 0;
                for k in [-1., 1.] {
                    let [a, b] = scene.point(k * x, -k * y);
                    let pool = self.police_models(a.floor() as i32, b.floor() as i32, van);
                    let model = pool.get(rng.below(pool.len() as u32) as usize)
                        .map(String::as_str)
                        .filter(|m| self.scripts.contains_key(*m))
                        .unwrap_or(if van { "Base.PickUpVanLightsPolice" } else { "Base.CarLightsPolice" });
                    specs.push((model, k * x, -k * y, k * perpendicular, None));
                }
            }
            RegionalProfessionVehicle => {
                let name = self.profession_region(center[0] as i32, center[1] as i32)?;
                let models = self.roads.professions.get(name)?;
                let model = models.get(rng.below(models.len() as u32) as usize)?;
                if self.unique_profession_model(model) {
                    scene.unique = Some(model.clone());
                }
                specs.push((model.as_str(), 0., 0., PI, None));
            }
        }
        let mut lead = None;
        for (i, (model, right, along, heading, damage)) in specs.into_iter().enumerate() {
            let (mut script, mut skin, zone_quality, special) = if model.starts_with("Base.") {
                let def = self.scripts.get(model)?;
                (model.to_owned(), rng.below(def.skins.max(1) as u32) as i32, None, false)
            } else {
                let (name, skin, quality, special) = self.story_model(model, rng)?;
                (name, skin, Some(quality), special)
            };
            let mut pos = scene.point(right, along);
            let mut pending_face = None;
            let mut blood = [0; 4];
            let mut smashed = false;
            let flip = matches!(kind, FlippedCrash | CrashHorde);
            if let Some(index) = damage {
                if zone_quality.is_some() && !self.spawn_models(
                    &script, pos[0].floor() as i32, pos[1].floor() as i32, false
                ).is_empty() {
                    pending_face = Some(index);
                } else {
                    smashed = self.smash_model(&mut script, &mut skin, index);
                }
                if flip {
                    let min = if kind == FlippedCrash { 30 } else { 70 };
                    blood = std::array::from_fn(|_| (min + rng.below(100 - min)) as u8);
                } else if !matches!(kind, BurntCar | BanditRoad)
                    && !(i == 0 && matches!(kind, TrailerCrash | AnimalTrailerOnRoad))
                {
                    blood[index] = 100;
                }
            }
            let roll = rng.below(1 << 24) as f32 / (1 << 24) as f32;
            let yaw = if scene.trailer == Some(i) {
                // addTrailer uses the lead's eight-way direction, then addVehicle
                // applies a separate ±0.5 radian draw. Align hitches before setAngles.
                let tow: f32 = lead?;
                let step = PI / 4.;
                let initial = (tow / step).round() * step + roll - 0.5;
                let front = &scene.cars[0].spawn;
                if let (Some(a), Some(b)) = (
                    self.scripts[&front.script].trailer_hitch,
                    self.scripts[&script].trailer_hitch,
                ) {
                    let [ax, ay] = hitch(a, tow);
                    let [bx, by] = hitch(b, initial);
                    pos = [front.position[0] + ax - bx, front.position[1] + ay - by];
                }
                if kind == TrailerCrash && rng.below(3) == 0 {
                    let angle = (90. + rng.below(20000) as f32 / 1000.).to_radians();
                    // Stock replaces Euler Y while retaining X and Z. Both
                    // are ±π on the other branch of the XYZ decomposition.
                    if initial.cos() < 0. { PI - angle } else { angle }
                } else {
                    initial
                }
            } else if kind == RegionalProfessionVehicle {
                // ProfessionVehicles.OnCreateRegion passes a square and an
                // eight-way facing to LuaManager.addVehicleDebug.
                pos = pos.map(f32::floor);
                let step = PI / 4.;
                let yaw = heading - axis + (roll - 0.5) * PI / 3.;
                (yaw / step).round() * step + rng.below(40000) as f32 / 100000. - 0.2
            } else {
                heading - axis + if rotated { 0. } else { (roll - 0.5) * PI / 3. }
            };
            if i == 0 {
                lead = Some(yaw);
            }
            let (s, c) = (yaw * 0.5).sin_cos();
            let [x, y] = pos;
            scene.cars.push(StoryCar {
                smashed,
                zone_quality,
                special,
                pending_face,
                spawn: Spawn {
                    key: format!("{}:{i}", road.key),
                    script,
                    position: [x, y, if flip { 0.25 } else { 0. }],
                    facing_east: road.horizontal,
                },
                rotation: if flip { [s, 0., c, 0.] } else { [0., s, 0., c] },
                skin,
                blood,
            });
        }
        Some(scene)
    }
}

#[test]
fn road_layouts_use_installed_models_and_consistent_frames() {
    let media = crate::find_media_dir().unwrap();
    let content = VehicleContent::load(&media, "Muldraugh, KY");
    // Independent stock script values include the model origin as well as
    // the local attachment. Position checks alone cannot catch wrong scales.
    for (model, expected) in [
        ("Base.PickUpVanSmashedFront", -1.1813 * 1.82),
        ("Base.TrailerAdvert", (1.3216 + 0.1813) * 1.82),
        ("Base.Trailer_Livestock", (1.3841 + 0.3697) * 1.65),
    ] {
        let local = content.scripts[model].trailer_hitch.unwrap();
        assert!((local[2] - expected).abs() < 0.0001, "{model}");
    }
    let mut road = Road {
        key: "test".into(),
        bounds: [10, 20, 90, 10],
        horizontal: true,
        segment: None,
    };
    let mut seen = std::collections::HashSet::new();
    assert!(content.carpenter_models(10592, 12402, false).iter().any(|m| m == "Base.PickUpVanYingsWood"));
    assert!(content.unique_profession_model("Base.VanJohnMcCoy"));
    assert!(content.carpenter_models(0, 0, true).iter().any(|m| m == "Base.PickUpVanLightsKentuckyLumber"));
    let mut utilities = std::collections::HashSet::new();
    let mut bent = 0;
    let mut aligned = 0;
    let mut lighter = false;
    let mut missing = std::collections::HashSet::new();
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
            if kind == RegionalProfessionVehicle {
                continue;
            }
            for seed in 1..96 {
                let Some(layout) = content.road_layout(kind, &road, (6, 3), &mut Rng::new(seed))
                else {
                    missing.insert(kind);
                    continue;
                };
                seen.insert(kind);
                if matches!(kind, ChangingTire | CarCrashCorpse | CarCrashDeer | RoadKill | RoadKillSmall) {
                    let deviation = layout.axis.cos().abs();
                    assert!(deviation <= 0.50001);
                    assert!(deviation > 0.000001);
                    if let Some(car) = layout.cars.first() {
                        let yaw = car.rotation[1].atan2(car.rotation[3]) * 2.;
                        assert!((yaw + layout.axis).cos() < -0.99999);
                    } else {
                        assert_eq!(kind, RoadKillSmall);
                    }
                }
                if matches!(kind, PoliceBlockade | PoliceBlockadeShooting) {
                    assert_eq!(layout.cars.len(), 2);
                    assert!([true, false].into_iter().any(|van| {
                        let models = content.police_models(50, 25, van);
                        layout.cars.iter().all(|c| models.contains(&c.spawn.script))
                    }));
                }
                if kind == UtilityVehicle {
                    assert_eq!(layout.cars.len(), 1);
                    assert!(layout.trailer.is_none());
                    utilities.insert(layout.utility);
                }
                if let Some(i) = layout.trailer {
                    assert!(i < layout.cars.len());
                    let world = |car: &StoryCar| {
                        let def = &content.scripts[&car.spawn.script];
                        let yaw = car.rotation[1].atan2(car.rotation[3]) * 2.;
                        let offset = def.trailer_hitch.unwrap_or_else(|| panic!("no hitch {}", car.spawn.script));
                        let [x, y] = hitch(offset, yaw);
                        [x + car.spawn.position[0], y + car.spawn.position[1]]
                    };
                    let a = world(&layout.cars[0]);
                    let b = world(&layout.cars[i]);
                    if (a[0]-b[0]).hypot(a[1]-b[1]) > 0.001 {
                        assert_eq!(kind, TrailerCrash);
                        let q = layout.cars[i].rotation;
                        let yaw = (2. * q[1].atan2(q[3])).to_degrees();
                        assert!((69.999..=110.001).contains(&yaw));
                        bent += 1;
                    } else if kind == TrailerCrash {
                        aligned += 1;
                    }
                    if matches!(kind, TrailerCrash | AnimalTrailerOnRoad) {
                        assert_eq!(layout.cars[0].blood, [0; 4]);
                        assert_eq!(layout.cars[1].blood.iter().sum::<u8>(), 100);
                    }
                }
                if kind == BanditRoad {
                    assert_eq!(layout.cars[0].blood, [0; 4]);
                }
                if matches!(kind, FlippedCrash | CrashHorde) {
                    let min = if kind == FlippedCrash { 30 } else { 70 };
                    for blood in layout.cars[0].blood {
                        assert!((min..100).contains(&blood));
                        lighter |= blood < 70;
                    }
                }
                for car in layout.cars {
                    assert!(content.scripts.contains_key(&car.spawn.script));
                    assert!((car.rotation.iter().map(|v| v * v).sum::<f32>() - 1.).abs() < 1e-5);
                }
            }
        }
    }
    for ([x, y, _, _], name) in &content.roads.regions {
        if name != "Rosewood" {
            continue;
        }
        road.bounds = [*x, *y, 50, 5];
        if let Some(layout) = content.road_layout(
            RegionalProfessionVehicle,
            &road,
            ((x + 15) / 8, y / 8),
            &mut Rng::new(1),
        ) {
            assert_eq!(layout.cars.len(), 1);
            let car = &layout.cars[0];
            assert!(car.spawn.position.iter().all(|v| v.fract() == 0.));
            let yaw = 2. * car.rotation[1].atan2(car.rotation[3]);
            let step = PI / 4.;
            assert!((yaw - (yaw / step).round() * step).abs() <= 0.20001);
            seen.insert(RegionalProfessionVehicle);
            break;
        }
    }
    assert_eq!(
        seen.len(),
        23,
        "missing {missing:?}, seen {seen:?}, utilities {utilities:?}"
    );
    assert!(lighter && bent > 0 && aligned > bent);
    assert_eq!(utilities.len(), 7, "{utilities:?}");
    assert!(missing.is_empty(), "{missing:?}");
}
