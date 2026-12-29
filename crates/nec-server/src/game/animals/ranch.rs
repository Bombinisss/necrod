//! Authored livestock designations and the first, durable founder draw.
use super::{At, Game, HashMap, HashSet, Key, PacketType, Record, Rng, StoreWrite, Target};
mod definitions;
pub(super) use definitions::Definitions;
use definitions::Profile;
#[derive(Clone, Debug)]
pub(super) struct Ranch {
    origin: At,
    width: i32,
    height: i32,
    key: String,
    profiles: Vec<Profile>,
}
impl Record {
    pub(super) fn pending_ranch_body(&self) -> bool {
        self.health <= 0.
            && self.place == super::Place::Ground
            && (self.spawn.starts_with("m8:ranch:") || self.spawn.starts_with("m8:migration:"))
    }
}

impl Game {
    // WorldStreamer splits the login grid into several requests. Resolve a
    // ranch on its first overlapping chunk, before the client can miss a body
    // notification. Leave partial sites to the server cell load path.
    pub(crate) fn prepare_login_ranches(
        &mut self,
        incoming: (i32, i32),
        spawn: (f32, f32, f32),
        width: u8,
    ) {
        let start = (
            (spawn.0.floor() as i32).div_euclid(8) - i32::from(width / 2),
            (spawn.1.floor() as i32).div_euclid(8) - i32::from(width / 2),
        );
        self.prepare_ranches(|_, r| {
            let (x, y, _) = r.origin;
            let xs = x.div_euclid(8)..=(x + r.width - 1).div_euclid(8);
            let ys = y.div_euclid(8)..=(y + r.height - 1).div_euclid(8);
            xs.contains(&incoming.0)
                && ys.contains(&incoming.1)
                && *xs.start() >= start.0
                && *xs.end() < start.0 + i32::from(width)
                && *ys.start() >= start.1
                && *ys.end() < start.1 + i32::from(width)
        });
        self.flush_ranch_bodies();
    }

    // IsoChunk.AddRanchAnimals can run on any intersecting chunk.
    // A player can load the last corner without requesting the center again.
    pub(super) fn prepare_streamed_ranches(&mut self) {
        self.prepare_ranches(|game, ranch| ranch.fully_streamed(game));
    }

    fn prepare_ranches(&mut self, covers: impl Fn(&Game, &Ranch) -> bool) {
        let mut centers: Vec<_> = self
            .animals
            .ranches
            .iter()
            .filter_map(|(&k, rows)| rows.iter().any(|r| covers(self, r)).then_some(k))
            .collect();
        // The first loaded corner can belong to a larger enclosing pen
        // even when its center sorts after the enclosed one.
        centers.sort_unstable_by_key(|key| {
            (self.animals.ranches[key].iter().map(|r| r.origin).min(), *key)
        });
        for center in centers {
            let Some(rows) = self.animals.ranches.remove(&center) else {
                continue;
            };
            for ranch in rows {
                if !covers(self, &ranch) || ranch.populate(self).is_err() {
                    self.animals.ranches.entry(center).or_default().push(ranch);
                }
            }
        }
    }

    // The founder transaction persists each pending record. The corpse and its
    // change of place commit together, so restart can resume only unfinished rows.
    pub(super) fn flush_ranch_bodies(&mut self) {
        for id in std::mem::take(&mut self.animals.pending_ranch_bodies) {
            if let Some(a) = self
                .animals
                .records
                .get(&id)
                .filter(|a| a.pending_ranch_body())
            {
                if self
                    .commit_animal_body(
                        id,
                        a.clone(),
                        -1,
                        Some(super::DeathFeedback::Story),
                        vec![],
                    )
                    .is_err()
                {
                    self.animals.pending_ranch_bodies.insert(id);
                }
            }
        }
    }
}

fn mortality_bound(day: f64, female: bool) -> Option<u32> {
    let limit: u32 = if female { 190 } else { 250 };
    (day > 60.).then(|| limit.saturating_sub(day as u32))
}

type Founder = (Record, super::needs::Needs, Option<f32>);

pub(super) fn stage_founders(
    game: &Game,
    flock: Vec<Record>,
    rng: &mut Rng,
    writes: &mut Vec<StoreWrite>,
) -> Result<Vec<Founder>, &'static str> {
    let mothers: HashSet<_> = flock.iter().filter_map(|a| a.mother).collect();
    let mut staged = Vec::new();
    for mut a in flock {
        let genes = super::needs::Needs::read(&a, false)?;
        let species = &game.animals.species[&a.kind];
        if a.mother.is_some() && genes.die_at_birth {
            a.health = 0.;
        }
        if mothers.contains(&a.id) {
            // addBaby starts nursing even for species the player cannot milk.
            // Founders are still staged, so their genes are not in game.animals.needs.
            a.begin_lactation(species, genes, game.world_age);
            if let Some(state) = a.lactation.filter(|s| s.active && species.can_be_milked) {
                let max = species.milk * genes.max_milk.unwrap_or(1.0);
                let draw = 5.0 + (max - 5.0) * (rng.below(1 << 24) as f32 / 16777216.0);
                a.milk = draw.clamp(0.0, state.capacity);
            }
        }
        a.clamp_size(species, genes);
        let resistance = Game::select_animal_resistance(&a)?;
        writes.push(a.write()?);
        staged.push((a, genes, resistance));
    }
    if let Some((a, _, _)) = staged.last() {
        writes.push(StoreWrite::put(
            Key::Meta(super::STATE.to_owned()),
            (a.id as i16).to_be_bytes().to_vec(),
        ));
    }
    Ok(staged)
}

pub(super) fn install_founders(game: &mut Game, staged: Vec<Founder>) {
    for (a, genes, resistance) in staged {
        game.animals.next = a.id as i16;
        game.animals.spawned.insert(a.spawn.clone());
        game.animals.needs.insert(a.id, genes);
        game.animals.live_resistance.insert(a.id, resistance);
        if a.pending_ranch_body() {
            game.animals.pending_ranch_bodies.insert(a.id as i16);
        }
        game.animals.records.insert(a.id as i16, a);
    }
}

impl Ranch {
    // Zone.isFullyStreamed checks the first and last squares, inclusive.
    pub(super) fn fully_streamed(&self, game: &Game) -> bool {
        let (x, y, _) = self.origin;
        let loaded = |x: i32, y: i32| {
            game.loaded_server_cells.contains(&(x.div_euclid(64), y.div_euclid(64)))
        };
        loaded(x, y) && loaded(x + self.width - 1, y + self.height - 1)
    }

    pub(super) fn parse(
        definitions: &Definitions,
        name: &str,
        key: &str,
        origin: At,
        width: i32,
        height: i32,
    ) -> Option<Self> {
        if !(1..=512).contains(&width) || !(1..=512).contains(&height) {
            return None;
        }
        Some(Self {
            origin,
            width,
            height,
            key: format!("m8:ranch:{key}"),
            profiles: definitions.by_name.get(name)?.clone(),
        })
    }
    fn count_for(profile: &Profile, rng: &mut Rng, setting: u8) -> (u32, u32) {
        let chance = [0, 0, 7, 6, 20, 55, 85, 120][usize::from(setting.min(7))];
        if rng.below(100) >= chance {
            return (0, 0);
        }
        let hens = profile.females.0 + rng.below(profile.females.1 + 1 - profile.females.0);
        let toms = profile.males.0 + rng.below(profile.males.1 + 1 - profile.males.0);
        (
            hens,
            if rng.below(100) > profile.male_chance {
                0
            } else {
                toms
            },
        )
    }

    fn founder_square(
        &self,
        game: &Game,
        rng: &mut Rng,
        female: bool,
        occupied: &mut HashSet<At>,
    ) -> Option<At> {
        let (x, y, z) = self.origin;
        let mut draw = || (
            x + rng.below(self.width as u32) as i32,
            y + rng.below(self.height as u32) as i32,
            z,
        );
        // RandomizedRanchBase picks male coordinates directly, even on a shared square.
        if !female {
            return Some(draw());
        }
        // Zone.getRandomFreeSquareInZone calls isFree(true) up to 100 times.
        (0..100).find_map(|_| {
            let at = draw();
            let overlaps = |x: f32, y: f32, z: f32| {
                (x.floor() as i32, y.floor() as i32, z.floor() as i32) == at
            };
            if occupied.contains(&at)
                || !game.supports_ground_newborn(at)
                || game.positions.values().any(|&(x, y, z)| overlaps(x, y, z))
                || game.sensor_animal_positions().any(|[x, y, z]| overlaps(x, y, z))
                || game.zombies.living().any(|(p, z)| overlaps(p.x, p.y, f32::from(z)))
            {
                return None;
            }
            occupied.insert(at);
            Some(at)
        })
    }

    pub(super) fn resident(
        key: &str,
        game: &Game,
        rng: &mut Rng,
        kind: &str,
        at: At,
        n: usize,
        breed: Option<&str>,
        mother: Option<&Record>,
    ) -> Option<(Record, f32)> {
        let id = game.animals.next.checked_add(i16::try_from(n + 1).ok()?)?;
        let species = game.animals.species.get(kind)?;
        let mut a = game.newborn_animal(id, kind.to_owned(), at, game.world_age);
        a.spawn = format!("{key}:{n}");
        let mut breeds: Vec<_> = species.breeds.keys().collect();
        breeds.sort_unstable();
        a.breed = breed
            .filter(|b| species.breeds.contains_key(*b))
            .map(str::to_owned)
            .or_else(|| {
                breeds
                    .get(rng.below(breeds.len() as u32) as usize)
                    .map(|s| s.to_string())
            });
        if let Some(dam) = mother {
            a.mother = Some(dam.id);
            // Stock addBaby uses the dam for both draws when no sire was recorded.
            if !dam.genome.is_empty() {
                let rows = super::eggs::incubation::inherited_genome(
                    &dam.genome,
                    &[],
                    rng.next_u64(),
                    dam.roster(&game.animals.species[&dam.kind]),
                )?;
                a.genome = rows
                    .iter()
                    .map(nec_proto::animal::AnimalGene::encode)
                    .collect();
            }
        } else {
            game.stage_poultry_founder_genome(&mut a);
        }
        // randomizeAge and canHaveBaby share the live allele. 42.23 also saves
        // that choice for subsequent loads.
        let growth = super::needs::Needs::read(&a, false).ok()?.age_to_grow.unwrap_or(1.0);
        if key.starts_with("m8:migration:") && (!species.female || mother.is_some()) {
            return Some((a, growth));
        }
        let span = species
            .size_days
            .and_then(|days| super::maturity::adjusted_days(days, growth))
            .unwrap_or_default();
        let days = species.min_age_for_baby.unwrap_or_default()
            + rng.below((span - 5).max(1) as u32) as i32;
        // randomizeAge replaces the newborn age instead of adding to it.
        let days = days.max(species.min_age);
        a.initial_age_days = 0;
        a.born = game.world_age - f64::from(days) * 24.;
        a.egg_day = Some(i64::from(days));
        Some((a, growth))
    }

    pub(super) fn populate(&self, game: &mut Game) -> Result<(), &'static str> {
        if game.inventory.store().meta(&self.key).is_some() {
            return Ok(());
        }
        let seed = self.key.bytes().fold(game.zombie_seed, |s, b| {
            s.wrapping_mul(31).wrapping_add(u64::from(b))
        });
        let mut rng = Rng::new(seed);
        let profile = Profile::choose(&self.profiles, &mut rng).ok_or("unknown ranch selector")?;
        let old = self.key.trim_start_matches("m8:ranch:");
        let existing = [&profile.female, &profile.male]
            .iter()
            .any(|kind| game.animals.spawned.contains(&format!("{old}:{kind}")));
        let connected = game
            .animals
            .pens
            .values()
            .find_map(|p| p.seen_neighbor(self.origin, self.width, self.height));
        let (hens, toms) = if existing || connected.is_some() {
            (0, 0)
        } else {
            Self::count_for(&profile, &mut rng, game.sandbox.animal_ranch_chance)
        };
        let day = game.world_age / 24.
            + 30. * f64::from(game.sandbox.time_since_apocalypse.saturating_sub(1));
        let mut flock = Vec::new();
        let mut occupied = HashSet::new();
        let (x, y, z) = self.origin;
        let mut placement_failed = false;
        for i in 0..hens + toms {
            let Some(at) = self.founder_square(game, &mut rng, i < hens, &mut occupied) else {
                // randomizeRanch exits before naming the pen if a female cannot be placed.
                placement_failed = true;
                break;
            };
            let kind = if i < hens {
                &profile.female
            } else {
                &profile.male
            };
            let (mut adult, growth) = Self::resident(
                    &self.key,
                    game,
                    &mut rng,
                    kind,
                    at,
                    flock.len(),
                    profile.breed.as_deref(),
                    None,
                )
                .ok_or("missing ranch adult")?;
            // canHaveBaby checks the gene-adjusted minimum before late-world mortality.
            let species = &game.animals.species[kind];
            let eligible = i < hens
                && adult.is_female(species)
                && species.young.is_some()
                && adult.age_days(game.world_age) >= species.min_age_for_baby
                    .and_then(|base| super::maturity::adjusted_days(base, growth))
                    .unwrap_or_default();
            let dead = mortality_bound(day, i < hens).is_some_and(|n| rng.below(n) == 0);
            if dead {
                adult.health = 0.;
            }
            let baby = if eligible && rng.below(100) <= profile.baby_chance {
                let young = game.animals.species[kind]
                    .young
                    .as_deref()
                    .ok_or("missing ranch baby type")?;
                let (mut baby, _) = Self::resident(
                        &self.key,
                        game,
                        &mut rng,
                        young,
                        at,
                        flock.len() + 1,
                        adult.breed.as_deref(),
                        Some(&adult),
                    )
                    .ok_or("missing ranch baby")?;
                if dead {
                    baby.health = 0.;
                }
                Some(baby)
            } else {
                None
            };
            flock.push(adult);
            flock.extend(baby);
        }
        let mut writes = vec![StoreWrite::put(Key::Meta(self.key.clone()), vec![1])];
        let staged = stage_founders(game, flock, &mut rng, &mut writes)?;
        let id = (1..=100)
            .map(|_| f64::from(rng.below(9_999_999) + 1))
            .find(|id| !game.animals.pens.contains_key(&id.to_bits()))
            .ok_or("no free pen id")?;
        let mut data = vec![1, 1];
        data.extend(id.to_be_bytes());
        for v in [x, y, z, self.height, self.width] {
            data.extend(v.to_be_bytes());
        }
        nec_proto::services::put_utf(&mut data, "AnimalZone");
        let name = if let Some(name) = connected {
            name
        } else if !placement_failed && hens + toms > 0 {
            let display = game
                .animals
                .display_names
                .get(&format!("IGUI_AnimalType_Global_{}", profile.global))
                .unwrap_or(&profile.global);
            format!("Ranch {display} {}", rng.below(10000))
        } else {
            "Ranch".to_owned()
        };
        nec_proto::services::put_utf(&mut data, &name);
        data.extend(1_i32.to_be_bytes());
        let (key, Some(pen)) = super::pens::Pen::parse(&data).ok_or("bad ranch designation")?
        else {
            return Err("missing ranch designation");
        };
        let data = pen.data.clone();
        writes.push(StoreWrite::put(
            Key::Meta(format!("{}{key}", super::pens::PREFIX)),
            data.clone(),
        ));
        game.inventory
            .apply_item_edits(&[], writes)
            .map_err(|_| "ranch save failed")?;
        game.animals.pens.insert(key, pen);
        install_founders(game, staged);
        for actor in game.positions.keys().copied().collect::<Vec<_>>() {
            game.push(Target::Player(actor), PacketType::SyncZone, data.clone());
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cattle_ranch_waits_for_both_corner_cells_without_a_second_center_request() {
        let media = nec_game::find_media_dir().unwrap();
        let data = nec_game::GameData::load(&media, "Muldraugh, KY").unwrap();
        let mut game = Game::new(data.inventory(Box::new(nec_persist::MemoryStore::new()), 41));
        game.set_world(data.world.clone());
        game.load_topology(Some(&media)).unwrap();
        game.load_animals(Some(&media), &data.game_map, super::super::AnimalRules::default()).unwrap();
        let center = (9845 / 8, 7725 / 8);
        let coop = (9794 / 8, 7739 / 8);
        game.animals.ranches.retain(|&key, _| key == center || key == coop);
        game.sandbox.animal_ranch_chance = 7;
        game.set_relevant_range(1, 13);
        game.positions.insert(1, (9845., 7747., 0.));
        game.update_loaded_server_cells();
        game.animal_chunk(1, center.0, center.1);
        assert!(game.loaded_server_cells.contains(&(154, 121)));
        assert!(!game.loaded_server_cells.contains(&(152, 120)));
        assert!(game.animals.pens.is_empty());
        assert!(game.animals.ranches.contains_key(&center));
        game.positions.insert(1, (9824., 7725., 0.));
        game.update_loaded_server_cells();
        assert_eq!(game.animals.pens.len(), 2);
        assert!(game.animals.records.values().any(|a| a.kind == "cow"));
        assert!(game.animals.records.values().all(|a| matches!(a.kind.as_str(), "cow" | "bull" | "calf")));
        let count = game.animals.records.len();
        game.positions.clear();
        game.update_loaded_server_cells();
        game.positions.insert(1, (9824., 7725., 0.));
        game.update_loaded_server_cells();
        assert_eq!(game.animals.records.len(), count);
        assert_eq!(game.animals.pens.len(), 2);
    }

    #[test]
    fn polygon_ranches_are_indexed_at_their_inclusive_box_centers() {
        let media = nec_game::find_media_dir().unwrap();
        let mut ranches = HashMap::new();
        super::super::zone_spawns(&media, "Muldraugh, KY", &mut Vec::new(), &mut ranches);
        for (x, y, w, h) in [
            (9789, 7686, 112, 79),
            (282, 9770, 9, 7),
            (271, 9770, 9, 7),
            (10421, 10115, 25, 49),
            (10469, 10143, 29, 21),
            (10486, 10119, 11, 21),
            (10479, 10092, 9, 7),
            (10926, 10112, 13, 9),
            (10658, 10469, 17, 19),
        ] {
            let center = ((x + w / 2) / 8, (y + h / 2) / 8);
            let count = ranches[&center].iter().filter(|r| {
                (r.origin, r.width, r.height) == ((x, y, 0), w, h)
            }).count();
            assert_eq!(count, 1, "{x},{y}");
        }
        for points in ["0,1,2,3", "1,2,3,4,5,6,7", "1,2,x,4,5,6"] {
            let bad = format!(r#"geometry = "polygon", points = {{ {points} }}"#);
            assert!(super::super::spawn_bounds(&bad, true).is_none());
        }
    }

    #[test]
    fn stock_ranch_age_thresholds() {
        assert_eq!(mortality_bound(60., true), None);
        assert_eq!(mortality_bound(60.01, true), Some(130));
        assert_eq!(mortality_bound(240., true), Some(0));
        assert_eq!(mortality_bound(240., false), Some(10));
        assert_eq!(mortality_bound(250., false), Some(0));
    }
    #[test]
    fn ranch_profiles_select_and_publish_stock_species() {
        let media = nec_game::find_media_dir().unwrap();
        let data = nec_game::GameData::load(&media, "Muldraugh, KY").unwrap();
        let defs = Definitions::load(&media);
        assert_eq!(defs.by_name.len(), 22);
        assert_eq!(defs.by_name[""].len(), 17);
        for (name, n) in [
            ("poultry", 2),
            ("poultrylarge", 2),
            ("notchicken", 3),
            ("notchickenlarge", 3),
        ] {
            let choices = &defs.by_name[name];
            assert_eq!(choices.len(), n);
            let selected = (0..200)
                .map(|seed| {
                    Profile::choose(choices, &mut Rng::new(seed))
                        .unwrap()
                        .female
                })
                .collect::<HashSet<_>>();
            assert_eq!(selected.len(), n);
        }
        let mut game = Game::new(data.inventory(Box::new(nec_persist::MemoryStore::new()), 41));
        game.set_world(data.world.clone());
        game.load_topology(Some(&media)).unwrap();
        game.load_animals(
            Some(&media),
            &data.game_map,
            super::super::AnimalRules::default(),
        )
        .unwrap();
        game.sandbox.animal_ranch_chance = 7;
        assert!(game
            .animals
            .spawns
            .values()
            .flatten()
            .all(|s| matches!(s.kind.as_str(), "doe" | "buck")));
        data.world.with_square_reads(|| {
            let at = (13010, 1565, 0);
            let pen = Ranch::parse(&defs, "cow", "single", at, 1, 1).unwrap();
            let mut rng = Rng::new(1);
            let mut occupied = HashSet::new();
            assert_eq!(pen.founder_square(&game, &mut rng, true, &mut occupied), Some(at));
            assert_eq!(pen.founder_square(&game, &mut rng, true, &mut occupied), None);
            assert_eq!(pen.founder_square(&game, &mut rng, false, &mut occupied), Some(at));
            for (name, profiles) in &defs.by_name {
                if name.is_empty() {
                    continue;
                }
                let ranch = Ranch::parse(&defs, name, name, (12999, 1554, 0), 20, 20).unwrap();
                let start = game.animals.next;
                ranch
                    .populate(&mut game)
                    .unwrap_or_else(|e| panic!("{name}: {e}"));
                let count = game.animals.next;
                assert!(count > start, "{name}");
                let founders = game
                    .animals
                    .records
                    .iter()
                    .filter(|(id, _)| **id > start)
                    .map(|(_, a)| a)
                    .collect::<Vec<_>>();
                let females = founders
                    .iter()
                    .filter(|a| a.mother.is_none() && profiles.iter().any(|p| p.female == a.kind))
                    .count();
                let profile = profiles
                    .iter()
                    .find(|p| founders.iter().any(|a| a.kind == p.female))
                    .unwrap();
                assert!(
                    (profile.females.0..=profile.females.1).contains(&(females as u32)),
                    "{name}"
                );
                if name == "chickensmall" {
                    assert!(founders.iter().all(|a| a.kind != "cockerel"));
                }
                if name == "rabbit" {
                    // A guaranteed draw still requires the mother's adjusted age.
                    let base = game.animals.species[&profile.female].min_age_for_baby.unwrap();
                    for dam in founders.iter().filter(|a| a.kind == profile.female) {
                        let gene = game.animals.needs[&dam.id].age_to_grow.unwrap_or(1.0);
                        let minimum = (base as f32 * (0.25 - gene / 4.0 + 1.0)) as i32;
                        let ready = dam.age_days(game.world_age) >= minimum;
                        let kits = founders.iter().filter(|a| a.mother == Some(dam.id)).count();
                        assert_eq!(kits, usize::from(ready));
                    }
                }
                for a in founders {
                    if let Some(m) = a.mother {
                        assert_eq!(a.breed, game.animals.records[&(m as i16)].breed);
                    }
                }
                ranch.populate(&mut game).unwrap();
                assert_eq!(count, game.animals.next);
            }
            for name in ["cow", "sheep", "pig", "rabbit", "chicken"] {
                let mut ranch = Ranch::parse(
                    &defs,
                    name,
                    &format!("family-{name}"),
                    (12999, 1554, 0),
                    20,
                    20,
                )
                .unwrap();
                ranch.profiles[0].baby_chance = 100;
                let start = game.animals.next;
                ranch.populate(&mut game).unwrap();
                let mut babies = 0;
                for child in game
                    .animals
                    .records
                    .values()
                    .filter(|a| a.id > i32::from(start) && a.mother.is_some())
                {
                    babies += 1;
                    assert_eq!(child.initial_age_days, 0);
                    let dam = &game.animals.records[&(child.mother.unwrap() as i16)];
                    let species = &game.animals.species[&dam.kind];
                    let growth = game.animals.needs[&dam.id].age_to_grow.unwrap_or(1.0);
                    let base = species.min_age_for_baby.unwrap_or_default();
                    assert!(dam.age_days(game.world_age) >= (base as f32 * (1.25 - growth / 4.0)) as i32);
                    if name != "chicken" {
                        assert!(!dam.genome.is_empty(), "{name}");
                    }
                    assert_eq!(child.genome.len(), dam.genome.len());
                    let decode = |row: &Vec<u8>| {
                        nec_proto::animal::AnimalGene::read(&mut nec_proto::Reader::new(row))
                            .unwrap()
                    };
                    for gene in child.genome.iter().map(decode) {
                        let parent = dam
                            .genome
                            .iter()
                            .map(decode)
                            .find(|p| p.name == gene.name)
                            .unwrap();
                        for allele in &gene.alleles {
                            assert!(
                                parent.alleles.iter().any(|a| {
                                    super::super::poultry_genetics::possible_child(a, allele)
                                }),
                                "{name} {}",
                                gene.name
                            );
                        }
                    }
                    if name == "chicken" {
                        assert!(dam.lactation.is_none());
                        continue;
                    }
                    let state = dam.lactation.unwrap();
                    assert!(state.active);
                    let gene = game.animals.needs[&dam.id].max_milk.unwrap_or(1.);
                    assert_eq!(state.capacity, species.min_milk * gene);
                    if matches!(name, "cow" | "sheep") {
                        assert!((5.0_f32.min(state.capacity)..=state.capacity).contains(&dam.milk));
                    } else {
                        assert_eq!(dam.milk, 0.);
                    }
                }
                assert!(babies > 0, "{name}");
            }
            let neighbor =
                Ranch::parse(&defs, "pig", "connected", (13019, 1554, 0), 20, 20).unwrap();
            let count = game.animals.next;
            neighbor.populate(&mut game).unwrap();
            assert_eq!(count, game.animals.next);
        });
    }

    #[test]
    fn turkey_designation_and_founders_commit_once_even_after_removal() {
        let media = nec_game::find_media_dir().unwrap();
        let data = nec_game::GameData::load(&media, "Muldraugh, KY").unwrap();
        let (store, fail) = nec_game::fixtures::store_with_failure_injection(Box::new(
            nec_persist::MemoryStore::new(),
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
        let ranch = game.animals.ranches[&(1518 / 8, 6346 / 8)][0].clone();
        assert_eq!(ranch.profiles[0].females, (3, 8));
        assert_eq!(ranch.profiles[0].males, (1, 1));
        assert_eq!(
            Ranch::count_for(&ranch.profiles[0], &mut Rng::new(1), 1),
            (0, 0)
        );
        game.sandbox.animal_ranch_chance = 7;
        fail();
        assert!(ranch.populate(&mut game).is_err());
        assert!(game.animals.records.is_empty() && game.animals.pens.is_empty());
        ranch.populate(&mut game).unwrap();
        let count = game.animals.records.len();
        let number = |kind| {
            game.animals
                .records
                .values()
                .filter(|r| r.kind == kind)
                .count()
        };
        assert!((3..=8).contains(&number("turkeyhen")));
        assert_eq!(number("gobblers"), 1);
        for bird in game.animals.records.values() {
            if let Some(id) = bird.mother {
                assert_eq!(game.animals.records[&(id as i16)].kind, "turkeyhen");
            }
        }
        let id = *game.animals.pens.keys().next().unwrap();
        let mut remove = vec![1, 0];
        remove.extend(id.to_be_bytes());
        game.positions.insert(1, (1518., 6346., 0.));
        game.sync_pen(1, &remove);
        ranch.populate(&mut game).unwrap();
        assert!(game.animals.pens.is_empty());
        assert_eq!(game.animals.records.len(), count);

        let center = (10718 / 8, 9393 / 8);
        game.sandbox.time_since_apocalypse = 10;
        game.prepare_login_ranches(center, (10718., 9393., 0.), 1);
        assert!(game.animals.ranches.contains_key(&center));
        assert_eq!(game.animals.records.len(), count);
        let first = (10723 / 8, 9390 / 8);
        let spawn = (10744., 9410., 0.);
        game.prepare_login_ranches(first, spawn, 13);
        assert!(!game.animals.ranches.contains_key(&center));
        assert!(game.animals.records.len() > count);
        assert!(game
            .animals
            .records
            .values()
            .filter(|a| a.kind == "hen")
            .all(|a| a.place == super::super::Place::Dead));
        let count = game.animals.records.len();
        game.prepare_login_ranches(center, spawn, 13);
        assert_eq!(game.animals.records.len(), count);
        let mut late = ranch.clone();
        late.key.push_str(":late");
        game.sandbox.time_since_apocalypse = 10;
        late.populate(&mut game).unwrap();
        let pending = game.animals.pending_ranch_bodies.clone();
        assert_eq!(pending.len(), game.animals.records.len() - count);
        assert!(pending.len() >= 4);
        fail();
        game.flush_ranch_bodies();
        assert_eq!(game.animals.pending_ranch_bodies.len(), 1);
        assert_eq!(game.animals.pending_ranch_bodies.first(), pending.first());
        // Drop the runtime queue and reconstruct it solely from saved records.
        game.animals = Default::default();
        game.load_animals(
            Some(&media),
            &data.game_map,
            super::super::AnimalRules::default(),
        )
        .unwrap();
        assert_eq!(game.animals.pending_ranch_bodies.len(), 1);
        assert_eq!(game.animals.pending_ranch_bodies.first(), pending.first());
        game.flush_ranch_bodies();
        assert!(game.animals.pending_ranch_bodies.is_empty());
        for id in pending {
            let body = &game.animals.records[&id];
            assert_eq!(body.place, super::super::Place::Dead);
            assert!(body.carcass.is_some());
        }
    }
}
