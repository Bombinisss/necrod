//! Rectangular ParkingStall zones. Read the shipped table assignments as data.
mod traffic;
#[cfg(test)]
mod model_audit;
use super::{Spawn, VehicleContent};
use crate::{loot::Rng, lua_table::table_after};
use std::{
    collections::{BTreeMap, HashMap},
    path::Path,
};

#[derive(Clone, Default)]
struct Zone {
    models: Vec<(String, i32, f32)>,
    quality: Option<f32>,
    part_damage: u32,
    key_chance: Option<u32>,
    rate: Option<u32>,
    normal: Option<u32>,
    special: Option<u32>,
    burnt: u32,
    over: u32,
    is_special: bool,
    is_burnt: bool,
    force: bool,
    random_angle: bool,
}
impl Zone {
    fn passes(&self, setting: u8, roll: u32) -> bool {
        let rate = self.rate.unwrap_or(16);
        let chance = match setting {
            2 => rate.div_ceil(10),
            3 => (rate * 2).div_ceil(3),
            4 => rate,
            5 => rate * 2,
            _ => return false,
        };
        self.force || roll <= chance
    }
    fn model(&self, rng: &mut Rng) -> Option<&(String, i32, f32)> {
        let sum: f32 = self.models.iter().map(|m| m.2).sum();
        let mut roll = (rng.below(1 << 24) as f32 / (1 << 24) as f32) * sum;
        for model in &self.models {
            if roll < model.2 {
                return Some(model);
            }
            roll -= model.2;
        }
        self.models.last()
    }
}
pub(super) struct Stall {
    zone: String,
    legacy: String,
    key: String,
    xy: [i32; 2],
    bounds: [i32; 4],
    direction: u8,
    fixed: bool,
}
#[derive(Default)]
pub(super) struct Parking {
    zones: BTreeMap<String, Zone>,
    specials: Vec<String>,
    jams: HashMap<(i32,i32), Vec<traffic::Jam>>,
    pub(super) stalls: HashMap<(i32, i32), Vec<Stall>>,
}
pub struct Parked {
    pub spawn: Spawn,
    pub skin: i32,
    pub rotation: [f32; 4],
    pub legacy_key: String,
    /// Values belong to the selected type, which may replace the map zone.
    pub special: bool,
    pub traffic_jam: bool,
    pub secondary: bool,
    pub quality: f32,
    pub part_damage: u32,
    pub key_chance: u32,
}
impl Parking {
    pub(super) fn load(media: &Path) -> Self {
        let data = std::fs::read_to_string(media.join("lua/shared/VehicleZoneDefinition.lua"))
            .unwrap_or_default();
        let mut out = Self::default();
        // VehicleType.initNormal stores literal Lua names. Map lookups
        // lower-case the requested zone, not the registered table keys.
        for line in data.lines() {
            let line = line.trim();
            // The four jam zones share a local model table in the stock Lua.
            let shared;
            let line = if let Some(entry) = line.strip_prefix("trafficjamVehicles[") {
                shared = format!("VehicleZoneDistribution.trafficjamw.vehicles[{entry}");
                &shared
            } else { line };
            let Some(line) = line.strip_prefix("VehicleZoneDistribution.") else {
                continue;
            };
            // The installed script weights the business fleet by aliasing
            // the completed table. Each alias is a separate special draw.
            if let Some((alias, source)) = line.split_once("= VehicleZoneDistribution.") {
                let source = source.trim().trim_end_matches(';').to_owned();
                let alias = alias.trim().to_owned();
                if let Some(zone) = out.zones.get(&source).cloned() {
                    out.zones.insert(alias, zone);
                }
                continue;
            }
            let Some((name, rest)) = line.split_once('.') else {
                continue;
            };
            if name.contains(' ') {
                continue;
            }
            let Some((field, value)) = rest.split_once('=') else {
                continue;
            };
            if field.trim() == "vehicles" && value.trim().trim_end_matches(';') == "trafficjamVehicles" {
                let models = out.zones.get("trafficjamw").map(|z| z.models.clone()).unwrap_or_default();
                out.zones.entry(name.to_owned()).or_default().models = models;
                continue;
            }
            let zone = out.zones.entry(name.to_owned()).or_default();
            let field = field.trim();
            let value = value.split(';').next().unwrap().trim();
            if let Some(model) = field
                .strip_prefix("vehicles[\"")
                .and_then(|v| v.strip_suffix("\"]"))
            {
                let Some(t) = table_after(value, "") else {
                    continue;
                };
                let weight = t.number("spawnChance").unwrap_or_default() as f32;
                if weight > 0. {
                    // ScriptBucketCollection resolves unqualified names in Base.
                    let model = if model.contains('.') { model.to_owned() } else { format!("Base.{model}") };
                    zone.models.retain(|m| m.0 != model);
                    zone.models.push((
                        model,
                        t.number("index").unwrap_or(-1.) as i32,
                        weight,
                    ));
                }
                continue;
            }
            match field {
                "baseVehicleQuality" => zone.quality = value.parse().ok(),
                "chanceToPartDamage" => zone.part_damage = value.parse().unwrap_or_default(),
                "chanceToSpawnKey" => zone.key_chance = value.parse().ok(),
                "spawnRate" => zone.rate = value.parse().ok(),
                "chanceToSpawnNormal" => zone.normal = value.parse().ok(),
                "chanceToSpawnSpecial" => zone.special = value.parse().ok(),
                "chanceOfOverCar" => zone.over = value.parse().unwrap_or_default(),
                "chanceToSpawnBurnt" => zone.burnt = value.parse().unwrap_or_default(),
                "specialCar" => zone.is_special = value == "true",
                "burntCar" => zone.is_burnt = value == "true",
                "forceSpawn" => zone.force = value == "true",
                "randomAngle" => zone.random_angle = value == "true",
                _ => {}
            }
        }
        out.specials = out
            .zones
            .iter()
            .filter(|(_, z)| z.is_special)
            .map(|(n, _)| n.clone())
            .collect();
        out
    }
    fn choose(&self, name: &str, rng: &mut Rng) -> Option<&Zone> {
        self.choose_type(name, rng, true)
    }

    fn choose_type(&self, name: &str, rng: &mut Rng, allow_normal: bool) -> Option<&Zone> {
        let mut z = self.zones.get(name)?;
        if rng.below(100) >= z.burnt {
            if allow_normal && z.is_special && rng.below(100) < z.normal.unwrap_or(80) {
                z = self.zones.get("parkingstall")?;
            }
            if !z.is_special
                && !z.is_burnt
                && rng.below(100) < z.special.unwrap_or(5)
                && !self.specials.is_empty()
            {
                z = self
                    .zones
                    .get(&self.specials[rng.below(self.specials.len() as u32) as usize])?;
            }
            if !z.is_burnt {
                return Some(z);
            }
        }
        self.zones.get(if rng.below(100) < 80 {
            "normalburnt"
        } else {
            "specialburnt"
        })
    }
    pub(super) fn add(&mut self, map: &str, line: &str, name: &str, [x, y, z, w, h]: [i32; 5]) {
        let zone = if name.is_empty() {
            "parkingstall".to_owned()
        } else {
            name.to_lowercase()
        };
        if z == 0 && zone.contains("trafficjam") {
            self.add_jam(map, &zone, [x,y,w,h]);
            return;
        }
        if z != 0 || !self.zones.contains_key(&zone) {
            return;
        }
        let direction = match line
            .split_once("Direction = \"")
            .and_then(|(_, v)| v.bytes().next())
        {
            Some(b'N') => 0,
            Some(b'W') => 1,
            Some(b'S') => 2,
            Some(b'E') => 3,
            _ => u8::from((4..=6).contains(&w) && (h <= 3 || h >= 6)),
        };
        let fixed = line.contains("FaceDirection = true");
        let (dx, dy) = if direction % 2 == 1 { (5, 3) } else { (3, 5) };
        let legacy = format!("{map}:{x}:{y}:{z}:{w}:{h}");
        for sy in ((y + dy / 2)..y + h).step_by(dy as usize) {
            for sx in ((x + dx / 2)..x + w).step_by(dx as usize) {
                self.stalls
                    .entry((sx.div_euclid(8), sy.div_euclid(8)))
                    .or_default()
                    .push(Stall {
                        key: format!("{legacy}:{sx}:{sy}"),
                        legacy: legacy.clone(),
                        zone: zone.clone(),
                        xy: [sx, sy],
                        bounds: [x, y, w, h],
                        direction,
                        fixed,
                    });
            }
        }
    }
}
// IsoChunk.RandomizeModel requests the table override. BaseVehicle
// ignores an out-of-range setter and selects a skin in createPhysics.
// The shipped McCoy entries request index 2 on single-skin scripts.
fn model_skin(index: i32, skins: usize, rng: &mut Rng) -> i32 {
    if (0..skins as i32).contains(&index) {
        index
    } else if index >= 0 && skins <= 1 {
        0
    } else {
        rng.below(skins.max(1) as u32) as i32
    }
}

impl VehicleContent {
    // RandomizedWorldBase.addVehicle uses getRandomVehicleType(zone, false).
    // Only the ordinary fallback for a specific type is disabled.
    pub(super) fn story_model(&self, zone: &str, rng: &mut Rng) -> Option<(String, i32, f32, bool)> {
        let selected = self.parking.choose_type(zone, rng, false)?;
        let (name, index, _) = selected.model(rng)?;
        let skin = model_skin(*index, self.scripts.get(name)?.skins, rng);
        Some((name.clone(), skin, selected.quality.unwrap_or(1.), selected.is_special))
    }

    pub fn road_model(&self, zone: &str, rng: &mut Rng) -> Option<(String, i32)> {
        let (name, index, _) = self.parking.zones.get(zone)?.model(rng)?;
        let script = self.scripts.get(name)?;
        let skin = model_skin(*index, script.skins, rng);
        Some((name.clone(), skin))
    }

    pub fn parked(&self, chunk: (i32, i32), rate: u8, seed: u64) -> Vec<Parked> {
        let Some(stalls) = self.parking.stalls.get(&chunk) else {
            return Vec::new();
        };
        stalls
            .iter()
            .filter_map(|s| {
                let hash = s
                    .key
                    .bytes()
                    .fold(seed, |h, b| h.wrapping_mul(31).wrapping_add(u64::from(b)));
                let mut rng = Rng::new(hash);
                let z = self.parking.choose(&s.zone, &mut rng)?;
                if !z.passes(rate, rng.below(100)) {
                    return None;
                }
                let (script, index, _) = z.model(&mut rng)?;
                let info = self.scripts.get(script)?;
                let skin = model_skin(*index, info.skins, &mut rng);
                let dir = if s.fixed {
                    s.direction
                } else {
                    s.direction % 2 + 2 * rng.below(2) as u8
                };
                let angle = if z.random_angle {
                    rng.below(1 << 24) as f32 / (1 << 24) as f32 * std::f32::consts::TAU
                } else {
                    (dir as f32 + 2.) * std::f32::consts::FRAC_PI_2
                };
                let (sin, cos) = (angle * 0.5).sin_cos();
                let [x, y, w, h] = s.bounds;
                let [sx, sy] = s.xy;
                let mut position = [sx as f32 + 0.5, sy as f32 + 0.5, 0.];
                let axis = (s.direction % 2) as usize;
                let edge = [y, x, (y + h), (x + w)][s.direction as usize];
                let a = 1 - axis;
                let center = if a == 0 { sx } else { sy };
                let sign = if s.direction < 2 { 1 } else { -1 };
                let desired = edge as f32 + sign as f32 * (info.extents[2] * 0.5 + 0.5);
                let neighbor = center + sign;
                let base = if (desired.floor() as i32 - center) * sign > 0
                    && neighbor.div_euclid(8) == center.div_euclid(8)
                {
                    neighbor
                } else {
                    center
                } as f32;
                position[a] = desired.clamp(base + 0.005, base + 0.995);
                let primary = Parked {
                    spawn: Spawn {
                        key: s.key.clone(),
                        script: script.clone(),
                        position,
                        facing_east: axis == 1,
                    },
                    skin,
                    rotation: [0., sin, 0., cos],
                    legacy_key: s.legacy.clone(),
                    special: z.is_special,
                    traffic_jam: false,
                    secondary: false,
                    quality: z.quality.unwrap_or(1.0),
                    part_damage: z.part_damage,
                    key_chance: z.key_chance.unwrap_or(70),
                };
                let secondary = if z.over > 0 && rng.below(100) <= z.over {
                    self.secondary_stall(s, position, &mut rng)
                } else {
                    None
                };
                Some((primary, secondary))
            })
            .flat_map(|(primary, extra)| std::iter::once(primary).chain(extra))
            .collect()
    }

    // IsoChunk.spawnVehicleRandomAngle runs even if the primary candidate
    // collided. Both use the normal overlap check in proposal order.
    fn secondary_stall(&self, stall: &Stall, position: [f32; 3], rng: &mut Rng) -> Option<Parked> {
        let z = self.parking.choose(&stall.zone, rng)?;
        let (script, index, _) = z.model(rng)?;
        let info = self.scripts.get(script)?;
        let skin = model_skin(*index, info.skins, rng);
        let [_, _, w, h] = stall.bounds;
        let horizontal = (4..=6).contains(&w) && (h <= 3 || h >= 6);
        let mut at = position.map(f32::floor);
        at[usize::from(horizontal)] += 0.5;
        let half = rng.below(1 << 24) as f32 / (1 << 24) as f32 * std::f32::consts::PI;
        let (sin, cos) = half.sin_cos();
        // This helper only sets the zone and model. No VehicleType,
        // primary alarm, rust or special-paint suppression is assigned.
        Some(Parked {
            spawn: Spawn {
                key: format!("{}:over", stall.key),
                script: script.clone(),
                position: at,
                facing_east: horizontal,
            },
            skin,
            rotation: [0., sin, 0., cos],
            legacy_key: stall.legacy.clone(),
            special: false,
            traffic_jam: false,
            secondary: true,
            quality: 1.,
            part_damage: 0,
            key_chance: 70,
        })
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn stock_inclusive_rolls_for_each_sandbox_level() {
        let z = Zone::default();
        assert_eq!(
            [1, 2, 3, 4, 5].map(|level| (0..100).filter(|r| z.passes(level, *r)).count()),
            [0, 3, 12, 17, 33]
        );
        let forced = Zone {
            force: true,
            ..Zone::default()
        };
        assert!(forced.passes(2, 99));
        assert!(!forced.passes(1, 0));
    }
    #[test]
    fn rectangular_stalls_cross_chunks_and_follow_the_authored_axis() {
        let mut p = Parking::default();
        p.zones.insert("parkingstall".into(), Zone::default());
        p.add("map", "", "", [5, 4, 0, 12, 5]);
        p.add("map", "Direction = \"E\"", "", [40, 8, 0, 5, 12]);
        let mut centers: Vec<_> = p.stalls.values().flatten().map(|s| s.xy).collect();
        centers.sort();
        assert_eq!(
            centers,
            [
                [6, 6],
                [9, 6],
                [12, 6],
                [15, 6],
                [42, 9],
                [42, 12],
                [42, 15],
                [42, 18]
            ]
        );
    }
    #[test]
    fn installed_parking_weights_and_seed_replay() {
        let media = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
        let c = VehicleContent::load(&media, "Muldraugh, KY");
        let p = &c.parking;
        let ordinary = &p.zones["parkingstall"];
        assert_eq!(ordinary.models.len(), 14);
        assert_eq!(
            ordinary
                .models
                .iter()
                .find(|m| m.0 == "Base.CarNormal")
                .unwrap()
                .2,
            20.
        );
        assert_eq!(p.zones["farm"].rate, Some(32));
        assert!(p.specials.iter().any(|s| s == "police"));
        assert_eq!(p.specials.len(), 16);
        assert_eq!(p.specials.iter().filter(|s| s.starts_with("business")).count(), 12);
        assert_eq!(p.zones["business12"].models, p.zones["business"].models);
        assert_eq!(p.zones["junkyard"].key_chance, Some(20));
        let mut rng = Rng::new(47);
        let count = (0..100000)
            .filter(|_| ordinary.model(&mut rng).unwrap().0 == "Base.CarNormal")
            .count();
        let expected = 2000000. / ordinary.models.iter().map(|v| v.2).sum::<f32>();
        assert!((count as f32 - expected).abs() < 500.);
        let slots = p.stalls.values().map(Vec::len).sum::<usize>();
        let parked = |seed| {
            p.stalls
                .keys()
                .flat_map(|&chunk| c.parked(chunk, 4, seed))
                .map(|p| {
                    (
                        p.spawn.key,
                        p.spawn.script,
                        p.spawn.position,
                        p.skin,
                        p.rotation,
                    )
                })
                .collect::<Vec<_>>()
        };
        let cars = parked(4242);
        eprintln!(
            "parking slots={slots} cars={} zones={} models={} normal={count}",
            cars.len(),
            p.zones.len(),
            p.zones.values().map(|z| z.models.len()).sum::<usize>()
        );
        assert_eq!(cars, parked(4242));
        assert_ne!(cars, parked(4243));
        assert!(slots > 1000 && cars.len() > slots / 10);
        assert!(
            cars.iter()
                .map(|v| &v.1)
                .collect::<std::collections::HashSet<_>>()
                .len()
                > 10
        );
    }
}

#[test]
fn road_type_selection_skips_normal_fallback_but_retains_special_and_burnt() {
    let media = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
    let content = VehicleContent::load(&media, "Muldraugh, KY");
    let mut rng = Rng::new(9413);
    let mut bins = [0; 3];
    for _ in 0..100_000 {
        let (model, _, _, special) = content.story_model("police", &mut rng).unwrap();
        assert!(special && matches!(model.as_str(), "Base.PickUpVanLightsPolice"
            | "Base.CarLightsPolice" | "Base.VanSeats_Prison"));
        let (_, _, quality, special) = content.story_model("good", &mut rng).unwrap();
        if !special { assert_eq!(quality, 1.1); }
        bins[0] += usize::from(special);
        bins[1] += usize::from(content.story_model("bad", &mut rng).unwrap().3);
        bins[2] += usize::from(content.story_model("junkyard", &mut rng).unwrap().0.contains("Burnt"));
    }
    eprintln!("story good-special bad-special junkyard-burnt {bins:?}/100000");
    assert!((4500..5500).contains(&bins[0]));
    assert!((800..1200).contains(&bins[1]));
    assert!((38500..41500).contains(&bins[2]));
}
