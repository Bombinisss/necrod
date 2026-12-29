//! Stock RoadGenerator. Each Delaunay edge produces two axis-aligned segments.
use super::*;

type Point = (i32, i32);
type Lines = HashMap<i32, Vec<(i32, i32)>>;
pub(super) struct Roads {
    horizontal: Lines,
    vertical: Lines,
    probability: f64,
    tiles: Vec<i32>,
}

// A and B share a Delaunay edge if some circle through them contains
// no other point. Each point bounds the centre along the perpendicular
// bisector. Intersect these intervals instead of building triangle objects.
fn neighbors(a: Point, b: Point, points: &[Point]) -> bool {
    let (dx, dy) = (i64::from(b.0 - a.0), i64::from(b.1 - a.1));
    let (mut lo, mut hi) = (f64::NEG_INFINITY, f64::INFINITY);
    for &(x, y) in points {
        let (u, v) = (i64::from(x - a.0), i64::from(y - a.1));
        let dot = u * (u - dx) + v * (v - dy);
        let cross = dx * v - dy * u;
        if cross == 0 {
            if dot < 0 {
                return false;
            }
        } else {
            let bound = dot as f64 / cross as f64;
            if cross > 0 {
                hi = hi.min(bound);
            } else {
                lo = lo.max(bound);
            }
            if lo >= hi {
                return false;
            }
        }
    }
    true
}

impl Roads {
    pub(super) fn load(root: &Path, tiles: &TileTable, seed: i64) -> io::Result<Self> {
        let src = fs::read_to_string(root.join("Roads.lua"))?;
        let config = table_after(&src, "worldgen[\"roads\"] =").ok_or_else(invalid)?;
        let rule = config.table("small_road").ok_or_else(invalid)?;
        let f = rule.table("feature").ok_or_else(invalid)?;
        let sprites = strings(f.table("f").ok_or_else(invalid)?, "main")
            .iter()
            .map(|s| tiles.sprite_id(s).ok_or_else(invalid))
            .collect::<io::Result<Vec<_>>>()?;
        if sprites.is_empty() {
            return Err(invalid());
        }
        let mut roads = Self {
            horizontal: Lines::new(),
            vertical: Lines::new(),
            probability: f.number("p").unwrap_or(1.),
            tiles: sprites,
        };
        let chance = rule.number("p").unwrap_or(0.0005);
        let cutoff = rule.number("filter_edge").unwrap_or(5e8);
        // WorldGenChunk starts its road-config seed offsets at 1000.
        let mut factors = Random::new(seed + 1000);
        let (fx, fy) = (factors.long(), factors.long());
        let mut points = vec![(-1, 9895), (12598, 901)];
        for x in -250i32..=250 {
            for y in -250i32..=250 {
                let mut rng = Random::new(
                    i64::from(x).wrapping_mul(fx) ^ i64::from(y).wrapping_mul(fy) ^ seed,
                );
                if (rng.bits(24) as f64) < chance * 16777216. {
                    points.push((x * 256 + rng.bits(8) as i32, y * 256 + rng.bits(8) as i32));
                }
            }
        }
        let norm = |(x, y): Point| i64::from(x).pow(2) + i64::from(y).pow(2);
        points.sort_unstable_by_key(|&p| (norm(p), p));
        points.dedup();
        for (i, &a) in points.iter().enumerate() {
            for &b in &points[..i] {
                if norm((a.0 - b.0, a.1 - b.1)) as f64 >= cutoff || !neighbors(a, b, &points) {
                    continue;
                }
                roads
                    .vertical
                    .entry(a.0)
                    .or_default()
                    .push((a.1.min(b.1), a.1.max(b.1)));
                roads
                    .horizontal
                    .entry(b.1)
                    .or_default()
                    .push((a.0.min(b.0), a.0.max(b.0)));
            }
        }
        for segments in roads
            .vertical
            .values_mut()
            .chain(roads.horizontal.values_mut())
        {
            segments.sort_unstable();
            segments.dedup();
        }
        Ok(roads)
    }

    pub(super) fn floor(&self, x: i32, y: i32, mut rng: Random) -> Option<i32> {
        // Overlapping roads share a random stream independent of the biome.
        let mut floor = None;
        for (lines, key, pos) in [(&self.vertical, x, y), (&self.horizontal, y, x)] {
            for &(start, end) in lines.get(&key).into_iter().flatten() {
                if !(start..=end).contains(&pos) {
                    continue;
                }
                let draw = ((u64::from(rng.bits(26)) << 27) | u64::from(rng.bits(27))) as f64
                    / 9007199254740992.;
                if draw < self.probability {
                    floor = Some(self.tiles[rng.index(self.tiles.len())]);
                }
            }
        }
        floor
    }
}

#[test]
fn road_edges_need_an_empty_circle() {
    let a = (-10, 0);
    let b = (10, 0);
    assert!(neighbors(a, b, &[a, b, (0, 1)]));
    assert!(!neighbors(a, b, &[a, b, (0, 1), (0, -1)]));
    assert!(!neighbors(a, b, &[a, b, (0, 0)]));
    assert!(neighbors(a, b, &[a, b, (0, 11), (0, -11)]));
}
