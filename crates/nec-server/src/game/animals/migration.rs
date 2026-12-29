//! Authored Animal zones are migration paths, separate from Ranch designations.
use super::{animal_chunk_at, ranch, Game, HashMap, Key, Record, Rng, StoreWrite};
use std::path::Path;

#[derive(Clone, Debug)]
pub(super) struct Group {
    key: String,
    center: [f32; 2],
    definition: Definition,
    seed: u64,
}

#[derive(Clone, Debug)]
struct Definition {
    male: String,
    female: String,
    young: String,
    breeds: Vec<String>,
    males: u32,
    min: u32,
    max: u32,
    baby_chance: u32,
}

fn definitions(source: &str) -> HashMap<String, Definition> {
    let mut fields = HashMap::new();
    let mut aliases = Vec::new();
    for line in source.lines() {
        let Some((group, tail)) = line
            .trim()
            .strip_prefix("MigrationGroupDefinitions[\"")
            .and_then(|s| s.split_once("\"]."))
        else {
            continue;
        };
        let Some((field, value)) = tail.split_once('=') else {
            continue;
        };
        let value = value.split(';').next().unwrap().trim().trim_matches('"');
        if field.trim().ends_with(".animal") {
            // Each 42.23 alias has exactly one member with weight 100.
            aliases.push((group, value));
        }
        fields
            .entry(group)
            .or_insert_with(HashMap::new)
            .insert(field.trim(), value);
    }
    let mut result: HashMap<_, _> = fields
        .into_iter()
        .filter_map(|(name, f)| {
            let number = |key| f.get(key)?.parse::<u32>().ok();
            let min = number("minAnimal")?;
            let max = number("maxAnimal")?;
            if min > max || max > 256 {
                return None;
            }
            Some((
                name.to_owned(),
                Definition {
                    male: f.get("male")?.to_string(),
                    female: f.get("female")?.to_string(),
                    young: f.get("baby")?.to_string(),
                    breeds: f
                        .get("possibleBreed")?
                        .split(',')
                        .map(str::to_owned)
                        .collect(),
                    males: number("maxMale")?.min(256),
                    min,
                    max,
                    baby_chance: number("babyChance")?,
                },
            ))
        })
        .collect();
    for (alias, target) in aliases {
        if let Some(def) = result.get(target).cloned() {
            result.insert(alias.to_owned(), def);
        }
    }
    result
}

// AnimalZone.getPointOnPolyline samples by arc length, with tile-center
// coordinates. A polygon closes only if the authored vertices repeat.
fn point(vertices: &[[f32; 2]], t: f32) -> Option<[f32; 2]> {
    let length = |pair: &[[f32; 2]]| (pair[1][0] - pair[0][0]).hypot(pair[1][1] - pair[0][1]);
    let mut remaining = vertices.windows(2).map(length).sum::<f32>() * t.clamp(0., 1.);
    for pair in vertices.windows(2) {
        let segment = length(pair);
        if segment > 0. && remaining <= segment {
            return Some(std::array::from_fn(|i| {
                pair[0][i] + 0.5 + (pair[1][i] - pair[0][i]) * remaining / segment
            }));
        }
        remaining -= segment;
    }
    None
}

fn routes(source: &str, map: &str, seed: u64, defs: &HashMap<String, Definition>) -> Vec<Group> {
    source
        .split("\n  { name = ")
        .filter_map(|row| {
            let head = row.lines().next()?;
            if !head.contains("type = \"Animal\"")
                || !(head.contains("geometry = \"polyline\"")
                    || head.contains("geometry = \"polygon\""))
            {
                return None;
            }
            let properties = row.split_once("properties = {")?.1.split_once('}')?.0;
            if !properties.contains("Action = \"Follow\"")
                || properties.contains("SpawnAnimals = false")
            {
                return None;
            }
            let kind = properties
                .split_once("AnimalType = \"")?
                .1
                .split_once('"')?
                .0;
            let definition = defs.get(kind)?.clone();
            let raw = head.split_once("points = {")?.1.split_once('}')?.0;
            let coords: Vec<_> = raw
                .split(',')
                .map(|s| s.trim().parse::<i32>().ok())
                .collect::<Option<_>>()?;
            if coords.len() % 2 != 0 {
                return None;
            }
            let points: Vec<_> = coords
                .chunks_exact(2)
                .map(|p| [p[0] as f32, p[1] as f32])
                .collect();
            let hash = map
                .bytes()
                .chain(raw.bytes())
                .fold(0u64, |h, b| h.wrapping_mul(31).wrapping_add(b as u64));
            let group = match kind {
                "small" => "rabbit",
                "large" => "deer",
                _ => kind,
            };
            let key = format!("m8:migration:{group}:{hash:016x}");
            let mut rng = Rng::new(seed ^ hash);
            let center = point(&points, rng.below(1 << 24) as f32 / 16777216.)?;
            Some(Group {
                key,
                center,
                definition,
                seed: rng.next_u64(),
            })
        })
        .collect()
}

pub(super) fn load(media: &Path, maps: &str, seed: u64) -> HashMap<(i32, i32), Vec<Group>> {
    let mut result = HashMap::new();
    let Ok(data) = std::fs::read_to_string(
        media.join("lua/shared/Definitions/animal/MigrationGroupDefinitions.lua"),
    ) else {
        return result;
    };
    let defs = definitions(&data);
    for map in maps.split(';').map(str::trim) {
        let Ok(data) = std::fs::read_to_string(media.join("maps").join(map).join("objects.lua"))
        else {
            continue;
        };
        for g in routes(&data, map, seed, &defs) {
            let [x, y] = g.center;
            result
                .entry(animal_chunk_at(x.floor() as i32, y.floor() as i32))
                .or_insert_with(Vec::new)
                .push(g);
        }
    }
    result
}

impl Record {
    pub(super) fn migration(&self) -> Option<&str> {
        if self.domesticated {
            return None;
        }
        self.spawn
            .strip_prefix("m8:migration:")?
            .split_once(':')
            .map(|(name, _)| name)
    }

    pub(super) fn is_wild(&self, species: &super::Species) -> bool {
        species.wild || self.migration().is_some()
    }
}

impl Group {
    pub(super) fn populate(&self, game: &mut Game) -> Result<(), &'static str> {
        if game.inventory.store().meta(&self.key).is_some() {
            return Ok(());
        }
        let mut rng = Rng::new(self.seed);
        let d = &self.definition;
        let mut flock = Vec::new();
        let females = d.min + rng.below(d.max - d.min + 1);
        let at = (
            self.center[0].floor() as i32,
            self.center[1].floor() as i32,
            0,
        );
        for i in 0..d.males + females {
            let kind = if i < d.males { &d.male } else { &d.female };
            let breed = &d.breeds[rng.below(d.breeds.len() as u32) as usize];
            let (adult, growth) = ranch::Ranch::resident(
                &self.key,
                game,
                &mut rng,
                kind,
                at,
                flock.len(),
                Some(breed),
                None,
            )
            .ok_or("missing migration adult")?;
            let species = &game.animals.species[kind];
            let eligible = i >= d.males
                && species.young.is_some()
                && adult.age_days(game.world_age)
                    >= species
                        .min_age_for_baby
                        .and_then(|base| super::maturity::adjusted_days(base, growth))
                        .unwrap_or_default();
            let baby = if eligible && rng.below(100) < d.baby_chance {
                Some(
                    ranch::Ranch::resident(
                        &self.key,
                        game,
                        &mut rng,
                        &d.young,
                        at,
                        flock.len() + 1,
                        adult.breed.as_deref(),
                        Some(&adult),
                    )
                    .ok_or("missing migration young")?
                    .0,
                )
            } else {
                None
            };
            flock.push(adult);
            flock.extend(baby);
        }
        // AnimalManagerMain keeps the entire group inside the loaded chunk.
        for animal in &mut flock {
            for (i, &center) in self.center.iter().enumerate() {
                let min = (center / 8.).floor() * 8.;
                animal.position[i] =
                    (center + rng.below(6) as f32 - 3.).clamp(min + 0.1, min + 7.9);
            }
            animal.origin = animal.at();
            animal.direction = rng.below(8) as u8;
            animal.stress = 0.5 + rng.below(30000) as f32 / 100000.;
        }
        let mut writes = vec![StoreWrite::put(Key::Meta(self.key.clone()), vec![1])];
        let staged = ranch::stage_founders(game, flock, &mut rng, &mut writes)?;
        game.inventory
            .apply_item_edits(&[], writes)
            .map_err(|_| "migration save failed")?;
        ranch::install_founders(game, staged);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn animal_geometry_uses_segment_length_and_filters_nonspawning_paths() {
        let points = [[0., 0.], [3., 0.], [3., 9.]];
        assert_eq!(point(&points, 0.5), Some([3.5, 3.5]));
        assert_eq!(point(&points, 1.), Some([3.5, 9.5]));
        assert_eq!(point(&[[9., 9.], [9., 9.]], 0.5), None);
        let media = nec_game::find_media_dir().unwrap();
        let data = std::fs::read_to_string(
            media.join("lua/shared/Definitions/animal/MigrationGroupDefinitions.lua"),
        )
        .unwrap();
        let defs = definitions(&data);
        let row="\n  { name = \"\", type = \"Animal\", z = 0, geometry = \"polygon\", points = { 0, 0, 3, 0, 3, 9 }, properties = { AnimalType = \"large\", Action = \"Follow\" } },";
        assert_eq!(routes(row, "test", 1, &defs).len(), 1);
        for skip in [
            row.replace("Animal\"", "Ranch\""),
            row.replace("Follow", "Sleep"),
            row.replace("Action =", "SpawnAnimals = false, Action ="),
        ] {
            assert!(routes(&skip, "test", 1, &defs).is_empty());
        }
    }

    #[test]
    fn all_authored_migration_groups_are_atomic_and_retained_once() {
        let media = nec_game::find_media_dir().unwrap();
        let data = nec_game::GameData::load(&media, "Muldraugh, KY").unwrap();
        let path = std::env::temp_dir().join(format!(
            "necrod-animal-routes-{}-{}.db",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let (store, fail) = nec_game::fixtures::store_with_failure_injection(Box::new(
            nec_persist::SqliteStore::open(&path).unwrap(),
        ));
        let mut game = Game::new(data.inventory(store, 41));
        game.set_world(data.world.clone());
        game.load_topology(Some(&media)).unwrap();
        game.load_animals(
            Some(&media),
            &data.game_map,
            super::super::AnimalRules::default(),
        )
        .unwrap();
        let groups = std::mem::take(&mut game.animals.migration);
        assert_eq!(groups.values().flatten().count(), 21);
        fail();
        assert!(groups
            .values()
            .flatten()
            .next()
            .unwrap()
            .populate(&mut game)
            .is_err());
        assert!(game.animals.records.is_empty());
        for (chunk, rows) in groups {
            for group in rows {
                let d = &group.definition;
                group.populate(&mut game).unwrap();
                let n = game.animals.records.len();
                group.populate(&mut game).unwrap();
                assert_eq!(game.animals.records.len(), n);
                let members: Vec<_> = game
                    .animals
                    .records
                    .values()
                    .filter(|a| a.spawn.starts_with(&group.key))
                    .collect();
                let count = |kind: &str| members.iter().filter(|a| a.kind == kind).count() as u32;
                assert_eq!(count(&d.male), d.males);
                assert!((d.min..=d.max).contains(&count(&d.female)));
                assert!(count(&d.young) <= count(&d.female));
                for a in members {
                    assert_eq!(animal_chunk_at(a.at().0, a.at().1), chunk);
                    assert!(a.is_wild(&game.animals.species[&a.kind]));
                    assert!(d
                        .breeds
                        .iter()
                        .any(|b| b == a.breed(&game.animals.species[&a.kind])));
                    assert!(matches!(
                        a.migration(),
                        Some("deer" | "rabbit" | "predator")
                    ));
                }
            }
        }
        assert!(game.animals.pens.is_empty());
        let identities = |g: &Game| {
            g.animals
                .records
                .iter()
                .map(|(&id, a)| {
                    (
                        id,
                        (a.spawn.clone(), a.kind.clone(), a.genome.clone(), a.mother),
                    )
                })
                .collect::<HashMap<_, _>>()
        };
        let original = identities(&game);
        drop(game);
        let store = Box::new(nec_persist::SqliteStore::open(&path).unwrap());
        let mut reopened = Game::new(data.inventory(store, 41));
        reopened.set_world(data.world.clone());
        reopened.load_topology(Some(&media)).unwrap();
        reopened
            .load_animals(
                Some(&media),
                &data.game_map,
                super::super::AnimalRules::default(),
            )
            .unwrap();
        for group in std::mem::take(&mut reopened.animals.migration)
            .values()
            .flatten()
        {
            group.populate(&mut reopened).unwrap();
        }
        assert_eq!(identities(&reopened), original);
        drop(reopened);
        std::fs::remove_file(path).unwrap();
    }
}
