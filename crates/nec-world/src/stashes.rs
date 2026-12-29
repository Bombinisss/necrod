//! Literal calls and assignments used by the installed StashDescriptions.
//! Reading a definition alone never activates a building story.
use crate::reader::{Error, Result};
use std::{collections::BTreeMap, fs, path::Path};

#[derive(Debug)]
pub enum Mark {
    Texture(String),
    Text(String),
}

#[derive(Debug)]
pub struct Stamp {
    pub mark: Mark,
    pub xy: [f32; 2],
    pub rgb: [f32; 3],
}

#[derive(Debug)]
pub struct Container {
    pub kind: Option<String>,
    pub sprite: Option<String>,
    pub item: Option<String>,
    pub room: Option<String>,
    pub at: Option<[i32; 3]>,
}

#[derive(Debug, Default)]
pub struct Stash {
    pub item: String,
    pub custom_name: String,
    pub target: (i32, i32),
    pub corpse_only: bool,
    pub days: Option<(u32, Option<u32>)>,
    pub stamps: Vec<Stamp>,
    pub containers: Vec<Container>,
    pub spawn_table: Option<String>,
    pub zombies: u32,
    pub barricades: u32,
    pub traps: Option<(u32, u32)>,
}

impl Stash {
    pub fn eligible(&self, item: &str, corpse: bool, day: u32) -> bool {
        self.item == item
            && (corpse || !self.corpse_only)
            && self
                .days
                .is_none_or(|(min, max)| day >= min && max.is_none_or(|end| day <= end))
    }
}

pub type Catalog = BTreeMap<String, Stash>;
pub(crate) fn load(media: &Path) -> Result<Catalog> {
    let dir = media.join("lua/shared/StashDescriptions");
    let mut targets = Catalog::new();
    if !dir.try_exists()? {
        return Ok(targets);
    }
    for file in fs::read_dir(dir)? {
        let path = file?.path();
        if path
            .file_name()
            .and_then(|n| n.to_str())
            .is_some_and(|n| n.ends_with("StashDesc.lua"))
        {
            parse(&fs::read_to_string(path)?, &mut targets)?;
        }
    }
    Ok(targets)
}

fn string(s: &str) -> Result<String> {
    s.strip_prefix('"')
        .and_then(|v| v.strip_suffix('"'))
        .filter(|v| !v.contains('"'))
        .map(String::from)
        .ok_or(Error::Invalid("stash string"))
}
fn optional(s: &str) -> Result<Option<String>> {
    (s != "nil").then(|| string(s)).transpose()
}
fn number<T: std::str::FromStr>(s: &str) -> Result<T> {
    s.parse().map_err(|_| Error::Invalid("stash number"))
}
fn range(s: &str) -> Result<(u32, Option<u32>)> {
    let value = string(s)?;
    match value.split_once('-') {
        Some((a, b)) => Ok((number(a)?, Some(number(b)?))),
        None => Ok((number(&value)?, None)),
    }
}
// The installed calls contain only quoted identifiers, nil and numbers.
fn args<const N: usize>(s: &str) -> Result<[&str; N]> {
    let mut fields = s
        .strip_suffix(')')
        .ok_or(Error::Invalid("stash call"))?
        .split(',')
        .map(str::trim);
    let mut args = [""; N];
    for a in &mut args {
        *a = fields.next().ok_or(Error::Invalid("stash arguments"))?;
    }
    // StashUtil.addStamp accepts seven parameters. Lua discards extra arguments.
    Ok(args)
}

#[derive(Default)]
struct Row {
    name: String,
    stash: Stash,
    x: Option<i32>,
    y: Option<i32>,
}
impl Row {
    fn insert(mut self, catalog: &mut Catalog) -> Result<()> {
        self.stash.target = self
            .x
            .zip(self.y)
            .ok_or(Error::Invalid("stash coordinates"))?;
        match catalog.entry(self.name) {
            std::collections::btree_map::Entry::Vacant(slot) => {
                slot.insert(self.stash);
                Ok(())
            }
            _ => Err(Error::Invalid("duplicate stash")),
        }
    }
}

fn parse(source: &str, catalog: &mut Catalog) -> Result<()> {
    let mut current: Option<Row> = None;
    for line in source.lines() {
        let line = line
            .split("--")
            .next()
            .unwrap_or("")
            .trim()
            .trim_end_matches(';')
            .trim();
        if line.is_empty() || line.starts_with("require ") {
            continue;
        }
        if let Some((_, rest)) = line.split_once("StashUtil.newStash(") {
            if let Some(row) = current.take() {
                row.insert(catalog)?;
            }
            let [name, kind, item, custom] = args(rest)?;
            if string(kind)? != "Map" || string(name)?.is_empty() {
                return Err(Error::Invalid("stash type"));
            }
            current = Some(Row {
                name: string(name)?,
                stash: Stash {
                    item: string(item)?,
                    custom_name: string(custom)?,
                    ..Default::default()
                },
                ..Default::default()
            });
            continue;
        }
        let row = current
            .as_mut()
            .ok_or(Error::Invalid("missing stash name"))?;
        let stash = &mut row.stash;
        if let Some(rest) = line.strip_prefix("stashMap:addStamp(") {
            let [symbol, text, x, y, r, g, b] = args(rest)?;
            let mark = if symbol == "nil" {
                Mark::Text(string(text)?)
            } else {
                Mark::Texture(string(symbol)?)
            };
            stash.stamps.push(Stamp {
                mark,
                xy: [number(x)?, number(y)?],
                rgb: [number(r)?, number(g)?, number(b)?],
            });
        } else if let Some(rest) = line.strip_prefix("stashMap:addContainer(") {
            let [kind, sprite, item, room, x, y, z] = args(rest)?;
            let at = if [x, y, z] == ["nil"; 3] {
                None
            } else {
                Some([number(x)?, number(y)?, number(z)?])
            };
            stash.containers.push(Container {
                kind: optional(kind)?,
                sprite: optional(sprite)?,
                item: optional(item)?,
                room: optional(room)?,
                at,
            });
        } else {
            let (field, value) = line
                .split_once('=')
                .ok_or(Error::Invalid("stash assignment"))?;
            let v = value.trim();
            match field.trim() {
                "stashMap.buildingX" if row.x.is_none() => row.x = Some(number(v)?),
                "stashMap.buildingY" if row.y.is_none() => row.y = Some(number(v)?),
                "stashMap.spawnOnlyOnZed" => stash.corpse_only = number(v)?,
                "stashMap.daysToSpawn" => stash.days = Some(range(v)?),
                "stashMap.spawnTable" => stash.spawn_table = Some(string(v)?),
                "stashMap.barricades" => stash.barricades = number(v)?,
                "stashMap.zombies" => stash.zombies = number(v)?,
                "stashMap.traps" => {
                    let (min, max) = range(v)?;
                    stash.traps = Some((min, max.unwrap_or(min)));
                }
                _ => return Err(Error::Invalid("stash field")),
            }
        }
    }
    if let Some(row) = current {
        row.insert(catalog)?;
    }
    Ok(())
}

#[test]
fn installed_targets_and_incomplete_rows() {
    let mut catalog = load(&Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets")).unwrap();
    assert_eq!(catalog.len(), 125);
    let rose = &catalog["RosewoodStashMap1"];
    assert_eq!(rose.target, (8238, 11555));
    assert!(rose.eligible("Base.RosewoodMap", false, 31));
    assert_eq!(rose.zombies, 5);
    assert_eq!(catalog.values().filter(|s| s.zombies > 0).count(), 29);
    // Stash.load assigns a single value to both bounds. The installed
    // entry therefore contributes no iterations to the half-open range.
    let ranges: Vec<_> = catalog.values().filter_map(|s| s.traps).collect();
    assert_eq!(ranges, [(1, 1)]);
    assert_eq!(
        rose.containers[0].item.as_deref(),
        Some("Base.Bag_DuffelBagTINT")
    );
    assert_eq!(rose.stamps[0].xy, [8237., 11554.]);
    assert!(matches!(&rose.stamps[0].mark,Mark::Texture(t) if t=="Target"));
    assert_eq!(
        catalog.values().map(|s| s.containers.len()).sum::<usize>(),
        59
    );
    assert_eq!(catalog.values().map(|s| s.stamps.len()).sum::<usize>(), 594);
    // BBurgStashMap7 assigns this twice.
    assert_eq!(catalog.values().filter(|s| s.corpse_only).count(), 25);
    for s in catalog.values() {
        assert!(!s.eligible("Base.Other", true, 0));
        assert_eq!(s.eligible(&s.item, false, 0), !s.corpse_only);
        assert!(s.eligible(&s.item, true, 30));
        assert_eq!(s.eligible(&s.item, true, 31), s.days.is_none());
    }
    assert!(catalog
        .values()
        .flat_map(|s| &s.stamps)
        .any(|s| s.xy == [419., 9864.] && s.rgb == [0., 0.129, 0.129]));
    assert!(parse(
        "-- stashMap.buildingX = 0\nstashMap.buildingY = 2",
        &mut catalog
    )
    .is_err());
}
