//! Stock Build 42 applies two seeded Voronoi cutoffs to the map intensity.
//! The stock `Zombies/VoronoiNoise.lua` defaults each use one point per
//! lattice square and compare the two nearest squared distances.

const LAYERS: [(f64, f64); 2] = [(12.0, 0.15), (55.0, 0.08)];

pub(super) fn allows_population(seed: i64, (wx, wy): (i32, i32)) -> bool {
    LAYERS
        .into_iter()
        .enumerate()
        .all(|(layer, (scale, cutoff))| {
            let x = f64::from(wx) / scale;
            let y = f64::from(wy) / scale;
            distance_gap(seed.wrapping_add(layer as i64), x, y) >= cutoff
        })
}

fn distance_gap(seed: i64, x: f64, y: f64) -> f64 {
    let sx = x.floor() as i64;
    let sy = y.floor() as i64;
    let mut nearest = f64::INFINITY;
    let mut second = f64::INFINITY;
    for column in sx - 1..=sx + 1 {
        for row in sy - 1..=sy + 1 {
            let mut rng = lattice_random(seed, column, row);
            let dx = x - (column as f64 + random_double(&mut rng));
            let dy = y - (row as f64 + random_double(&mut rng));
            let distance = dx * dx + dy * dy;
            if distance < nearest {
                second = nearest;
                nearest = distance;
            } else if distance < second {
                second = distance;
            }
        }
    }
    second - nearest
}

const JAVA_MULTIPLIER: u64 = 0x5deece66d;
const JAVA_MASK: u64 = (1 << 48) - 1;

fn lattice_random(seed: i64, x: i64, y: i64) -> u64 {
    let key = seed ^ (1619 * x) ^ (31337 * y);
    let mixed = key.wrapping_pow(3).wrapping_mul(60493);
    let hash = (mixed ^ (mixed >> 13)) as i32;
    ((hash as i64 as u64) ^ JAVA_MULTIPLIER) & JAVA_MASK
}

fn random_double(state: &mut u64) -> f64 {
    let mut next_bits = |bits| {
        *state = (state.wrapping_mul(JAVA_MULTIPLIER).wrapping_add(11)) & JAVA_MASK;
        *state >> (48 - bits)
    };
    let mantissa = (next_bits(26) << 27) | next_bits(27);
    mantissa as f64 / (1_u64 << 53) as f64
}

#[test]
fn two_layer_masks_match_stock_42_23_cells() {
    // Stock ZombieVoronoi.evaluateCellCutoff, row-major, public map seed.
    let seed = i64::from(nec_proto::inventory::java_string_hash("CdWQCFayEdSBwSyJ"));
    assert_eq!(seed, -167343503);
    for (cx, cy, enabled, checksum) in [
        (41, 36, 395, 0x5511d354b74694e1),
        (32, 38, 563, 0x6a0e57d0b80a4fd5),
        (32, 45, 479, 0x3c137af5eb4dd203),
        (47, 43, 629, 0x51bca084a238e513),
        (39, 49, 463, 0x21a0573f483618e5),
        (34, 38, 388, 0x61b70ed62722f01e),
    ] {
        let mut count = 0;
        let mut hash = 0u64;
        for i in 0..1024 {
            let bit = u64::from(allows_population(seed, (cx * 32 + i % 32, cy * 32 + i / 32)));
            count += bit;
            hash = hash.wrapping_mul(31).wrapping_add(bit);
        }
        assert_eq!((count, hash), (enabled, checksum), "cell {cx},{cy}");
    }
}
