//! 42.23 fence damage definitions. The same sprite may belong to several
//! directions or corner patterns. Match the complete source run at edit time.
use mlua::{Lua, Table};
use nec_world::TileTable;
use std::{collections::HashMap, fs, io, path::Path};

#[derive(Default)]
pub struct Definitions {
    pub changes: HashMap<(i32, i32), Vec<Change>>,
}

pub struct Change {
    pub along_x: bool,
    pub offset: i32,
    pub slots: Vec<(i32, i32)>,
    /// Fallen tiles relative to the first segment (dx, dy, sprite).
    pub fallen: Vec<(i32, i32, i32)>,
    pub collapsing: bool,
}

fn footprint(entry: &Table, dir: &str, tiles: &TileTable) -> mlua::Result<Vec<(i32, i32, i32)>> {
    let names = entry
        .get::<Option<Vec<String>>>("collapsed")?
        .unwrap_or_default();
    if names.is_empty() {
        return Ok(Vec::new());
    }
    let width: i32 = entry.get("collapsedSizeX")?;
    let height: i32 = entry.get("collapsedSizeY")?;
    let offset: i32 = entry.get("collapsedOffset")?;
    if width <= 0 || height <= 0 || width.checked_mul(height) != Some(names.len() as i32) {
        return Ok(Vec::new());
    }
    let mut result = Vec::new();
    for (i, name) in names.iter().enumerate() {
        let Some(sprite) = tiles.sprite_id(name) else {
            return Ok(Vec::new());
        };
        let x = i as i32 / height;
        let y = i as i32 % height;
        let (dx, dy) = match dir {
            "W" => (-1 - x, offset + y),
            "E" => (x, offset + y),
            "N" => (offset + x, -1 - y),
            "S" => (offset + x, y),
            _ => return Ok(Vec::new()),
        };
        result.push((dx, dy, sprite));
    }
    Ok(result)
}

impl Definitions {
    pub fn load(media: &Path, tiles: &TileTable) -> io::Result<Self> {
        let path = media.join("lua/server/Items");
        let mut rules = Self::default();
        for name in ["BentFences.lua", "BrokenFences.lua"] {
            let file = path.join(name);
            if !file.try_exists()? {
                continue;
            }
            rules
                .read(&fs::read(&file)?, tiles)
                .map_err(|e| io::Error::other(format!("{}: {e}", file.display())))?;
        }
        Ok(rules)
    }

    fn read(&mut self, data: &[u8], tiles: &TileTable) -> mlua::Result<()> {
        let lua = Lua::new_with(mlua::StdLib::TABLE, mlua::LuaOptions::default())?;
        lua.set_memory_limit(8 * 1024 * 1024)?;
        for key in ["load", "loadfile", "loadstring", "dofile"] {
            lua.globals().set(key, mlua::Value::Nil)?;
        }
        lua.load(
            r#"
            BentFences = { getInstance = function() return BentFences end }
            function BentFences:addFenceTiles(version, t)
                assert(version == 2)
                bends = t
            end
            BrokenFences = { getInstance = function() return BrokenFences end }
            function BrokenFences:addBrokenTiles(t) breaks = t end
            function BrokenFences:addDebrisTiles(t) debris = t end
        "#,
        )
        .exec()?;
        lua.load(data).set_mode(mlua::ChunkMode::Text).exec()?;
        if let Some(bends) = lua.globals().get::<Option<Table>>("bends")? {
            for entry in bends.sequence_values::<Table>() {
                let entry = entry?;
                let dir = entry.get::<String>("dir")?;
                let along_x = matches!(dir.as_str(), "N" | "S");
                let fallen = footprint(&entry, &dir, tiles)?;
                let mut stages = Vec::new();
                for stage in entry.get::<Table>("stages")?.sequence_values::<Table>() {
                    let names = stage?.get::<Vec<String>>("tiles")?;
                    stages.push(
                        names
                            .iter()
                            .map(|n| tiles.sprite_id(n))
                            .collect::<Option<Vec<_>>>(),
                    );
                }
                for (i, stage) in stages.iter().enumerate() {
                    let Some(source) = stage else { continue };
                    for (j, dest) in stages.iter().enumerate() {
                        if i == j || (j != 0 && i.abs_diff(j) != 1) {
                            continue;
                        }
                        let Some(dest) = dest else { continue };
                        if source.len() == dest.len() {
                            self.register(
                                along_x,
                                source.iter().copied().zip(dest.iter().copied()).collect(),
                                if i + 1 == stages.len() || j + 1 == stages.len() {
                                    &fallen
                                } else {
                                    &[]
                                },
                                j + 1 == stages.len(),
                            );
                        }
                    }
                }
            }
        }
        if let Some(broken) = lua.globals().get::<Option<Table>>("breaks")? {
            for pair in broken.pairs::<String, mlua::Value>() {
                let (name, value) = pair?;
                let (Some(base), mlua::Value::Table(t)) = (tiles.sprite_id(&name), value) else {
                    continue;
                };
                let group = |key| -> mlua::Result<Vec<i32>> {
                    Ok(t.get::<Option<Vec<String>>>(key)?
                        .unwrap_or_default()
                        .iter()
                        .filter_map(|s| tiles.sprite_id(s))
                        .collect())
                };
                let mut sides = group("left")?;
                sides.extend(group("right")?);
                let mut targets = group("self")?;
                targets.extend(sides.iter().copied());
                for old in std::iter::once(base).chain(sides) {
                    for &target in &targets {
                        self.register(false, vec![(old, target)], &[], false);
                    }
                }
            }
        }
        Ok(())
    }

    fn register(
        &mut self,
        along_x: bool,
        slots: Vec<(i32, i32)>,
        fallen: &[(i32, i32, i32)],
        collapsing: bool,
    ) {
        for (i, &(from, to)) in slots.iter().enumerate() {
            if from != to {
                self.changes.entry((from, to)).or_default().push(Change {
                    along_x,
                    offset: i as i32,
                    slots: slots.clone(),
                    fallen: fallen.to_vec(),
                    collapsing,
                });
            }
        }
    }
}
