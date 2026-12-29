use super::{Rng, Road, Roads};
use std::collections::HashSet;
#[derive(Clone, Copy, Debug)]
pub(super) struct Segment {
    zone: [i32; 4],
    start: [f32; 2],
    delta: [f32; 2],
    width: i32,
    clip: [f32; 2],
}
impl Segment {
    fn clipped(mut self, wx: i32, wy: i32) -> Option<Self> {
        let mut lo = 0.0f32;
        let mut hi = 1.0f32;
        for (i, c) in [wx, wy].into_iter().enumerate() {
            let near = (c * 8) as f32 - self.start[i];
            let far = near + 8.;
            let d = self.delta[i];
            if d == 0. {
                if near > 0. || far < 0. {
                    return None;
                }
            } else {
                let (a, b) = (near / d, far / d);
                lo = lo.max(a.min(b));
                hi = hi.min(a.max(b));
                if hi < lo {
                    return None;
                }
            }
        }
        self.clip = [lo, hi];
        Some(self)
    }
    fn length(self) -> f32 {
        self.delta[0].hypot(self.delta[1])
    }
    pub(super) fn point(self, length: f32, t: f32) -> [f32; 2] {
        let f = (length * 0.5 / self.length()).min(0.5);
        let a = (self.clip[0] - f).max(f);
        let b = (self.clip[1] + f).min(1. - f);
        let u = a + (b - a) * t;
        [
            self.start[0] + u * self.delta[0],
            self.start[1] + u * self.delta[1],
        ]
    }
}

impl Road {
    pub fn zone_bounds(&self) -> [i32; 4] {
        self.segment.map_or(self.bounds, |seg| seg.zone)
    }

    pub fn width(&self) -> i32 {
        self.segment
            .map_or(self.bounds[2].min(self.bounds[3]), |seg| seg.width)
    }
    pub fn fits(&self, width: i32, length: i32) -> bool {
        self.width() >= width
            && self
                .segment
                .map_or(self.bounds[2].max(self.bounds[3]) >= length, |seg| {
                    seg.length() >= length as f32
                })
    }
    pub fn frame(&self, chunk: (i32, i32), length: f32, rng: &mut Rng) -> ([f32; 2], f32) {
        if let Some(seg) = self.segment {
            let t = rng.below(1 << 24) as f32 / (1 << 24) as f32;
            return (seg.point(length, t), seg.delta[0].atan2(-seg.delta[1]));
        }
        (
            self.center(chunk, length),
            if self.horizontal {
                std::f32::consts::FRAC_PI_2
            } else {
                0.
            },
        )
    }
}
impl Roads {
    pub(super) fn index_line(&mut self, map: &str, width: i32, points: &[(i32, i32)]) {
        if !(2..=128).contains(&width) {
            return;
        }
        let values: Vec<_> = points.iter().flat_map(|&(x, y)| [x, y]).collect();
        if values.iter().any(|v| v.unsigned_abs() > 100_000) {
            return;
        }
        let hash = values
            .iter()
            .flat_map(|i| i.to_le_bytes())
            .fold(0xcbf29ce484222325u64, |h, b| {
                (h ^ u64::from(b)).wrapping_mul(0x100000001b3)
            });
        let key = format!("story:road-line:{map}:{width}:{hash:016x}");
        let Some(zone) = crate::foraging::biomes::streets::diagonal_zone(points, width) else {
            return;
        };
        let mut used = HashSet::new();
        for pair in values.windows(4).step_by(2) {
            let (x, y, u, v) = (pair[0], pair[1], pair[2], pair[3]);
            if x == u && y == v {
                continue;
            }
            let d = (width % 2) as f32 * 0.5;
            let seg = Segment {
                zone: [zone.x, zone.y, i32::from(zone.width), i32::from(zone.height)],
                start: [x as f32 + d, y as f32 + d],
                delta: [(u - x) as f32, (v - y) as f32],
                width,
                clip: [0., 1.],
            };
            let pad = (width + 1) / 2;
            let bounds = [
                x.min(u) - pad,
                y.min(v) - pad,
                (u - x).abs() + 2 * pad,
                (v - y).abs() + 2 * pad,
            ];
            // Walk the long axis in half-chunk increments. Clip the
            // neighbouring cells exactly and keep the first intersecting
            // segment as Zone.getClippedSegmentOfPolyline does.
            let steps = ((u - x).abs().max((v - y).abs()) + 3) / 4;
            for i in 0..=steps {
                let p = seg.point(0., i as f32 / steps as f32);
                let [cx, cy] = p.map(|v| (v / 8.).floor() as i32);
                for wx in cx - 1..=cx + 1 {
                    for wy in cy - 1..=cy + 1 {
                        if used.contains(&(wx, wy)) {
                            continue;
                        }
                        let Some(segment) = seg.clipped(wx, wy) else {
                            continue;
                        };
                        used.insert((wx, wy));
                        self.by_chunk.entry((wx, wy)).or_default().push(Road {
                            key: key.clone(),
                            bounds,
                            horizontal: (u - x).abs() > (v - y).abs(),
                            segment: Some(segment),
                        });
                    }
                }
            }
        }
    }
}

#[test]
fn road_polyline_keeps_first_clip_width_and_shared_identity() {
    let mut roads = Roads::default();
    roads.index_line("test", 5, &[(0, 0), (20, 20), (20, 50)]);
    let r = &roads.by_chunk[&(1, 1)][0];
    assert!(r.fits(5, 28) && !r.fits(6, 5) && !r.fits(5, 29));
    // The upper end is limited by the bend, not just the chunk edge.
    let expected = (8.0 + 20.5) / 2.0 - 3.5 / std::f32::consts::SQRT_2;
    assert!(r
        .center((1, 1), 7.)
        .iter()
        .all(|n| (n - expected).abs() < 0.0001));
    let bend = &roads.by_chunk[&(2, 2)];
    assert_eq!(bend.len(), 1);
    assert_eq!(bend[0].segment.unwrap().delta, [20., 20.]);
    let next = &roads.by_chunk[&(2, 4)][0];
    assert_eq!(next.key, r.key);
    assert_eq!(next.zone_bounds(), r.zone_bounds());
    assert_ne!(next.zone_bounds(), next.bounds);
    assert_eq!(next.center((2, 4), 7.), [20.5, 36.]);
    assert!(!roads.by_chunk.contains_key(&(0, 4)));
}
