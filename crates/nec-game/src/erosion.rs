//! ErosionMain.initChunk and the seeded Noise2D fields used for native plants.
use crate::town_plants::PERMUTATION;
mod location;

pub fn square_roll(x: i32, y: i32, limit: u32) -> u32 {
    let n = location::ROLLS[y.unsigned_abs() as usize % 90][x.unsigned_abs() as usize % 90];
    ((f32::from(n) / 100.0 * limit as f32) as u32).min(limit.saturating_sub(1))
}

/// ErosionCategory.currentSeason with the split summer and autumn
/// displays used by NatureGeneric. Ground clamping follows this choice.
pub fn grass_season(x: i32, y: i32, (season, progress): (u8, f32)) -> u8 {
    let magic = square_roll(x, y, 100) as f32 / 100.0;
    match season {
        2 | 4 if progress >= 0.5 + magic / 2.0 => season + 1,
        2 | 4 if progress < magic / 2.0 => season - 1,
        1 if progress < magic => 5,
        _ => season,
    }
}

#[test]
fn multiplayer_grass_changes_season_by_location() {
    let summer = (2, 86.0 / 142.0);
    for (x, expected) in [(10716, 2), (10717, 2), (10718, 3)] {
        assert_eq!(grass_season(x, 9378, summer), expected);
        assert_eq!(grass_season(-x, 9468, summer), expected);
    }
    assert_eq!(grass_season(0, 9889, summer), 2);
    assert_eq!(grass_season(0, 9890, summer), 2);
}

fn layer(x: f32, y: f32, seed: i32) -> f32 {
    let shifted = |i: i32| i32::from(PERMUTATION[(i - seed).rem_euclid(256) as usize]);
    let fade = |t: f32| t * t * t * (t * (t * 6.0 - 15.0) + 10.0);
    let mix = |a: f32, b: f32, t: f32| a + t * (b - a);
    let fx = fade(x - x.floor());
    let fy = fade(y - y.floor());
    let x = (x.floor() as i32).rem_euclid(255);
    let y = (y.floor() as i32).rem_euclid(255);
    let at = |i, j| f32::from(PERMUTATION[shifted(shifted(i) + j) as usize]);
    let row = |j| mix(at(x, j), at(x + 1, j), fx);
    mix(row(y), row(y + 1), fy)
}

pub fn grass_fields(x: i32, y: i32) -> (u8, u8, u8) {
    let (a, b) = (x as f32 / 10.0, y as f32 / 10.0);
    let noise = (layer(a * 0.5, b * 0.5, 16) * 3.0
        + layer(a * 2.0, b * 2.0, 32) * 5.0
        + layer(a * 5.0, b * 5.0, 64) * 8.0) / 16.0 / 255.0;
    let pack = |v: f32| (v * 255.0 - 128.0) as i8 as u8;
    (pack(noise), pack(square_roll(x, y, 100) as f32 / 100.0), (noise * 100.0) as u8)
}

pub fn soil(wx: i32, wy: i32) -> (f32, f32, u8) {
    let (x, y) = (wx as f32 / 5.0, wy as f32 / 5.0);
    let field = |a, b, c| {
        (layer(x * 2.0, y * 2.0, a) * 3.0
            + layer(x * 1.6, y * 1.6, b) * 5.0
            + layer(x * 0.6, y * 0.6, c) * 8.0)
            / 16.0
            / 255.0
    };
    let moisture = field(96, 128, 144);
    let minerals = field(196, 255, 0);
    let bucket = |v: f32| ((v * 10.0) as u8).min(9);
    let (m, n) = (bucket(moisture), bucket(minerals));
    let wet = m >= 5;
    let rich = n >= 5;
    let depth = m.min(9 - m) + n.min(9 - n);
    let soil = 6 * u8::from(wet) + 3 * u8::from(rich) + u8::from(depth >= 5) + u8::from(depth >= 7);
    (moisture, minerals, soil)
}

#[test]
fn soil_matches_stock_western_boundary_chunks() {
    assert_eq!(soil(-6, 1230), (0.6236108, 0.49065724, 8));
    assert_eq!(soil(-6, 1231), (0.7158878, 0.43421134, 7));
    assert_eq!(soil(0, 1236), (0.6304368, 0.25702754, 7));
}
