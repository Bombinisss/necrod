//! Resolve shared Lua data before converting room, bag and procedural distributions.
//! A definition may refer to a previously declared list in the same file.
use super::{table_after, HashMap, LootTables, Table, Value};
use std::{fs, io, path::Path};

#[derive(Default)]
pub(super) struct Lists(HashMap<String, Table>);

impl Lists {
    fn read(&mut self, source: &str) {
        let mut rest = source;
        while !rest.is_empty() {
            let (line, next) = rest.split_once('\n').unwrap_or((rest, ""));
            if let Some((key, value)) = line.trim().split_once('=') {
                let name = key.trim();
                if (name.starts_with("ClutterTables.") || name.starts_with("BagsAndContainers."))
                    && value.trim_start().starts_with('{')
                {
                    if let Some(mut table) = table_after(rest, "=") {
                        self.resolve(&mut table);
                        self.0.insert(name.into(), table);
                    }
                }
            }
            rest = next;
        }
    }

    pub(super) fn resolve(&self, table: &mut Table) {
        for v in table
            .array
            .iter_mut()
            .chain(table.fields.iter_mut().map(|(_, v)| v))
        {
            match v {
                Value::Reference(name) => {
                    if let Some(source) = self.0.get(name) {
                        *v = Value::Table(source.clone());
                    }
                }
                Value::Table(child) => self.resolve(child),
                _ => {}
            }
        }
    }
}

impl LootTables {
    pub fn from_items_dir(dir: &Path) -> io::Result<Self> {
        let read = |name: &str| fs::read_to_string(dir.join(name));
        let mut lists = Lists::default();
        for file in [
            "BinJunk",
            "ClosetJunk",
            "CounterJunk",
            "DeskJunk",
            "ShelfJunk",
            "SideTableJunk",
            "BagsAndContainers",
        ] {
            lists.read(&read(&format!("Distribution_{file}.lua"))?);
        }
        for name in [
            "ClutterTables.BinJunk",
            "ClutterTables.ClosetJunk",
            "ClutterTables.CounterJunk",
            "ClutterTables.DeskJunk",
            "ClutterTables.ShelfJunk",
            "ClutterTables.SideTableJunk",
            "BagsAndContainers.SurvivorBag",
            "BagsAndContainers.BanditBag",
        ] {
            if lists
                .0
                .get(name)
                .and_then(|t| t.table("items"))
                .is_none_or(|t| t.array.is_empty())
            {
                return Err(io::Error::new(io::ErrorKind::InvalidData, name));
            }
        }
        Ok(Self::parse_shared(
            &read("Distributions.lua")?,
            &read("ProceduralDistributions.lua")?,
            &lists,
        )
        .with_suburbs(&read("SuburbsDistributions.lua")?))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn installed_room_aliases_follow_the_stock_merge_before_loot_rolls() {
        let dir = crate::find_media_dir().unwrap().join("lua/server/Items");
        let tables = LootTables::from_items_dir(&dir).unwrap();
        let source = fs::read_to_string(dir.join("SuburbsDistributions.lua")).unwrap();
        let mut counts = (0, 0, 0);
        for line in source.lines() {
            let Some((alias, target)) = line.trim().strip_prefix("SuburbsDistributions.")
                .and_then(|s| s.split_once(" = SuburbsDistributions.")) else { continue };
            if let Some(room) = tables.rooms.get(target) {
                let merged = &tables.rooms[alias];
                assert_eq!(merged.is_shop, room.is_shop);
                assert_eq!(merged.containers.len(), room.containers.len());
                for (kind, dist) in &room.containers {
                    assert_eq!(merged.containers[kind].procedural_lists, dist.procedural_lists);
                    assert_eq!(merged.containers[kind].items, dist.items);
                }
                counts.0 += 1;
            } else if let Some(bag) = tables.story_bags.get(target) {
                assert_eq!(tables.story_bags[alias].items, bag.items);
                counts.1 += 1;
            } else {
                assert!(!tables.rooms.contains_key(alias) && !tables.story_bags.contains_key(alias));
                counts.2 += 1;
            }
        }
        assert_eq!(counts, (38, 1, 2));
        let roll = |room, kind, seed| {
            let mut items = Vec::new();
            tables.fill(Some(room), kind, &mut super::super::Rng::new(seed), &mut |name, _| {
                items.push(name.to_owned());
                super::super::Spawn::Added
            });
            items
        };
        for (alias, target, kind) in [
            ("medicaloffice", "medical", "counter"),
            ("clinic", "medical", "counter"),
            ("medclinic", "medical", "desk"),
            ("garage", "mechanic", "metal_shelves"),
            ("house_kitchen", "kitchen", "counter"),
            ("clothesstore", "clothingstore", "shelves"),
        ] {
            assert!(tables.rooms.contains_key(alias), "{alias}");
            assert!(tables.has_exact_container(target, kind), "{target} {kind}");
            assert_eq!(tables.is_shop(alias), tables.is_shop(target));
            let mut total = 0;
            for seed in 1..=64 {
                let expected = roll(target, kind, seed);
                total += expected.len();
                assert_eq!(roll(alias, kind, seed), expected, "{alias} seed {seed}");
            }
            assert!(total > 0, "{target} {kind}");
        }
        assert!(!tables.has_exact_container("medicaloffice", "filingcabinet"));
        assert!(!tables.rooms.contains_key("burgerstorage"));
        assert!(!tables.rooms.contains_key("opthroom"));
        assert!(!tables.story_bags["Satchel"].items.is_empty());
    }

    #[test]
    fn installed_outfit_bag_lists_and_map_limits() {
        let dir = crate::find_media_dir().unwrap().join("lua/server/Items");
        let tables = LootTables::from_items_dir(&dir).unwrap();
        let bag = |name: &str| {
            tables
                .outfit_distribution(Some(name))
                .unwrap()
                .bags
                .as_deref()
                .unwrap()
        };
        for stem in [
            "Survivalist",
            "Survivalist02",
            "Survivalist03",
            "Survivalist04",
            "Survivalist05",
        ] {
            for (suffix, limit) in [("", 1), ("_Mid", 2), ("_Late", 2)] {
                let d = bag(&format!("{stem}{suffix}"));
                assert_eq!((d.max_map, d.stash_chance), (limit, 10));
                assert_eq!(d.items, bag("Survivalist").items);
                assert!(!d.items.is_empty());
            }
        }
        for (name, limit) in [
            ("Bandit", 0),
            ("PrivateMilitia", 0),
            ("Bandit_Early", 0),
            ("Bandit_Mid", 1),
            ("Bandit_Late", 1),
        ] {
            let d = bag(name);
            assert_eq!(
                (d.max_map, d.stash_chance),
                (limit, if limit > 0 { 10 } else { 0 })
            );
            assert_eq!(d.items, bag("Bandit").items);
            assert!(!d.items.is_empty());
        }
        assert_ne!(bag("Bandit").items, bag("Survivalist").items);
    }

    #[test]
    fn installed_furniture_junk_reaches_every_referencing_distribution() {
        let dir = crate::find_media_dir().unwrap().join("lua/server/Items");
        let tables = LootTables::from_items_dir(&dir).unwrap();
        for (name, count, weight, uses) in [
            ("LibraryCounter", 36, 8.0, 3),
            ("AnthropologyDesk", 86, 4.0, 26),
            ("LivingRoomShelf", 24, 2.0, 3),
            ("LivingRoomSideTable", 36, 2.0, 3),
        ] {
            let junk = tables.procedural[name].junk.as_deref().expect(name);
            assert!(junk.ignore_density);
            assert_eq!(junk.rolls, 1.0);
            assert_eq!(junk.items.len(), count, "{name}");
            assert_eq!(junk.items[0], ("BluePen".into(), weight));
            let actual = tables.procedural.values()
                .filter(|table| table.junk.as_deref() == Some(junk))
                .count();
            assert_eq!(actual, uses, "{name}");
        }
    }

    #[test]
    fn bin_and_closet_references_keep_stock_lists_and_map_weights() {
        let dir = crate::find_media_dir().unwrap().join("lua/server/Items");
        let tables = LootTables::from_items_dir(&dir).unwrap();
        let bin = tables.rooms["all"].containers["bin"]
            .junk
            .as_deref()
            .unwrap();
        let closet = tables.procedural["ClosetShelfGeneric"]
            .junk
            .as_deref()
            .unwrap();
        assert!(bin.is_trash && !closet.is_trash);
        for (list, count, chance) in [(bin, 1126, 0.005), (closet, 852, 0.01)] {
            assert_eq!(list.items.len(), count);
            assert!(list.ignore_density);
            assert_eq!(list.rolls, 1.);
            for name in [
                "WestpointMap",
                "MuldraughMap",
                "RiversideMap",
                "RosewoodMap",
                "MarchRidgeMap",
            ] {
                assert!(list.items.contains(&(name.into(), chance)));
            }
        }
        assert_eq!(&tables.rooms["drugshack"].containers["stove"], bin);
        assert_eq!(tables.story_bags["Bag_TrashBag"].items, bin.items);
        for name in [
            "ClosetInstruments",
            "ClosetSportsEquipment",
            "CrateRandomJunk",
            "JunkHoard",
        ] {
            assert_eq!(tables.procedural[name].junk.as_deref(), Some(closet));
        }
        assert_eq!(tables.procedural["BinGeneric"].junk.as_deref(), Some(bin));
    }
}
