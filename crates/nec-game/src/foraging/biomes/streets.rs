use super::{BiomeZone, CELL};
use clipper2_rust::{inflate_paths_64, EndType, JoinType, Point64};
use std::collections::HashMap;
use std::fs;
use std::io;
use std::path::PathBuf;
use std::sync::Arc;

pub(super) const SCALE: i64 = 1_024;
const MAX_SEGMENT: i32 = 512;
type CellIndex = HashMap<(i32, i32), Vec<BiomeZone>>;

pub(super) fn load(directories: &[PathBuf]) -> io::Result<CellIndex> {
    let mut cells = CellIndex::new();
    let kind: Arc<str> = Arc::from("Nav");
    visit(directories, |zone| match zone {
        Nav::Rect([x, y, w, h]) => index(
            &mut cells,
            BiomeZone {
                name: kind.clone(),
                x,
                y,
                width: w as u16,
                height: h as u16,
                outline: None,
            },
        ),
        Nav::Line(points, width) => {
            if let Some(zone) = diagonal_zone(&points, width) {
                index(&mut cells, zone);
            }
        }
    })?;
    Ok(cells)
}

pub(crate) enum Nav {
    Rect([i32; 4]),
    Line(Vec<(i32, i32)>, i32),
}

// WorldMapStreet.registerNavZones is shared by ground zones and vehicle stories.
pub(crate) fn visit(directories: &[PathBuf], mut emit: impl FnMut(Nav)) -> io::Result<()> {
    for directory in directories {
        let path = directory.join("streets.xml");
        let xml = match fs::read_to_string(&path) {
            Ok(xml) => xml,
            Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
            Err(error) => return Err(error),
        };
        let doc = roxmltree::Document::parse(&xml).map_err(|error| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                format!("{}: {error}", path.display()),
            )
        })?;
        let root = doc.root_element();
        if !root.has_tag_name("streets") || root.attribute("version") != Some("1") {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("invalid street data in {}", path.display()),
            ));
        }
        for street in root.children().filter(|node| node.has_tag_name("street")) {
            let name = street.attribute("name").unwrap_or("").to_ascii_lowercase();
            if name.is_empty() || name.contains("railroad") || name.contains("branch line") {
                continue;
            }
            let width = street
                .attribute("width")
                .and_then(|width| width.parse::<i32>().ok())
                .unwrap_or(5);
            if !(1..=1_202).contains(&width) {
                continue;
            }
            let points: Vec<_> = street
                .children()
                .find(|node| node.has_tag_name("points"))
                .into_iter()
                .flat_map(|node| node.children().filter(|node| node.has_tag_name("point")))
                .filter_map(|node| {
                    Some((
                        node.attribute("x")?.parse::<f32>().ok()? as i32,
                        node.attribute("y")?.parse::<f32>().ok()? as i32,
                    ))
                })
                .collect();
            add_street(&mut emit, &points, width);
        }
    }
    Ok(())
}

fn add_street(emit: &mut impl FnMut(Nav), points: &[(i32, i32)], width: i32) {
    fn flush(emit: &mut impl FnMut(Nav), points: &mut Vec<(i32, i32)>, width: i32) {
        if !points.is_empty() {
            emit(Nav::Line(std::mem::take(points), width));
        }
    }
    let mut diagonals: Vec<(i32, i32)> = Vec::new();
    for edge in points.windows(2) {
        let [(x, y), (end_x, end_y)] = [edge[0], edge[1]];
        if x != end_x && y != end_y {
            if let Some(&(start_x, start_y)) = diagonals.first() {
                if end_x.abs_diff(start_x) > MAX_SEGMENT as u32
                    || end_y.abs_diff(start_y) > MAX_SEGMENT as u32
                {
                    flush(emit, &mut diagonals, width);
                }
            }
            diagonals.extend([(x, y), (end_x, end_y)]);
            continue;
        }
        flush(emit, &mut diagonals, width);
        if x == end_x && y == end_y {
            continue;
        }
        let bounds = if x == end_x {
            (x - width / 2, y.min(end_y), width, y.abs_diff(end_y) as i32)
        } else {
            (x.min(end_x), y - width / 2, x.abs_diff(end_x) as i32, width)
        };
        let (x, y, w, h) = bounds;
        for dx in (0..w).step_by(MAX_SEGMENT as usize) {
            for dy in (0..h).step_by(MAX_SEGMENT as usize) {
                emit(Nav::Rect([
                    x + dx,
                    y + dy,
                    (w - dx).min(MAX_SEGMENT),
                    (h - dy).min(MAX_SEGMENT),
                ]));
            }
        }
    }
    flush(emit, &mut diagonals, width);
}

pub(crate) fn diagonal_zone(points: &[(i32, i32)], width: i32) -> Option<BiomeZone> {
    if points.len() < 2 {
        return None;
    }
    let odd_shift = i64::from(width % 2) * SCALE / 2;
    let line = points
        .iter().copied()
        .map(|(x, y)| {
            Point64::new(
                i64::from(x) * SCALE + odd_shift,
                i64::from(y) * SCALE + odd_shift,
            )
        })
        .collect();
    let polygons = inflate_paths_64(
        &vec![line],
        f64::from(width) * SCALE as f64 / 2.0,
        JoinType::Miter,
        EndType::Butt,
        2.0,
        0.0,
    );
    let Some(polygon) = polygons
        .into_iter()
        .next()
        .filter(|polygon| !polygon.is_empty())
    else {
        return None;
    };
    let min_x = polygon
        .iter()
        .map(|point| point.x)
        .min()
        .unwrap()
        .div_euclid(SCALE);
    let min_y = polygon
        .iter()
        .map(|point| point.y)
        .min()
        .unwrap()
        .div_euclid(SCALE);
    let max_x = (polygon.iter().map(|point| point.x).max().unwrap() + SCALE - 1).div_euclid(SCALE);
    let max_y = (polygon.iter().map(|point| point.y).max().unwrap() + SCALE - 1).div_euclid(SCALE);
    let (w, h) = (max_x - min_x + 1, max_y - min_y + 1);
    if !(1..=1_202).contains(&w) || !(1..=1_202).contains(&h) {
        return None;
    }
    Some(BiomeZone {
        name: Arc::from("Nav"),
        x: min_x as i32,
        y: min_y as i32,
        width: w as u16,
        height: h as u16,
        outline: Some(Arc::new(polygon)),
    })
}

fn index(cells: &mut CellIndex, zone: BiomeZone) {
    let end_x = zone.x + i32::from(zone.width) - 1;
    let end_y = zone.y + i32::from(zone.height) - 1;
    for x in zone.x.div_euclid(CELL)..=end_x.div_euclid(CELL) {
        for y in zone.y.div_euclid(CELL)..=end_y.div_euclid(CELL) {
            cells.entry((x, y)).or_default().push(zone.clone());
        }
    }
}
