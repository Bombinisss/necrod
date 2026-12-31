//! Directional rectangular jams. The stock generator restarts its grid
//! and the optional 10% gate independently in each intersecting chunk.
use super::*;

pub(super) struct Jam {
    key: String,
    zone: String,
    direction: u8,
    random: bool,
    bounds: [i32; 4],
}

impl Parking {
    pub(super) fn add_jam(&mut self, map: &str, name: &str, bounds: [i32; 4]) {
        let zone = name.strip_prefix('r').unwrap_or(name);
        let direction = match zone {
            "trafficjamn" => 0,
            "trafficjamw" => 1,
            "trafficjams" => 2,
            "trafficjame" => 3,
            _ => return, // the two malformed names on the stock map also fall through
        };
        let [x, y, w, h] = bounds;
        for cx in x.div_euclid(8)..=(x + w - 1).div_euclid(8) {
            for cy in y.div_euclid(8)..=(y + h - 1).div_euclid(8) {
                self.jams.entry((cx, cy)).or_default().push(Jam {
                    key: format!("jam:{map}:{name}:{x}:{y}:{w}:{h}:{cx}:{cy}"),
                    zone: zone.into(),
                    direction,
                    random: zone != name,
                    bounds,
                });
            }
        }
    }
}

fn fraction(rng: &mut Rng) -> f32 {
    rng.below(1 << 24) as f32 / (1 << 24) as f32
}

impl VehicleContent {
    pub fn has_parking(&self, chunk: (i32, i32)) -> bool {
        self.parking.stalls.contains_key(&chunk) || self.parking.jams.contains_key(&chunk)
    }

    pub fn traffic(&self, chunk: (i32, i32), seed: u64) -> Vec<Parked> {
        let mut entries = Vec::new();
        for j in self.parking.jams.get(&chunk).into_iter().flatten() {
            let hash = j
                .key
                .bytes()
                .fold(seed, |h, b| h.wrapping_mul(31).wrapping_add(b as u64));
            let mut rng = Rng::new(hash);
            if j.random && rng.below(100) >= 10 {
                continue;
            }
            let [x, y, w, h] = j.bounds;
            let horizontal = j.direction % 2 == 1;
            let (dx, dy) = if horizontal { (6, 3) } else { (3, 6) };
            let (left, top) = (8 * chunk.0, 8 * chunk.1);
            let mut sy = y + dy / 2;
            let mut x0 = x + dx / 2;
            while sy < top {
                sy += dy;
            }
            while x0 < left {
                x0 += dx;
            }
            while sy < (top + 8).min(y + h) {
                for sx in (x0..(left + 8).min(x + w)).step_by(dx as usize) {
                    let Some(z) = self.parking.choose(&j.zone, &mut rng) else {
                        continue;
                    };
                    if rng.below(100) > 80 {
                        continue;
                    }
                    let Some((script, _, _)) = z.model(&mut rng) else {
                        continue;
                    };
                    let Some(info) = self.scripts.get(script) else {
                        continue;
                    };
                    let position = [
                        sx as f32 + fraction(&mut rng),
                        sy as f32 + fraction(&mut rng),
                        0.,
                    ];
                    // Jam placement overwrites RandomizeModel's skin with Next(count - 1).
                    let skin = rng.below((info.skins.max(1) - 1) as u32) as i32;
                    let distance = [y + h - sy, x + w - sx, sy - y, sx - x][j.direction as usize];
                    let turn = (distance as f32 / 20.).min(2.) * fraction(&mut rng);
                    let angle =
                        (j.direction as f32 + 2.) * std::f32::consts::FRAC_PI_2 - 0.25 + turn;
                    let (sin, cos) = ((angle % std::f32::consts::TAU) * 0.5).sin_cos();
                    entries.push(Parked {
                        spawn: Spawn {
                            key: format!("{}:{sx}:{sy}", j.key),
                            script: script.clone(),
                            position,
                            facing_east: horizontal,
                        },
                        skin,
                        rotation: [0., sin, 0., cos],
                        legacy_key: j.key.clone(),
                        special: false,
                        traffic_jam: true,
                        secondary: false,
                        quality: z.quality.unwrap_or(1.),
                        part_damage: z.part_damage,
                        key_chance: z.key_chance.unwrap_or(70),
                    });
                }
                // N/S use 6+Next(-1,1) within this chunk only. Next(1) is always zero.
                sy += if horizontal {
                    3
                } else {
                    5 + rng.below(2) as i32
                };
            }
        }
        entries
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn installed_jams_match_stock_gate_geometry_and_models() {
        let media = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
        let mut c = VehicleContent::load(&media, "Muldraugh, KY");
        let p = &c.parking;
        let mut chunks: Vec<_> = p.jams.keys().copied().collect();
        chunks.sort();
        for dir in ["trafficjamn", "trafficjams", "trafficjame", "trafficjamw"] {
            let z = &p.zones[dir];
            assert_eq!(z.models.len(), 14);
            assert_eq!(z.burnt, 80);
            assert_eq!(z.key_chance, Some(20));
            assert_eq!(z.quality, Some(0.3));
            assert!(z.models.iter().all(|(m, _, _)| c.scripts.contains_key(m)));
        }
        let mut models = std::collections::BTreeMap::new();
        let mut seen = std::collections::HashSet::new();
        for chunk in chunks.iter().copied() {
            let cars = c.traffic(chunk, 4242);
            let replay = c.traffic(chunk, 4242);
            assert_eq!(cars.len(), replay.len());
            for (v, r) in cars.iter().zip(replay) {
                assert!(seen.insert(v.spawn.key.clone()), "{}", v.spawn.key);
                let [x, y, _] = v.spawn.position;
                assert_eq!((x as i32 / 8, y as i32 / 8), chunk);
                assert_eq!(v.spawn.position, r.spawn.position);
                assert_eq!(v.spawn.script, r.spawn.script);
                assert_eq!(v.rotation, r.rotation);
                assert!((0..(c.scripts[&v.spawn.script].skins as i32 - 1).max(1)).contains(&v.skin));
                *models.entry(v.spawn.script.clone()).or_insert(0usize) += 1;
            }
        }
        eprintln!(
            "jam chunks={} proposals={} models={} {:?}",
            chunks.len(),
            seen.len(),
            models.len(),
            models
        );
        assert!(seen.len() > 1000);
        // Single authored stall per chunk. Stock rolls 81% per stall and
        // independently gates a random zone once for the whole chunk.
        c.parking.add("test", "", "trafficjamw", [0, 0, 0, 6, 3]);
        c.parking.add("test", "", "rtrafficjamw", [8, 0, 0, 6, 3]);
        let mut regular = 0;
        let mut random = 0;
        let mut burnt = 0;
        for seed in 0..100_000 {
            let cars = c.traffic((0, 0), seed);
            regular += cars.len();
            burnt += cars
                .iter()
                .filter(|v| v.spawn.script.contains("Burnt"))
                .count();
            random += c.traffic((1, 0), seed).len();
        }
        eprintln!("jam regular={regular} burnt={burnt} random={random}");
        assert!(regular.abs_diff(81000) < 650);
        assert!(random.abs_diff(8100) < 450);
        assert!((burnt as f64 / regular as f64 - 0.8).abs() < 0.01);
    }
}
