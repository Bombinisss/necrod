use super::Period;
use serde::{Deserialize, Serialize};

pub(super) const DEFAULT_CELLS: [i32; 4] = [-250, -250, 250, 250];

#[derive(Clone, Copy)]
struct MapBounds {
    inner: [i32; 4],
    half_diagonal: i32,
}

impl MapBounds {
    fn new([x0, y0, x1, y1]: [i32; 4]) -> Option<Self> {
        // ClimateManager expands the meta grid by 4,000 tiles on each side.
        let axis = |min: i32, max: i32| {
            let lo = min.checked_mul(256)?.checked_sub(4000)?;
            let hi = max.checked_mul(256)?.checked_add(4000)?;
            let span = hi.checked_sub(lo)?;
            (span > 0).then(|| (lo + span / 5, hi - span / 5, f64::from(span)))
        };
        let (left, right, width) = axis(x0, x1)?;
        let (top, bottom, height) = axis(y0, y1)?;
        Some(Self {
            inner: [left, top, right, bottom],
            half_diagonal: width.hypot(height) as i32 / 2,
        })
    }
}

impl Default for MapBounds {
    fn default() -> Self {
        Self::new(DEFAULT_CELLS).unwrap()
    }
}
const INITIAL_DELAY_MS: u64 = 50;

#[derive(Clone, Default, Serialize, Deserialize)]
pub(super) struct Thunder {
    #[serde(skip)]
    bounds: MapBounds,
    pub(super) active: bool,
    clouds: Vec<Cloud>,
    rng: u64,
}

#[derive(Clone, Serialize, Deserialize)]
struct Cloud {
    start: [i32; 2],
    end: [i32; 2],
    start_hours: f64,
    end_hours: f64,
    radius: f32,
    strength: f32,
    strike_chance: f32,
    // Stock saves the paths and lifetime, but not the animation timer.
    #[serde(skip)]
    next_ms: u64,
}

pub(super) struct Event {
    pub square: [i32; 2],
    pub effects: [u8; 3],
}

impl Thunder {
    pub(super) fn set_bounds(&mut self, cells: [i32; 4]) {
        self.bounds = MapBounds::new(cells).unwrap_or_default();
    }

    pub(super) fn clear(&mut self) {
        self.active = false;
        self.clouds.clear();
    }

    pub(super) fn begin(
        &mut self,
        hours: [f64; 2],
        now: u64,
        period: &Period,
        angle: f32,
        targets: &[[i32; 2]],
        seed: u64,
    ) {
        self.active = true;
        let [start_hours, end_hours] = hours;
        let tropical = period.flags(start_hours).0;
        if self.rng == 0 {
            self.rng = (seed ^ 0x7468_756e_6465_7231).max(1);
        }
        let rng = &mut self.rng;
        let count = if tropical { 1 } else { between(rng, 1, 3) };
        let strength = if tropical {
            1.0
        } else {
            period.strength.clamp(0.0, 1.0)
        };
        let radius = if tropical { 15000.0 } else { 8000.0 * strength };
        let strike_chance = if tropical { 0.8 } else { 0.6 * strength };
        let MapBounds { inner: [left, top, right, bottom], half_diagonal } = self.bounds;
        for index in 0..count {
            let heading = (f64::from(angle) + sample(rng) * 20.0 - 10.0).to_radians();
            let mut center = [
                between(rng, left, right),
                between(rng, top, bottom),
            ];
            if index == 0 && (tropical || strength > 0.7) {
                if targets.is_empty() {
                    continue;
                }
                center = targets[(sample(rng) * targets.len() as f64) as usize];
            }
            let point = |distance: i32| {
                [
                    (f64::from(center[0]) + f64::from(distance) * heading.cos()) as i32,
                    (f64::from(center[1]) + f64::from(distance) * heading.sin()) as i32,
                ]
            };
            let start = point(-(half_diagonal + between(rng, 1500, 7500)));
            let end = point(half_diagonal + between(rng, 1500, 7500));
            self.clouds.push(Cloud {
                start,
                end,
                start_hours,
                end_hours,
                radius,
                strength,
                strike_chance,
                next_ms: now + INITIAL_DELAY_MS,
            });
        }
    }

    pub(super) fn events(&mut self, hours: f64, now: u64) -> Vec<Event> {
        self.clouds.retain(|cloud| hours < cloud.end_hours);
        let mut events = Vec::new();
        let rng = &mut self.rng;
        for cloud in &mut self.clouds {
            if now < cloud.next_ms {
                continue;
            }
            let low = 3.5 - 3.0 * f64::from(cloud.strength);
            let high = 24.0 - 20.0 * f64::from(cloud.strength);
            // AnimTimer runs at a frame-normalized rate and initializes in 60 Hz ticks.
            let ticks = ((low + sample(rng) * (high - low)) * 60.0) as u64;
            cloud.next_ms = now + (ticks * 1000).div_ceil(60);
            let progress = ((hours - cloud.start_hours) / (cloud.end_hours - cloud.start_hours))
                .clamp(0.0, 1.0);
            let center: [i32; 2] = std::array::from_fn(|axis| {
                (f64::from(cloud.start[axis])
                    + f64::from(cloud.end[axis] - cloud.start[axis]) * progress)
                    as i32
            });
            let half = (cloud.radius * 0.5) as i32;
            let radius_roll = sample(rng);
            let radius = if radius_roll < 0.6 {
                half / 3
            } else if radius_roll < 0.9 {
                half / 4 * 3
            } else {
                half
            };
            let strike = sample(rng) < f64::from(cloud.strike_chance);
            let square = center.map(|axis| axis + between(rng, -radius, radius));
            let rumble = !strike || sample(rng) > 0.4;
            events.push(Event {
                square,
                effects: [strike.into(), strike.into(), rumble.into()],
            });
        }
        events
    }
}

fn sample(state: &mut u64) -> f64 {
    *state ^= *state << 13;
    *state ^= *state >> 7;
    *state ^= *state << 17;
    (*state >> 40) as f64 / f64::from(1u32 << 24)
}

fn between(state: &mut u64, min: i32, max: i32) -> i32 {
    min + (sample(state) * f64::from(max - min)) as i32
}

#[test]
fn custom_cloud_paths_use_both_map_axes_and_preserve_saved_paths() {
    let standard = MapBounds::default();
    assert_eq!(standard.inner, [-40800, -40800, 40800, 40800]);
    assert_eq!(standard.half_diagonal, 96166);
    let mut storm = Thunder::default();
    storm.set_bounds([-70, -40, 100, 25]);
    assert_eq!(storm.bounds.inner, [-11616, -9312, 19296, 5472]);
    assert_eq!(storm.bounds.half_diagonal, 28554);
    let period = Period {
        pattern: None,
        start: 0.0, end: 3.0, strength: 0.5, thunder: true,
        tropical: false, blizzard: false, staged_storm: false,
    };
    storm.begin([0.0, 3.0], 0, &period, 0.0, &[], 33);
    assert!(!storm.clouds.is_empty());
    let mut restored: Thunder = serde_json::from_slice(&serde_json::to_vec(&storm).unwrap()).unwrap();
    restored.set_bounds(DEFAULT_CELLS);
    for (cloud, saved) in storm.clouds.iter().zip(&restored.clouds) {
        let dx = f64::from(cloud.end[0] - cloud.start[0]);
        let dy = f64::from(cloud.end[1] - cloud.start[1]);
        assert!((60105.0..=72111.0).contains(&dx.hypot(dy)));
        assert_eq!((cloud.start, cloud.end), (saved.start, saved.end));
    }
}
