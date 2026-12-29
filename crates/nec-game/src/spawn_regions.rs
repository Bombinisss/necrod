//! Resolves selectable spawn regions against the world terrain at startup.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::io;
use std::path::{Component, Path};

use crate::{lua_table, spawn_points, SpawnRegionData, WorldMap};

pub(crate) fn load(
    media: &Path,
    game_map: &str,
    discover: bool,
) -> io::Result<(String, WorldMap, Vec<SpawnRegionData>)> {
    let mut selected: Vec<String> = Vec::new();
    for name in game_map.split(';').map(str::trim).filter(|s| !s.is_empty()) {
        if !selected.iter().any(|map| map == name) {
            selected.push(name.to_owned());
        }
    }

    let mut terrain = selected.clone();
    let mut index = 0;
    while let Some(map) = terrain.get(index) {
        for dependency in dependencies(media, map)? {
            if !terrain.contains(&dependency) {
                terrain.push(dependency);
            }
        }
        index += 1;
    }
    let game_map = terrain.join(";");
    let world = WorldMap::open(media, &game_map).map_err(invalid_data)?;

    let manifest = match selected.as_slice() {
        [map] => load_manifest(media, map)?,
        _ => None,
    };
    let mut regions = if let Some(regions) = manifest {
        regions
    } else {
        if discover {
            discover_regions(media, &terrain, &mut selected)?;
        }
        selected
            .into_iter()
            .filter_map(|name| {
                point_file(media, &name).map(|file| load_point_file(media, name, file))
            })
            .collect::<io::Result<_>>()?
    };
    validate_points(&world, &mut regions);
    Ok((game_map, world, regions))
}

pub(super) fn point_file(media: &Path, map: &str) -> Option<String> {
    if !is_relative_asset(map) {
        return None;
    }
    let relative = format!("maps/{map}/spawnpoints.lua");
    media
        .join(&relative)
        .is_file()
        .then(|| format!("media/{relative}"))
}

fn discover_regions(
    media: &Path,
    terrain: &[String],
    selected: &mut Vec<String>,
) -> io::Result<()> {
    let mut additional = Vec::new();
    for entry in fs::read_dir(media.join("maps"))? {
        let entry = entry?;
        let Ok(name) = entry.file_name().into_string() else {
            continue;
        };
        let path = entry.path();
        if !selected.contains(&name)
            && path.join("map.info").is_file()
            && path.join("spawnpoints.lua").is_file()
            && uses_active_terrain(media, &name, terrain, &mut HashSet::new())?
        {
            additional.push(name);
        }
    }
    additional.sort_unstable();
    selected.extend(additional);
    Ok(())
}

fn uses_active_terrain(
    media: &Path,
    name: &str,
    terrain: &[String],
    visiting: &mut HashSet<String>,
) -> io::Result<bool> {
    if terrain.iter().any(|map| map == name) {
        return Ok(true);
    }
    if !visiting.insert(name.to_owned()) {
        return Ok(false);
    }
    let dependencies = dependencies(media, name)?;
    let mut compatible = !dependencies.is_empty();
    for dependency in dependencies {
        if !uses_active_terrain(media, &dependency, terrain, visiting)? {
            compatible = false;
            break;
        }
    }
    visiting.remove(name);
    Ok(compatible)
}

fn dependencies(media: &Path, map: &str) -> io::Result<Vec<String>> {
    if !is_relative_asset(map) {
        return Err(invalid_data(format!("invalid map path {map:?}")));
    }
    let path = media.join("maps").join(map).join("map.info");
    let Some(text) = optional_file(&path)? else {
        return Ok(Vec::new());
    };
    Ok(text
        .trim_start_matches('\u{feff}')
        .lines()
        .filter_map(|line| line.trim().strip_prefix("lots="))
        .map(str::trim)
        .filter(|name| !name.is_empty())
        .map(str::to_owned)
        .collect())
}

fn load_manifest(media: &Path, map: &str) -> io::Result<Option<Vec<SpawnRegionData>>> {
    let path = media.join("maps").join(map).join("spawnregions.lua");
    let Some(text) = optional_file(&path)? else {
        return Ok(None);
    };
    let fail = |why| invalid_data(format!("{}: {why}", path.display()));
    let table = lua_table::returned_table(&text).ok_or_else(|| fail("expected a region table"))?;
    let mut regions = Vec::new();
    let mut names = HashSet::new();
    for value in table.array {
        let lua_table::Value::Table(entry) = value else {
            return Err(fail("expected a region entry"));
        };
        let name = entry
            .string("name")
            .filter(|name| !name.is_empty())
            .ok_or_else(|| fail("region has no name"))?
            .to_owned();
        if !names.insert(name.clone()) {
            return Err(invalid_data(format!(
                "{}: duplicate region {name:?}",
                path.display()
            )));
        }
        let region = if let Some(file) = entry.string("file") {
            load_point_file(media, name, file.to_owned())?
        } else if let Some(points) = entry.table("points") {
            let points = spawn_points::inline(points)
                .map_err(|error| invalid_data(format!("{}: {name:?}: {error}", path.display())))?;
            SpawnRegionData {
                name,
                file: String::new(),
                points,
            }
        } else {
            return Err(fail("region requires a point file or inline points"));
        };
        regions.push(region);
    }
    Ok(Some(regions))
}

fn load_point_file(media: &Path, name: String, file: String) -> io::Result<SpawnRegionData> {
    let relative = file.strip_prefix("media/").unwrap_or(&file);
    if !is_relative_asset(relative) {
        return Err(invalid_data(format!("invalid spawn point path {file:?}")));
    }
    let text = fs::read_to_string(media.join(relative))?;
    let points =
        spawn_points::parse(&text).map_err(|error| invalid_data(format!("{file}: {error}")))?;
    Ok(SpawnRegionData { name, file, points })
}

fn validate_points(world: &WorldMap, regions: &mut Vec<SpawnRegionData>) {
    let mut coverage = HashMap::new();
    regions.retain_mut(|region| {
        for (_, points) in &mut region.points {
            points.retain(|&(x, y, z)| {
                let (x, y, z) = (x as i32, y as i32, z as i32);
                *coverage.entry((x, y, z)).or_insert_with(|| {
                    world
                        .chunk(x.div_euclid(8), y.div_euclid(8))
                        .is_some_and(|chunk| {
                            chunk.squares.iter().any(|square| {
                                i32::from(square.x) == x.rem_euclid(8)
                                    && i32::from(square.y) == y.rem_euclid(8)
                                    && square.z == z
                            })
                        })
                })
            });
        }
        region.points.retain(|(_, points)| !points.is_empty());
        if region.points.is_empty() {
            eprintln!(
                "necrod: spawn region {:?} has no points in the loaded terrain",
                region.name
            );
        }
        !region.points.is_empty()
    });
}

fn optional_file(path: &Path) -> io::Result<Option<String>> {
    match fs::read_to_string(path) {
        Ok(text) => Ok(Some(text)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

fn is_relative_asset(path: &str) -> bool {
    !path.is_empty()
        && Path::new(path)
            .components()
            .all(|part| matches!(part, Component::Normal(_)))
}

fn invalid_data(error: impl ToString) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, error.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_map_manifest_supplies_ordered_file_and_inline_regions() {
        let now = std::time::UNIX_EPOCH.elapsed().unwrap().as_nanos();
        let media =
            std::env::temp_dir().join(format!("nec-spawn-manifest-{}-{now}", std::process::id()));
        fs::create_dir(&media).unwrap();
        let map = media.join("maps/Example Map");
        fs::create_dir_all(&map).unwrap();
        fs::write(
            map.join("points.lua"),
            "function SpawnPoints() return { unemployed = {{posX = 2, posY = 4}} } end",
        )
        .unwrap();
        fs::write(
            map.join("spawnregions.lua"),
            r#"
                -- return { should be ignored }
                function SpawnRegions()
                    return {
                        { name = "Near Town", points = { unemployed = {{posX = 6, posY = 8}} } },
                        { name = "Far Town", file = "media/maps/Example Map/points.lua" },
                    }
                end
            "#,
        )
        .unwrap();
        let regions = load_manifest(&media, "Example Map").unwrap().unwrap();
        fs::remove_dir_all(media).unwrap();

        assert_eq!(regions.len(), 2);
        assert_eq!(regions[0].name, "Near Town");
        assert!(regions[0].file.is_empty());
        assert_eq!(regions[0].points[0].1, [(6.0, 8.0, 0.0)]);
        assert_eq!(regions[1].name, "Far Town");
        assert_eq!(regions[1].file, "media/maps/Example Map/points.lua");
        assert_eq!(regions[1].points[0].1, [(2.0, 4.0, 0.0)]);
    }
}
