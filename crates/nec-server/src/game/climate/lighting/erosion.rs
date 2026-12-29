use nec_proto::connection::ErosionSeason;

pub(super) use nec_game::town_plants::PERMUTATION;

pub(super) fn extreme_offset(year: i32, winter: bool, config: &ErosionSeason) -> f32 {
    let origin = if winter { 64 } else { 128 };
    let strength = season_noise(origin + year, origin, config.seeds)
        + season_noise(origin, origin + year, config.seeds) - 1.0;
    (config.difference / 2) as f32 * strength
}

pub(super) fn season_noise(x: i32, y: i32, seeds: [i32; 3]) -> f32 {
    let mut total = 0.0;
    for (seed, (frequency, amplitude)) in seeds.into_iter().zip([(8, 2.0), (6, 4.0), (4, 6.0)]) {
        let seed = seed.rem_euclid(256);
        let shifted = |index: i32| {
            i32::from(PERMUTATION[(index - seed).rem_euclid(256) as usize])
        };
        // The yearly samples land on integer lattice points at all three frequencies.
        let x = (x * frequency).rem_euclid(255);
        let y = (y * frequency).rem_euclid(255);
        let value = PERMUTATION[shifted(shifted(x) + y) as usize];
        total += f32::from(value) * amplitude;
    }
    total / 12.0 / 255.0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_yearly_offsets_match_the_stock_noise_tables() {
        for (year, winter, expected) in [
            (1992, true, 0.5156863),
            (1993, false, 0.327451),
            (1993, true, -0.5901961),
        ] {
            assert!((extreme_offset(year, winter, &ErosionSeason::default()) - expected).abs() < 1e-6);
        }
    }
}
