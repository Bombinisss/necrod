use super::Game;

impl Game {
    pub(in crate::game) fn local_fire_heat(
        &self,
        [x, y, z]: [i32; 3],
        air: f32,
        wind: f32,
    ) -> (f32, f32) {
        let (mut warm_air, mut warm_wind) = (air, wind);
        let at = (x, y, z);
        for (source, radius) in self.nearby_fire_heat(at) {
            let dx = source.0 - x;
            let dy = source.1 - y;
            let squared = dx * dx + dy * dy;
            let radius = i32::from(radius);
            if squared >= radius * radius {
                continue;
            }
            let room = self.site(source).map(|square| square.room.is_some());
            let fraction = (1.0 - f64::from(squared).sqrt() / f64::from(radius)) as f32;
            let air_candidate = interpolate(air, fraction, room, 35.0);
            let wind_candidate = interpolate(wind, fraction, room, 35.0);
            if (air_candidate > warm_air || wind_candidate > warm_wind)
                && self.heat_line_clear(source, at)
            {
                warm_air = warm_air.max(air_candidate);
                warm_wind = warm_wind.max(wind_candidate);
            }
        }
        (warm_air, warm_wind)
    }
}

fn interpolate(ambient: f32, fraction: f32, source_room: Option<bool>, temperature: f32) -> f32 {
    let difference = ambient - 30.0;
    let modifier = match source_room {
        Some(true) => difference.clamp(-7.0, 7.0),
        Some(false) => difference.clamp(-15.0, 5.0),
        None => 0.0,
    };
    ambient + fraction * (temperature + modifier - ambient)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn thermal_heat_interpolates_from_each_ambient_with_source_room_limits() {
        assert_eq!(interpolate(5.0, 0.5, Some(false), 35.0), 12.5);
        assert_eq!(interpolate(5.0, 0.5, Some(true), 35.0), 16.5);
        assert_eq!(interpolate(5.0, 0.5, None, 35.0), 20.0);
        assert_eq!(interpolate(-10.0, 0.5, Some(false), 35.0), 5.0);
        assert_eq!(interpolate(40.0, 1.0, Some(false), 35.0), 40.0);
    }
}
