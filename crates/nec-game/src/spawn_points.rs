//! Reads a map's `spawnpoints.lua` into the table a `SpawnRegion` carries.
//!
//! The files are a tiny, regular subset of Lua: a few `local name = { {...},
//! ... }` point lists followed by `return { profession = list, ... }` where a
//! list is a name or `mergeTable(a, b, ...)`. This parser handles exactly that
//! and reports anything else instead of guessing.

use nec_proto::SpawnPoints;

use crate::lua_table::{self, Table, Value};

/// Parse the text of a `spawnpoints.lua`.
pub fn parse(source: &str) -> Result<SpawnPoints, String> {
    let text = strip_comments(source);
    let (lists, returned) = split_sections(&text)?;
    let mut table: SpawnPoints = Vec::new();
    for (profession, expression) in split_top_level(&returned)? {
        let points = evaluate(&expression, &lists)?;
        // A repeated key keeps its first position and takes the later value,
        // like assigning a Lua table field twice.
        match table
            .iter_mut()
            .find(|(existing, _)| *existing == profession)
        {
            Some(entry) => entry.1 = points,
            None => table.push((profession, points)),
        }
    }
    Ok(table)
}

/// A spawn square for a character of `profession` (`M5-ZOMBIES.md` 6d, defect 1): the
/// region's list for that profession, else the `unemployed` list, else any list.
/// `roll` picks among the candidates; `avoid` (the square the previous character
/// started on) is left out when another square exists, so a respawn lands elsewhere.
pub fn choose(
    points: &SpawnPoints,
    profession: &str,
    avoid: Option<(i32, i32)>,
    roll: u32,
) -> Option<(i32, i32, i32)> {
    let list = |name: &str| {
        points
            .iter()
            .find(|(key, _)| key == name)
            .map(|(_, list)| list)
            .filter(|list| !list.is_empty())
    };
    let list = list(profession)
        .or_else(|| list("unemployed"))
        .or_else(|| points.iter().map(|(_, list)| list).find(|l| !l.is_empty()))?;
    let squares: Vec<(i32, i32, i32)> = list
        .iter()
        .map(|(x, y, z)| (*x as i32, *y as i32, *z as i32))
        .collect();
    let other: Vec<_> = squares
        .iter()
        .copied()
        .filter(|(x, y, _)| Some((*x, *y)) != avoid)
        .collect();
    let pool = if other.is_empty() { &squares } else { &other };
    Some(pool[roll as usize % pool.len()])
}

fn strip_comments(source: &str) -> String {
    source
        .lines()
        .map(|line| line.split("--").next().unwrap_or(""))
        .collect::<Vec<_>>()
        .join("\n")
}

type Lists = Vec<(String, Vec<(f64, f64, f64)>)>;

/// The named point lists and the body of the final `return { ... }`.
fn split_sections(text: &str) -> Result<(Lists, String), String> {
    let mut lists = Lists::new();
    let mut rest = text;
    while let Some(at) = rest.find("local ") {
        let after = &rest[at + "local ".len()..];
        let Some(equals) = after.find('=') else {
            break;
        };
        let name = after[..equals].trim().to_owned();
        let body_start = after[equals + 1..]
            .find('{')
            .ok_or("a local list has no opening brace")?
            + equals
            + 1;
        let (_, end) = braced(&after[body_start..])?;
        let list = lua_table::table_after(&after[body_start..], "")
            .ok_or("expected a local point list")?;
        lists.push((name, points(&list)?));
        rest = &after[body_start + end..];
    }
    let at = rest
        .find("return")
        .ok_or("spawnpoints.lua has no return statement")?;
    let after = &rest[at + "return".len()..];
    let open = after.find('{').ok_or("return has no table")?;
    let (body, _) = braced(&after[open..])?;
    Ok((lists, body.to_owned()))
}

/// The text inside the braces that open `text`, and the byte offset just past
/// the closing brace.
fn braced(text: &str) -> Result<(&str, usize), String> {
    let mut depth = 0usize;
    for (index, character) in text.char_indices() {
        match character {
            '{' => depth += 1,
            '}' => {
                depth -= 1;
                if depth == 0 {
                    return Ok((&text[1..index], index + 1));
                }
            }
            _ => {}
        }
    }
    Err("unbalanced braces".to_owned())
}

/// The profession tables embedded in a region manifest instead of a point file.
pub(crate) fn inline(table: &Table) -> Result<SpawnPoints, String> {
    table
        .fields
        .iter()
        .map(|(name, value)| {
            let Value::Table(list) = value else {
                return Err(format!("expected a point list for {name:?}"));
            };
            Ok((name.clone(), points(list)?))
        })
        .collect()
}

fn points(list: &Table) -> Result<Vec<(f64, f64, f64)>, String> {
    list.array
        .iter()
        .map(|value| {
            let Value::Table(point) = value else {
                return Err("expected a spawn point table".to_owned());
            };
            let coordinate = |key| match point.get(key) {
                Some(Value::Number(value)) if value.is_finite() => Ok(Some(*value)),
                None => Ok(None),
                _ => Err(format!("invalid {key} in spawn point")),
            };
            let mut x = coordinate("posX")?.ok_or("spawn point without posX")?;
            let mut y = coordinate("posY")?.ok_or("spawn point without posY")?;
            let z = coordinate("posZ")?.unwrap_or(0.0);
            match (coordinate("worldX")?, coordinate("worldY")?) {
                (Some(world_x), Some(world_y)) => {
                    x += world_x * 300.0;
                    y += world_y * 300.0;
                }
                (None, None) => {}
                _ => return Err("legacy spawn point requires both worldX and worldY".to_owned()),
            }
            let (x, y, z) = (x.trunc(), y.trunc(), z.trunc());
            if [x, y, z]
                .iter()
                .any(|p| !(f64::from(i32::MIN)..=f64::from(i32::MAX)).contains(p))
            {
                return Err("spawn point outside the integer square range".to_owned());
            }
            Ok((x, y, z))
        })
        .collect()
}

/// Split `a = x, b = f(y, z), ...` at the commas outside parentheses.
fn split_top_level(body: &str) -> Result<Vec<(String, String)>, String> {
    let mut entries = Vec::new();
    let mut depth = 0i32;
    let mut start = 0usize;
    let mut push = |piece: &str| -> Result<(), String> {
        let piece = piece.trim();
        if piece.is_empty() {
            return Ok(());
        }
        let (key, value) = piece
            .split_once('=')
            .ok_or_else(|| format!("expected `name = list`, found {piece:?}"))?;
        entries.push((key.trim().to_owned(), value.trim().to_owned()));
        Ok(())
    };
    for (index, character) in body.char_indices() {
        match character {
            '(' | '{' => depth += 1,
            ')' | '}' => depth -= 1,
            ',' if depth == 0 => {
                push(&body[start..index])?;
                start = index + 1;
            }
            _ => {}
        }
    }
    push(&body[start..])?;
    Ok(entries)
}

fn evaluate(expression: &str, lists: &Lists) -> Result<Vec<(f64, f64, f64)>, String> {
    if let Some(list) = lua_table::table_after(expression, "") {
        return points(&list);
    }
    let lookup = |name: &str| {
        lists
            .iter()
            .find(|(candidate, _)| candidate == name.trim())
            .map(|(_, points)| points.clone())
            .ok_or_else(|| format!("unknown spawn list {name:?}"))
    };
    if let Some(arguments) = expression
        .strip_prefix("mergeTable(")
        .and_then(|rest| rest.strip_suffix(')'))
    {
        let mut merged = Vec::new();
        for argument in arguments.split(',') {
            merged.extend(lookup(argument)?);
        }
        return Ok(merged);
    }
    lookup(expression)
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_character_spawns_on_its_professions_points_and_a_respawn_goes_elsewhere() {
        let points: SpawnPoints = vec![
            (
                "unemployed".to_owned(),
                vec![(1.0, 1.0, 0.0), (2.0, 2.0, 0.0)],
            ),
            ("fireofficer".to_owned(), vec![(9.0, 9.0, 0.0)]),
        ];
        assert_eq!(choose(&points, "fireofficer", None, 5), Some((9, 9, 0)));
        // Unknown profession: the unemployed list.
        assert_eq!(choose(&points, "nobody", None, 0), Some((1, 1, 0)));
        assert_eq!(choose(&points, "nobody", None, 1), Some((2, 2, 0)));
        // The previous square is avoided while another exists, for every roll.
        for roll in 0..6 {
            assert_eq!(
                choose(&points, "unemployed", Some((1, 1)), roll),
                Some((2, 2, 0))
            );
        }
        // A single point is used even when avoided.
        assert_eq!(
            choose(&points, "fireofficer", Some((9, 9)), 0),
            Some((9, 9, 0))
        );
        assert_eq!(choose(&Vec::new(), "x", None, 0), None);
    }

    use super::*;

    const SAMPLE: &str = r#"
function SpawnPoints()
    local poor_houses = {
        { posX = 1, posY = 2, posZ = 0 },
        { posX = 3, posY = 4, posZ = 0 }, -- trailing comment
    }
    local rich_houses = {
        { posX = 5, posY = 6, posZ = 1 },
    }
    return {
        chef = mergeTable(poor_houses, rich_houses),
        unemployed = poor_houses,
        chef = rich_houses,
    }
end
"#;

    #[test]
    fn merges_lists_and_keeps_first_position_of_a_repeated_key() {
        let table = parse(SAMPLE).unwrap();
        let names: Vec<_> = table.iter().map(|(name, _)| name.as_str()).collect();
        assert_eq!(names, ["chef", "unemployed"]);
        assert_eq!(table[0].1, vec![(5.0, 6.0, 1.0)], "later assignment wins");
        assert_eq!(table[1].1, vec![(1.0, 2.0, 0.0), (3.0, 4.0, 0.0)]);
    }

    #[test]
    fn rejects_an_unknown_list() {
        let error = parse("local a = {}\nreturn { x = nope }").unwrap_err();
        assert!(error.contains("nope"), "{error}");
    }

    #[test]
    fn rejects_a_point_without_coordinates() {
        assert!(parse("local a = { { posX = 1 } }\nreturn { x = a }").is_err());
    }

    #[test]
    fn normalizes_legacy_coordinates_and_uses_ground_when_z_is_omitted() {
        let table = parse("return { chef = { { worldX = 6, worldY = 7, posX = 20, posY = 45 } } }")
            .unwrap();
        assert_eq!(choose(&table, "chef", None, 0), Some((1820, 2145, 0)));
    }
}
