use super::{bounded, location_rolls, table_after, HashMap, Path, TileTable, Value};
use std::{fs, io};

struct Entry {
    room: String,
    many: Option<String>,
    few: Option<String>,
}

#[derive(Default)]
pub struct ContainerOverlays(HashMap<i32, Vec<Entry>>);

impl ContainerOverlays {
    pub fn load(media: &Path, tiles: &TileTable) -> io::Result<Self> {
        let path = media.join("lua/server/Items/WorldFiller.lua");
        let mut rules = Self::default();
        if !path.try_exists()? {
            return Ok(rules);
        }
        for line in fs::read_to_string(path)?.lines() {
            let Some((name, rhs)) = line
                .trim()
                .strip_prefix("overlayMap[\"")
                .and_then(|s| s.split_once("\"]"))
            else {
                continue;
            };
            let Some(sprite) = tiles.sprite_id(name) else {
                continue;
            };
            let Some(table) = table_after(rhs, "=") else {
                continue;
            };
            for entry in &table.array {
                let Value::Table(entry) = entry else { continue };
                let (Some(room), Some(names)) = (entry.string("name"), entry.table("tiles")) else {
                    continue;
                };
                let tile = |i: usize| match names.array.get(i) {
                    Some(Value::Str(s))
                        if !s.trim().is_empty() && !s.eq_ignore_ascii_case("none") =>
                    {
                        Some(s.clone())
                    }
                    _ => None,
                };
                rules.0.entry(sprite).or_default().push(Entry {
                    room: room.to_owned(),
                    many: tile(0),
                    few: tile(1),
                });
            }
        }
        Ok(rules)
    }

    pub fn has(&self, sprite: i32) -> bool {
        self.0.contains_key(&sprite)
    }

    pub fn name(
        &self,
        sprite: i32,
        room: Option<&str>,
        (x, y, z): (i32, i32, i32),
        count: usize,
    ) -> Option<&str> {
        if count == 0 {
            return None;
        }
        let entries = self.0.get(&sprite)?;
        let pick = |room: &str| {
            let mut candidates = entries.iter().filter(|e| e.room.eq_ignore_ascii_case(room));
            let n = candidates.clone().count();
            candidates.nth(bounded(location_rolls(x, y, z).0, n))
        };
        let entry = room.and_then(pick).or_else(|| pick("other"))?;
        if count < 7 {
            entry.few.as_deref().or(entry.many.as_deref())
        } else {
            entry.many.as_deref()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn stock_closet_changes_sprite_at_seven_items() {
        let assets = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
        let map = crate::WorldMap::open(&assets, "Muldraugh, KY").unwrap();
        let rules = ContainerOverlays::load(&assets, map.tiles()).unwrap();
        let at = (10779, 9423, 0);
        let sprite = map.tiles().sprite_id("furniture_shelving_01_31").unwrap();
        assert_eq!(rules.name(sprite, Some("closet"), at, 0), None);
        assert_eq!(
            rules.name(sprite, Some("closet"), at, 6),
            Some("books&misc_02_55")
        );
        assert_eq!(
            rules.name(sprite, Some("closet"), at, 7),
            Some("books&misc_02_51")
        );
        let other = map.tiles().sprite_id("furniture_shelving_01_41").unwrap();
        assert_eq!(
            rules.name(other, Some("livingroom"), (10775, 9424, 0), 3),
            Some("books&misc_02_63")
        );
    }
}
