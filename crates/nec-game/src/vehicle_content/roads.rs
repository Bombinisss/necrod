//! Road story placement for rectangular and polyline Nav zones.
mod selection;
pub use selection::{RoadContext, RoadKind};
mod lines;
mod layouts;
pub use layouts::RoadLayout;
use super::{number_field, Spawn, VehicleContent};
use crate::loot::Rng;
use lines::Segment;
use std::collections::HashMap;
use std::path::Path;

#[derive(Default)]
pub(super) struct Roads {
    by_chunk: HashMap<(i32, i32), Vec<Road>>,
    ranches: Vec<[i32; 4]>,
    regions: Vec<([i32;4],String)>,
    professions: HashMap<String,Vec<String>>,
    swaps: HashMap<String, HashMap<String, Vec<String>>>,
    smashed: HashMap<String, HashMap<String, String>>,
}

#[derive(Clone, Debug)]
pub struct Road {
    pub key: String,
    pub bounds: [i32; 4],
    pub horizontal: bool,
    segment: Option<Segment>,
}

pub struct StoryCar {
    /// BaseVehicle.setSmashed only replaces a vehicle when the face has a mapping.
    pub smashed: bool,
    pub zone_quality: Option<f32>,
    pub special: bool,
    /// A regional substitution must precede the face-specific wreck lookup.
    pub pending_face: Option<usize>,
    pub spawn: Spawn,
    pub skin: i32,
    pub rotation: [f32; 4],
    pub blood: [u8; 4],
}

impl Roads {
    pub(super) fn load(&mut self, media: &Path) {
        self.load_professions(media);
        let text =
            std::fs::read_to_string(media.join("lua/shared/Definitions/SmashedCarDefinitions.lua"))
                .unwrap_or_default();
        for line in text.lines() {
            let Some((car, rest)) = line
                .trim()
                .strip_prefix("SmashedCarDefinitions.cars[\"")
                .and_then(|s| s.split_once("\"]."))
            else {
                continue;
            };
            if let Some((k, v)) = rest.split_once('=') {
                self.smashed.entry(car.into()).or_default().insert(
                    k.trim().into(),
                    v.trim().trim_end_matches(';').trim_matches('"').into(),
                );
            }
        }
    }
    pub(super) fn index_streets(&mut self, map: &str, directory: &Path) {
        use crate::foraging::biomes::streets::{visit, Nav};
        if let Err(err) = visit(&[directory.to_owned()], |zone| match zone {
            Nav::Rect(bounds) => self.index_rectangle(map, bounds),
            Nav::Line(points, width) => self.index_line(map, width, &points),
        }) {
            eprintln!("vehicle stories: {map}: {err}");
        }
    }

    pub(super) fn index_ranches(&mut self, zones: &str) {
        for line in zones.lines().filter(|l| l.contains(r#"type = "Ranch""#) && !l.contains("geometry =")) {
            let [Some(x), Some(y), Some(0), Some(w), Some(h)] =
                [" x = ", " y = ", " z = ", " width = ", " height = "]
                    .map(|s| number_field(line, s))
            else {
                continue;
            };
            self.ranches.push([x, y, w, h]);
        }
    }

    fn index_rectangle(&mut self, map: &str, [x, y, w, h]: [i32; 4]) {
        if !(2..15).contains(&w.min(h)) || w.max(h) <= 30 {
            return;
        }
        let road = Road {
            key: format!("story:road:{map}:{x}:{y}:{w}:{h}"),
            bounds: [x, y, w, h],
            horizontal: w > h,
            segment: None,
        };
        for wx in x.div_euclid(8)..=(x + w - 1).div_euclid(8) {
            for wy in y.div_euclid(8)..=(y + h - 1).div_euclid(8) {
                self.by_chunk
                    .entry((wx, wy))
                    .or_default()
                    .push(road.clone());
            }
        }
    }
}
impl Road {
    pub fn center(&self, (wx, wy): (i32, i32), length: f32) -> [f32; 2] {
        if let Some(line) = self.segment {
            return line.point(length, 0.5);
        }
        let [x, y, w, h] = self.bounds.map(|i| i as f32);
        let half = length * 0.5;
        if self.horizontal {
            [
                (wx as f32 * 8. + 4.).clamp(x + half, x + w - half),
                y + h * 0.5,
            ]
        } else {
            [
                x + w * 0.5,
                (wy as f32 * 8. + 4.).clamp(y + half, y + h - half),
            ]
        }
    }
    pub fn roll(&self, chunk: (i32, i32), seed: u64, setting: u8) -> Option<Rng> {
        let bound = match setting {
            2 => 2000,
            3 => 1000,
            4 => 600,
            5 => 350,
            6 => 100,
            7 => 1,
            _ => return None,
        };
        let mut rng = Rng::new(self.key.bytes().fold(
            seed ^ (chunk.0 as u64).rotate_left(32) ^ chunk.1 as u64,
            |h, b| h.wrapping_mul(31).wrapping_add(b.into()),
        ));
        (rng.below(bound) <= 25).then_some(rng)
    }
}

fn sampled_axis(center: i32, start: i32, size: i32) -> bool {
    let first = (center - 150).max(start);
    let sample = first + (center - first).rem_euclid(10);
    sample < center + 150 && sample < start.saturating_add(size)
}

#[test]
fn road_ranch_intersection_matches_stock_sample_grid() {
    for start in 845..=1155 {
        for size in [1, 5, 10, 31] {
            assert_eq!(sampled_axis(1000, start, size),
                (-15..15).any(|i| (start..start + size).contains(&(1000 + i * 10))));
        }
    }
}

impl VehicleContent {
    /// DebugStoryPacket passes the square's selected zone directly to the
    /// spawner, skipping the natural story's Nav eligibility check.
    pub fn debug_story_road(
        &self,
        chunk: (i32, i32),
        zone: &crate::foraging::biomes::BiomeZone,
    ) -> Option<Road> {
        let [w, h] = [i32::from(zone.width), i32::from(zone.height)];
        let bounds = [zone.x, zone.y, w, h];
        if zone.is_polyline() {
            return self.roads(chunk).iter().rev()
                .find(|road| road.segment.is_some() && road.zone_bounds() == bounds)
                .cloned();
        }
        // RandomizedVehicleStoryBase.getRectangleSpawnPoint rejects a
        // broad or short rectangle even if a qualifying road is underneath.
        if w.max(h) <= 30 || w.min(h) >= 15 {
            return None;
        }
        Some(Road {
            key: format!("debug:{}:{}:{w}:{h}", zone.x, zone.y),
            bounds,
            horizontal: w > h,
            segment: None,
        })
    }

    // ItemPickerJava.squareHasZone also finds Ranch underneath a preferred
    // ground zone. Intersect each rectangle with the sample grid once.
    pub fn road_near_ranch(&self, x: i32, y: i32) -> bool {
        self.roads.ranches.iter().any(|&[a, b, w, h]| {
            sampled_axis(x, a, w) && sampled_axis(y, b, h)
        })
    }

    pub fn roads(&self, chunk: (i32, i32)) -> &[Road] {
        self.roads.by_chunk.get(&chunk).map_or(&[], Vec::as_slice)
    }
}
