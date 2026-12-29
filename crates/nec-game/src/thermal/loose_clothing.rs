use nec_proto::classes::ClothingTail;

#[derive(Debug, Clone, Copy)]
pub enum WetDry {
    Unknown,
    Dryer,
    Wetter(f32),
}

/// Stock Clothing.updateWetness. Thermal layers use a separate per-body update.
pub fn update(
    tail: &mut ClothingTail,
    world_hour: f32,
    wet_dry: WetDry,
    equipped: bool,
    has_coverage: bool,
    break_when_wet: bool,
) -> bool {
    if !has_coverage {
        tail.wetness = None;
        return false;
    }
    let current = tail.wetness.unwrap_or(0.0);
    let last = tail
        .last_wetness_update
        .filter(|&last| last.is_finite() && last >= 0.0)
        .map_or(world_hour, |last| last.min(world_hour));
    let hours = world_hour - last;
    if hours < 1.0 / 60.0 {
        if tail.last_wetness_update != Some(last) {
            tail.last_wetness_update = Some(last);
        }
        return false;
    }
    tail.last_wetness_update = Some(world_hour);
    let wetness = match wet_dry {
        WetDry::Unknown => current,
        WetDry::Dryer => current - hours * if equipped { 40.0 } else { 20.0 },
        WetDry::Wetter(rain) if rain >= 0.1 => current + rain * hours * 100.0,
        WetDry::Wetter(_) => current,
    }
    .clamp(0.0, 100.0);
    tail.wetness = (wetness > 0.0).then_some(wetness);
    break_when_wet && current >= 100.0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn loose_wetness_uses_one_game_minute_and_caps_both_directions() {
        let mut tail = ClothingTail {
            wetness: Some(50.0),
            last_wetness_update: Some(1.0),
            ..Default::default()
        };
        assert!(!update(&mut tail, 1.01, WetDry::Dryer, false, true, false));
        assert_eq!(tail.wetness, Some(50.0));
        assert!(!update(&mut tail, 1.5, WetDry::Dryer, false, true, false));
        assert_eq!(tail.wetness, Some(40.0));
        assert!(!update(
            &mut tail,
            2.0,
            WetDry::Wetter(0.09),
            false,
            true,
            false
        ));
        assert_eq!(tail.wetness, Some(40.0));
        assert!(!update(
            &mut tail,
            3.0,
            WetDry::Wetter(0.7),
            false,
            true,
            true
        ));
        assert_eq!(tail.wetness, Some(100.0));
        assert!(update(&mut tail, 3.5, WetDry::Dryer, true, true, true));
        assert_eq!(tail.wetness, Some(80.0));
    }
}
