use super::{table_after, LootTables, Table, Value};
use clipper2_rust::{point_in_polygon, Point64, PointInPolygonResult};
use std::collections::{HashMap, HashSet};
use std::{fs, io, path::Path};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Force {
    Items,
    Tiles,
    Zones,
    Rooms,
}

impl Force {
    pub(super) fn parse(entry: &Table) -> Option<(Self, Vec<String>)> {
        // ItemPickerJava checks these in order, never as independent filters.
        [
            ("forceForItems", Self::Items),
            ("forceForTiles", Self::Tiles),
            ("forceForZones", Self::Zones),
            ("forceForRooms", Self::Rooms),
        ]
        .into_iter()
        .find_map(|(key, kind)| {
            entry.get(key)?;
            let names = entry
                .string(key)
                .unwrap_or_default()
                .split(';')
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
                .collect();
            Some((kind, names))
        })
    }
}

pub(super) type Zones = HashMap<String, Vec<Shape>>;

#[derive(Debug, Clone)]
pub(crate) enum Shape {
    Rect(i32, i32, i32, i32),
    Polygon(Vec<Point64>),
}

impl Shape {
    pub(crate) fn parse(zone: &Table) -> Option<Self> {
        match zone.string("geometry") {
            Some("polygon") => {
                let coordinates = &zone.table("points")?.array;
                let mut points = Vec::new();
                for pair in coordinates.chunks(2) {
                    let [Value::Number(x), Value::Number(y)] = pair else {
                        return None;
                    };
                    points.push(Point64::new(*x as i64 * 2, *y as i64 * 2));
                }
                (points.len() >= 3).then_some(Self::Polygon(points))
            }
            None | Some("rectangle") => Some(Self::Rect(
                zone.number("x")? as i32,
                zone.number("y")? as i32,
                zone.number("width")? as i32,
                zone.number("height")? as i32,
            )),
            _ => None,
        }
    }

    pub(crate) fn contains(&self, x: i32, y: i32) -> bool {
        match self {
            Self::Rect(l, t, w, h) => x >= *l && x < l + w && y >= *t && y < t + h,
            Self::Polygon(points) => {
                // Zone.contains samples the centre of a square.
                let p = Point64::new(i64::from(x) * 2 + 1, i64::from(y) * 2 + 1);
                point_in_polygon(p, points) == PointInPolygonResult::IsInside
            }
        }
    }
}

impl LootTables {
    /// ReloadLua replaces item lists, while the loaded map remains the same.
    pub(crate) fn replace_distributions(&mut self, mut tables: Self) {
        tables.zones = std::mem::take(&mut self.zones);
        *self = tables;
    }

    pub(crate) fn load_zones(&mut self, media: &Path, maps: &str) -> io::Result<()> {
        let wanted: HashSet<_> = self
            .rooms
            .values()
            .flat_map(|r| r.containers.values())
            .flat_map(|d| &d.procedural_lists)
            .filter_map(|e| match &e.condition {
                Some((Force::Zones, names)) => Some(names),
                _ => None,
            })
            .flatten()
            .map(String::as_str)
            .collect();
        self.zones.clear();
        if wanted.is_empty() {
            return Ok(());
        }
        for map in maps.split(';').map(str::trim).filter(|m| !m.is_empty()) {
            let path = media.join("maps").join(map).join("objects.lua");
            let source = match fs::read_to_string(path) {
                Ok(s) => s,
                Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
                Err(e) => return Err(e),
            };
            // Stock exports one zone per line. Only parse relevant ground-level records.
            for line in source.lines() {
                let field = |key| line.split_once(key)?.1.split('"').next();
                let keys = [field("name = \""), field("type = \"")];
                for key in keys.into_iter().flatten().filter(|s| wanted.contains(s)) {
                    let Some(zone) = table_after(line.trim(), "") else {
                        continue;
                    };
                    if zone.number("z") != Some(0.) {
                        continue;
                    }
                    if let Some(shape) = Shape::parse(&zone) {
                        self.zones.entry(key.to_owned()).or_default().push(shape);
                    }
                }
            }
        }
        Ok(())
    }

    pub(crate) fn in_zone(&self, x: i32, y: i32, names: &[String]) -> bool {
        names.iter().any(|name| {
            self.zones
                .get(name)
                .is_some_and(|zones| zones.iter().any(|zone| zone.contains(x, y)))
        })
    }
}

#[test]
fn installed_ground_zones_match_names_types_and_polygon_edges() {
    let media = crate::find_media_dir().unwrap();
    let mut loot = LootTables::from_items_dir(&media.join("lua/server/Items")).unwrap();
    loot.load_zones(&media, "Muldraugh, KY").unwrap();
    let at = |x, y, tag: &str| loot.in_zone(x, y, &[tag.to_owned()]);
    assert!(at(6615, 5296, "Rich"));
    assert!(!at(6614, 5296, "Rich"));
    assert!(!at(5727, 6399, "Rich")); // Only defined at z=2.
    assert!(at(10612, 9438, "Poor"));
    assert!(!at(10621, 9438, "Poor"));
    assert!(at(12754, 6381, "TrailerPark"));
    assert!(!at(12816, 6381, "TrailerPark"));
    assert!(at(12816, 6440, "TrailerPark"));
    assert!(at(12756, 1129, "Rich")); // ZombiesType name, not LootZone.
}
