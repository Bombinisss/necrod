//! IsoChunk.AddCorpses vermin on the ground floor. getSquareRegion()
//! falls back to "General", so an unnamed region is still eligible.
mod trash;

use super::{key_number, At, ContainerId, Game, ItemEdit, PacketType, Rng};

#[derive(Debug, PartialEq, Clone, Copy)]
enum Tag {
    Poor,
    Rich,
    University,
    Gas2Go,
    Fossoil,
    Trailer,
    RichLoot,
    OtherZombie,
    OtherLoot,
}

pub(super) struct Zone {
    tag: Tag,
    bounds: (i32, i32, i32, i32),
    polygon: Vec<(i32, i32)>,
}

impl Zone {
    pub(super) fn parse(line: &str) -> Option<Self> {
        let kind = line.split_once("type = \"")?.1.split('"').next()?;
        let name = line.split_once("name = \"")?.1.split('"').next()?;
        let tag = match (kind, name) {
            ("ZombiesType", "StreetPoor") => Tag::Poor,
            ("ZombiesType", "Rich") => Tag::Rich,
            ("ZombiesType", "University") => Tag::University,
            ("ZombiesType", "Fossoil") => Tag::Fossoil,
            ("ZombiesType", "Gas2Go") => Tag::Gas2Go,
            ("ZombiesType", _) => Tag::OtherZombie,
            ("LootZone", "Rich") => Tag::RichLoot,
            ("LootZone", _) => Tag::OtherLoot,
            ("TrailerPark", _) => Tag::Trailer,
            _ => return None,
        };
        if key_number(line, " z = ") != Some(0) {
            return None;
        }
        let mut polygon = Vec::new();
        let bounds = if line.contains("points = {") {
            polygon = super::zone_polygon(line)?;
            (
                polygon.iter().map(|p| p.0).min()?,
                polygon.iter().map(|p| p.1).min()?,
                polygon.iter().map(|p| p.0).max()?,
                polygon.iter().map(|p| p.1).max()?,
            )
        } else {
            let x = key_number(line, " x = ")?;
            let y = key_number(line, " y = ")?;
            (
                x,
                y,
                x + key_number(line, "width = ")?,
                y + key_number(line, "height = ")?,
            )
        };
        Some(Self {
            tag,
            bounds,
            polygon,
        })
    }
    fn contains(&self, x: i32, y: i32) -> bool {
        let (l, t, r, b) = self.bounds;
        if x < l || x >= r || y < t || y >= b {
            return false;
        }
        let Some(&(mut ax, mut ay)) = self.polygon.last() else {
            return true;
        };
        let (px, py) = (x as f64 + 0.5, y as f64 + 0.5);
        let mut inside = false;
        for &(bx, by) in &self.polygon {
            if (ay as f64 > py) != (by as f64 > py)
                && px < ax as f64 + (py - ay as f64) * (bx - ax) as f64 / (by - ay) as f64
            {
                inside = !inside;
            }
            (ax, ay) = (bx, by);
        }
        inside
    }
}

fn odds(index: u32, poor: bool, rich: bool) -> (u32, u32) {
    let scale = if poor { 2 } else { 1 };
    (
        (if rich { 800 } else { 400 }) / scale,
        ((index / 10) * scale).clamp(1, 7),
    )
}

fn adjacent(at: At, rng: &mut Rng) -> At {
    let (dx, dy) = [
        (-1, -1),
        (0, -1),
        (1, -1),
        (1, 0),
        (1, 1),
        (0, 1),
        (-1, 1),
        (-1, 0),
    ][rng.below(8) as usize];
    (at.0 + dx, at.1 + dy, at.2)
}

pub(super) fn rat(kind: &str) -> bool {
    matches!(kind, "rat" | "ratfemale" | "ratbaby")
}

fn escape(at: At, x: f32, y: f32) -> (i32, i32) {
    let dx = at.0 as f32 + 0.5 - x;
    let dy = at.1 as f32 + 0.5 - y;
    let distance = dx.hypot(dy);
    if distance == 0. {
        return (at.0, at.1 - 30);
    }
    (
        at.0 + (30. * dx / distance).floor() as i32,
        at.1 + (30. * dy / distance).floor() as i32,
    )
}

// BaseAnimalBehavior.spotted and Rand.AdjustForFramerate on a dedicated
// server. A roll equal to the threshold succeeds.
fn spotted(dist: f32, cosine: f32, dz: i32, flags: i16, levels: [u8; 4], roll: u32) -> bool {
    use nec_proto::zombie::PlayerPosition as Motion;
    if dz.abs() > 1 || dist >= 10. {
        return false;
    }
    if dist < 3. {
        return true;
    }
    if flags & Motion::DEFERRED_MOVEMENT == 0 {
        return false;
    }
    let mut chance = if flags & Motion::RUNNING != 0 {
        500000.
    } else if flags & Motion::SNEAKING != 0 {
        800.
    } else {
        8000.
    };
    chance *= 1. + (10. - dist);
    for (level, weight) in levels.into_iter().zip([0.5, 0.3, 0.25, 0.25]) {
        chance /= (f32::from(level) + 2.) * weight;
    }
    chance /= (1 + dz.abs() * 5) as f32;
    chance *= if cosine < -0.4 {
        1. / 16.
    } else if cosine < -0.2 {
        1. / 3.
    } else if cosine < 0.2 {
        1. / 1.5
    } else if cosine <= 0.4 {
        3.
    } else if cosine <= 0.6 {
        11.
    } else if cosine <= 0.8 {
        24.
    } else {
        44.
    };
    roll <= chance as u32
}

pub(super) struct Flight {
    goal: (i32, i32),
    hit_escape: Option<(At, u64)>,
    // Reverse path. Retain detours that initially move away from the goal.
    path: Vec<At>,
}

impl Flight {
    pub(super) fn new(goal: (i32, i32)) -> Self {
        Self {
            goal,
            hit_escape: None,
            path: Vec::new(),
        }
    }

    pub(super) fn from_hit(start: At, goal: (i32, i32)) -> Self {
        Self { hit_escape: Some((start, 0)), ..Self::new(goal) }
    }

    fn direct_step(&self, start: At) -> At {
        let (dx, dy) = (self.goal.0 - start.0, self.goal.1 - start.1);
        if dx.abs() > dy.abs() {
            (start.0 + dx.signum(), start.1, start.2)
        } else {
            (start.0, start.1 + dy.signum(), start.2)
        }
    }

    pub(super) fn step(&mut self, start: At, mut open: impl FnMut(At, At) -> bool) -> Option<At> {
        if let Some(next) = self.path.pop() {
            if open(start, next) {
                return Some(next);
            }
            self.path.clear();
        }
        let (dx, dy) = (self.goal.0 - start.0, self.goal.1 - start.1);
        if dx == 0 && dy == 0 {
            return None;
        }
        let direct = self.direct_step(start);
        if open(start, direct) {
            return Some(direct);
        }
        // An obstacle can require several steps parallel to a wall. Bound
        // search per animal and prefer a reachable partial route to stalling.
        use std::{
            cmp::Reverse,
            collections::{BinaryHeap, HashMap},
        };
        let remaining = |p: At| p.0.abs_diff(self.goal.0) + p.1.abs_diff(self.goal.1);
        let mut queue = BinaryHeap::new();
        let mut visited = HashMap::from([(start, (0u32, start))]);
        queue.push(Reverse((remaining(start), remaining(start), start)));
        let mut best = start;
        while let Some(Reverse((score, h, at))) = queue.pop() {
            let cost = score - h;
            if cost > visited[&at].0 {
                continue;
            }
            if h < remaining(best) {
                best = at;
            }
            if h == 0 || visited.len() >= 256 {
                break;
            }
            let (x, y, z) = at;
            for next in [(x + 1, y, z), (x - 1, y, z), (x, y + 1, z), (x, y - 1, z)] {
                if visited.get(&next).is_some_and(|&(old, _)| old <= cost + 1) || !open(at, next) {
                    continue;
                }
                let distance = remaining(next);
                visited.insert(next, (cost + 1, at));
                queue.push(Reverse((cost + 1 + distance, distance, next)));
            }
        }
        while best != start {
            self.path.push(best);
            best = visited[&best].1;
        }
        if let Some(next) = self.path.pop() {
            return Some(next);
        }
        // An unreachable target across a long fence must not end a hit escape
        // at the fence. Follow a clear side that increases separation instead.
        let (origin, _) = self.hit_escape?;
        let distance = |p: At| (p.0 - origin.0).pow(2) + (p.1 - origin.1).pow(2);
        let (x, y, z) = start;
        let next = [(x - 1, y, z), (x + 1, y, z), (x, y - 1, z), (x, y + 1, z)]
            .into_iter()
            .filter(|&p| distance(p) > distance(start) && open(start, p))
            .max_by_key(|&p| distance(p))?;
        self.goal = (x + (next.0 - x) * 20, y + (next.1 - y) * 20);
        Some(next)
    }
}

impl Game {
    /// IsoGridSquare.getSquareZombiesType uses the first matching ground zone.
    pub(in crate::game) fn university_at(&self, x: i32, y: i32) -> bool {
        self.zombie_zone_at(x, y) == Some(Tag::University)
    }

    pub(in crate::game) fn rich_at(&self, x: i32, y: i32) -> bool {
        self.zombie_zone_at(x, y) == Some(Tag::Rich)
    }

    pub(in crate::game) fn station_brand_at(&self, x: i32, y: i32) -> Option<&'static str> {
        match self.zombie_zone_at(x, y)? {
            Tag::Gas2Go => Some("Gas2Go"),
            Tag::Fossoil => Some("Fossoil"),
            _ => None,
        }
    }

    fn zombie_zone_at(&self, x: i32, y: i32) -> Option<Tag> {
        self.animals
            .vermin
            .iter()
            .find(|zone| {
                matches!(
                    zone.tag,
                    Tag::Rich | Tag::Poor | Tag::University | Tag::Gas2Go | Tag::Fossoil | Tag::OtherZombie
                ) && zone.contains(x, y)
            })
            .map(|zone| zone.tag)
    }

    fn rat_escape(&self, id: i16, at: At, now: u64) -> Option<(i32, i32)> {
        use nec_proto::zombie::PlayerPosition;
        if self.animal_in_smoke(at) {
            return None;
        }
        let direction = self.animals.records[&id].direction as f32 * std::f32::consts::FRAC_PI_4;
        let (dx, dy) = (-direction.sin(), -direction.cos());
        let mut threats = Vec::new();
        // IsoAnimal.updateLOS visits the surrounding characters without
        // a wall sight test. Collision is handled by the escape path.
        for (&actor, &(x, y, z)) in &self.positions {
            if self.dead.contains(&actor)
                || self.player_invisible(actor)
                || self.delayed_exits.contains_key(&actor)
            {
                continue;
            }
            let (rx, ry) = (x - at.0 as f32 - 0.5, y - at.1 as f32 - 0.5);
            let d = rx.hypot(ry);
            let dz = z.floor() as i32 - at.2;
            if d >= 10. || (z - at.2 as f32).abs() > 1. {
                continue;
            }
            let moving = self
                .animals
                .player_motion_ms
                .get(&actor)
                .is_some_and(|&last| now.saturating_sub(last) < 1000)
                && self.seated_position(actor).is_none()
                && !self.player_seating.contains_key(&actor);
            let flags = if moving {
                self.latest_player_motion
                    .get(&actor)
                    .and_then(|p| PlayerPosition::movement_flags(p).ok())
                    .unwrap_or_default()
            } else {
                0
            };
            if d >= 3. && flags & PlayerPosition::DEFERRED_MOVEMENT == 0 {
                continue;
            }
            let levels = ["Tracking", "Sneak", "Lightfoot", "Nimble"].map(|skill| {
                self.bodies.get(&actor).map_or(0, |body| {
                    super::super::medical::crafting::craft_skill_level(&body.condition, skill)
                })
            });
            let seed = self.zombie_seed
                ^ (id as u64).rotate_left(41)
                ^ (actor as u64).rotate_left(21)
                ^ now;
            if spotted(
                d,
                (dx * rx + dy * ry) / d.max(0.001),
                dz,
                flags,
                levels,
                Rng::new(seed).below(8333),
            ) {
                threats.push((d, x, y));
            }
        }
        for (z, floor) in self.zombies.living() {
            if (i32::from(floor) - at.2).abs() > 1 {
                continue;
            }
            let d = (at.0 as f32 + 0.5 - z.x).hypot(at.1 as f32 + 0.5 - z.y);
            if d < 10. {
                threats.push((d, z.x, z.y));
            }
        }
        threats
            .into_iter()
            .min_by(|a, b| a.0.total_cmp(&b.0))
            .map(|(_, x, y)| escape(at, x, y))
    }

    pub(super) fn tick_animal_flights(&mut self, now: u64) {
        if now < self.animals.next_flight_check {
            return;
        }
        self.animals.next_flight_check = now.saturating_add(100);
        let advance = now >= self.animals.next_flight_step;
        if advance {
            self.animals.next_flight_step = now.saturating_add(450);
        }
        let ids = self
            .animals
            .records
            .iter()
            .filter_map(|(&id, r)| {
                ((rat(&r.kind) || self.animals.flights.contains_key(&id))
                    && r.health > 0.
                    && r.tied.is_none()
                    && matches!(r.place, super::Place::Ground)
                    && self.animals.known.values().any(|known| known.contains(&id)))
                .then_some(id)
            })
            .collect::<Vec<_>>();
        let mut flights = std::mem::take(&mut self.animals.flights);
        for id in ids {
            let at = self.animals.records[&id].at();
            let Some(mut flight) = flights
                .remove(&id)
                .or_else(|| self.rat_escape(id, at, now).map(Flight::new))
            else {
                continue;
            };
            let ready = match &mut flight.hit_escape {
                Some((_, due)) if now >= *due => {
                    *due = now.saturating_add(200);
                    true
                }
                Some(_) => false,
                None => advance,
            };
            if !ready {
                self.animals.flights.insert(id, flight);
                continue;
            }
            // IsoAnimal.tryThump also runs while fleeing an attacker, even
            // below the usual stress threshold. Only test the next facing edge.
            if flight.hit_escape.is_some() {
                let facing = flight.path.last().copied().unwrap_or_else(|| flight.direct_step(at));
                if self.animal_topology_obstacle(at, facing).is_some()
                    && self.thump_animal_obstacle(id, facing, now)
                {
                    self.animals.flights.insert(id, flight);
                    continue;
                }
            }
            let next = {
                let mut passable = self.animal_step_checker();
                flight.step(at, |from, to| {
                    passable(from, to) && (from != at || self.vermin_free(to))
                })
            }
            .map(|to| {
                let dir = if to.0 > at.0 {
                    6
                } else if to.0 < at.0 {
                    2
                } else if to.1 > at.1 {
                    4
                } else {
                    0
                };
                (to, dir)
            });
            let Some((to, dir)) = next else {
                if std::mem::take(&mut self.animals.idle.entry(id).or_default().moved) {
                    self.publish_animal(id, true);
                }
                continue;
            };
            let mut record = self.animals.records[&id].clone();
            record.position = [to.0 as f32 + 0.5, to.1 as f32 + 0.5, to.2 as f32];
            record.direction = dir;
            if self.commit_animal(id, record, &[], vec![]).is_ok() {
                let moving = (to.0, to.1) != flight.goal && flight.hit_escape.is_none_or(|(p, _)| {
                    (to.0 - p.0).pow(2) + (to.1 - p.1).pow(2) < 400
                });
                if moving {
                    self.animals.flights.insert(id, flight);
                }
                let idle = self.animals.idle.entry(id).or_default();
                idle.destination = None;
                idle.moved = moving;
                self.publish_animal(id, !moving);
            }
        }
    }

    pub(in crate::game) fn place_house_rat(
        &mut self,
        at: At,
        white: bool,
        female: bool,
        seed: u64,
        dead: bool,
        wander_now: bool,
        progress: nec_persist::StoreWrite,
    ) -> Result<(), &'static str> {
        let kind = if female { "ratfemale" } else { "rat" };
        let breed = if white { "white" } else { "grey" };
        self.place_story_animal(at, kind, breed, seed, dead, None, None, progress)?;
        if wander_now && !dead {
            self.animals.idle.insert(self.animals.next, super::idle::Idle::ready_to_wander(self.world_age));
        }
        Ok(())
    }

    pub(in crate::game) fn road_young_type(&self, kind: &str) -> Option<&str> {
        let adult = self.animals.species.get(kind)?;
        // The trailer's second rabbit slot is male but inherits the doe's babyType.
        adult.young.as_deref().or_else(|| {
            self.animals.species.get(adult.mate.as_ref()?)?.young.as_deref()
        })
    }

    pub(in crate::game) fn road_egg_type(&self, kind: &str) -> Option<&str> {
        Some(&self.animals.species.get(kind)?.eggs.as_ref()?.item)
    }

    pub(in crate::game) fn place_story_animal(
        &mut self,
        at: At,
        kind: &str,
        breed: &str,
        seed: u64,
        dead: bool,
        trailer: Option<i32>,
        tied: Option<(i32, i32)>,
        progress: nec_persist::StoreWrite,
    ) -> Result<(), &'static str> {
        let species = self.animals.species.get(kind).ok_or("missing story species")?;
        let mut rng = Rng::new(seed);
        let (id, mut record) = if species.trapping.is_some() {
            let (id, record, _, _) = self.random_animal(at, kind, breed, &mut rng)?;
            (id, record)
        } else {
            let id = self.animals.next.checked_add(1).ok_or("animal IDs exhausted")?;
            let mut record = self.newborn_animal(id, kind.to_owned(), at, self.world_age);
            record.breed = Some(breed.to_owned());
            self.stage_poultry_founder_genome(&mut record);
            let span = species.size_days.and_then(|base| {
                super::maturity::adjusted_days(base, super::maturity::age_value(&record))
            }).unwrap_or_default();
            let days = species.min_age_for_baby.unwrap_or_default()
                + rng.below((span - 5).max(1) as u32) as i32;
            record.born = self.world_age - f64::from(days) * 24.;
            record.egg_day = Some(i64::from(days));
            (id, record)
        };
        record.tied = tied;
        record.story_stake = tied.is_some();
        debug_assert_eq!(i32::from(id), record.id);
        self.finish_story_animal(record, dead, trailer, &mut rng, progress)
    }

    pub(in crate::game) fn finish_story_animal(
        &mut self,
        mut record: super::Record,
        mut dead: bool,
        trailer: Option<i32>,
        rng: &mut Rng,
        progress: nec_persist::StoreWrite,
    ) -> Result<(), &'static str> {
        let id = record.id as i16;
        let species = self.animals.species.get(&record.kind).ok_or("missing story species")?;
        if let Some(durable) = trailer {
            record.health = 0.5 + rng.below(5000) as f32 / 10000.;
            record.stress = 0.3 + rng.below(4000) as f32 / 10000.;
            let (open, capacity) = self.story_trailer_door(durable).ok_or("missing road trailer")?;
            let escaped = open && (rng.below(100) <= 30 || {
                let used: f32 = self.animals.records.values()
                    .filter(|r| matches!(r.place, super::Place::Trailer(id) if id == durable))
                    .filter_map(|r| self.animals.species.get(&r.kind).map(|s| r.trailer_size(s)))
                    .sum();
                used + record.trailer_size(species) > capacity
            });
            if escaped {
                dead |= rng.below(10) == 0;
            } else {
                record.place = super::Place::Trailer(durable);
            }
        }
        if dead {
            let counter = nec_persist::StoreWrite::put(
                nec_persist::Key::Meta(super::STATE.to_owned()),
                self.animals.next.max(id).to_be_bytes().to_vec(),
            );
            self.commit_animal_body(
                id,
                record,
                -1,
                Some(super::DeathFeedback::Story),
                vec![progress, counter],
            )?;
            self.animals.next = self.animals.next.max(id);
        } else {
            self.commit_animal(id, record, &[], vec![progress])?;
        }
        self.animals.next_relevance = 0;
        Ok(())
    }

    pub(in crate::game) fn vermin_free(&self, at: At) -> bool {
        let Some(map) = self.map.as_ref() else {
            return false;
        };
        let Some(sq) = self.site(at) else {
            return false;
        };
        let tiles = map.tiles();
        let on =
            |x: f32, y: f32, z: f32| (x.floor() as i32, y.floor() as i32, z.floor() as i32) == at;
        sq.sprites.iter().any(|&s| tiles.is_floor(s))
            && !sq.sprites.iter().any(|&s| tiles.blocks_foot_traffic(s))
            && self.animal_topology_allows_standing(at)
            && !self.vehicle_intersects_square(at)
            && !self.positions.values().any(|&(x, y, z)| on(x, y, z))
            && !self.sensor_animal_positions().any(|[x, y, z]| on(x, y, z))
            && !self
                .zombies
                .living()
                .any(|(z, floor)| on(z.x, z.y, f32::from(floor)))
    }

    fn vermin_neighborhood(&self, at: At) -> (bool, bool, bool) {
        let mut zombie = None;
        let mut loot = None;
        let mut trailer = false;
        for zone in &self.animals.vermin {
            if !zone.contains(at.0, at.1) {
                continue;
            }
            match zone.tag {
                Tag::Trailer => trailer = true,
                tag @ (Tag::RichLoot | Tag::OtherLoot) => {
                    loot.get_or_insert(tag);
                }
                tag => {
                    zombie.get_or_insert(tag);
                }
            }
        }
        (
            trailer || zombie == Some(Tag::Poor),
            zombie == Some(Tag::Rich) || loot == Some(Tag::RichLoot),
            zombie == Some(Tag::University),
        )
    }

    fn vermin_lab(&self, at: At, university: bool) -> bool {
        self.map.as_ref().is_some_and(|map| {
            map.building_id_at(at.0, at.1, at.2).is_some_and(|id| {
                university
                    || map.building_rooms(id).iter().any(|(_, room)| {
                        matches!(
                            room.name.as_str(),
                            "laboratory" | "classroom" | "secondaryclassroom"
                        )
                    })
            })
        })
    }

    pub(in crate::game) fn corpse_vermin(&mut self, at: At, rng: &mut Rng) {
        let index = self.sandbox.current_rat_index(self.world_age);
        if index == 0 || self.vehicle_intersects_square(at) || self.water_tile(at) {
            return;
        }
        let (poor, rich, university) = self.vermin_neighborhood(at);
        let (chance, max) = odds(index, poor, rich);
        if rng.below(chance) >= index {
            return;
        }
        let count = 1 + rng.below(max - 1);
        let lab = self.vermin_lab(at, university);
        let breed = if lab && rng.below(3) != 0 {
            "white"
        } else {
            "grey"
        };
        for i in 0..count {
            let dest = if i == 0 { at } else { adjacent(at, rng) };
            if i != 0 && !self.vermin_free(dest) {
                continue;
            }
            let kind = if rng.below(2) == 0 {
                "rat"
            } else {
                "ratfemale"
            };
            let result =
                self.random_animal(dest, kind, breed, rng)
                    .and_then(|(id, record, _, _)| {
                        self.commit_animal(id, record, &[], vec![])?;
                        self.animals.next_relevance = 0;
                        if i != 0
                            && rng.below(3) != 0
                            && self.animal_topology_obstacle(dest, at).is_none()
                            && self.zombie_sight_checker(dest)(at)
                        {
                            self.animals.idle.entry(id).or_default().destination =
                                Some((at.0, at.1));
                        }
                        Ok(())
                    });
            if let Err(error) = result {
                eprintln!("corpse vermin: {error}");
                return;
            }
        }
        for _ in 0..rng.below(max) {
            let dest = adjacent(at, rng);
            if self.vermin_free(dest) {
                self.rat_dung(dest, rng);
            }
        }
    }

    fn rat_dung(&mut self, at: At, rng: &mut Rng) {
        // ItemPickerJava.getLootType groups nonperishable food with
        // canned food, even though Dung_Rat's display category is Junk.
        if !self
            .sandbox
            .story_loot_allowed("Base.Dung_Rat", self.canned_food_modifier)
        {
            return;
        }
        let Some(registry) = self.inventory.catalog().lookup("Base.Dung_Rat") else {
            return;
        };
        let floor = ContainerId::Floor {
            x: at.0,
            y: at.1,
            z: at.2 as i8,
            squares: Vec::new(),
        };
        let Some(base) = self.inventory.ground_objects(at.0, at.1, at.2) else {
            return;
        };
        let Ok(items) = self.inventory.items_in(&floor) else {
            return;
        };
        let index = base + items.len();
        let id = self.inventory.allocate_container_id();
        let Some(item) = self.inventory.build_item(registry, id) else {
            return;
        };
        let edit = ItemEdit {
            container: floor,
            remove: None,
            insert: Some(item.clone()),
        };
        if self.inventory.apply_item_edits(&[edit], vec![]).is_ok() {
            let offset = (
                0.2 + rng.below(600) as f32 / 1000.,
                0.2 + rng.below(600) as f32 / 1000.,
                0.,
            );
            let body =
                super::super::ground_add_packet(self.inventory.world_hours(), at.0, at.1, at.2, index as i32, offset, item);
            self.announce_m8_square(at, PacketType::AddItemToMap, body);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn spotting_distinguishes_motion_facing_skills_and_floors() {
        use nec_proto::zombie::PlayerPosition as Motion;
        let walk = Motion::DEFERRED_MOVEMENT;
        let sneak = walk | Motion::SNEAKING;
        assert!(spotted(2.99, -1., 1, 0, [10; 4], 8332));
        assert!(!spotted(2., 1., 2, walk, [0; 4], 0));
        assert!(!spotted(3., 1., 0, 0, [0; 4], 0));
        assert!(!spotted(10., 1., 0, walk, [0; 4], 0));
        assert!(spotted(9., -1., 0, walk, [0; 4], 6000));
        assert!(spotted(9., -1., 0, sneak, [0; 4], 666));
        assert!(!spotted(9., -1., 0, sneak, [0; 4], 667));
        assert!(!spotted(9., -1., 0, sneak, [1; 4], 666));
        assert!(!spotted(9., -1., -1, sneak, [0; 4], 666));
        assert!(spotted(9., 1., 0, sneak, [0; 4], 8332));
    }

    #[test]
    fn surviving_ground_hit_releases_tie_and_routes_away_from_player() {
        let mut game = super::super::tests::with_hen();
        game.positions.insert(1, (9.5, 10.5, 0.));
        game.animals.leads.insert(1, 1);
        let hen = game.animals.records.get_mut(&1).unwrap();
        hen.tied = Some((11, 10));
        hen.story_stake = true;
        game.damage_animal(1, 1, 0.);
        assert!(!game.animals.flights.contains_key(&1));
        assert!(game.animals.leads.contains_key(&1));
        game.damage_animal(1, 1, 0.1);
        assert_eq!(game.animals.flights[&1].goal, (30, 10));
        assert!(!game.animals.leads.contains_key(&1));
        let saved = game.inventory.store().meta(&format!("{}1", super::super::PREFIX)).unwrap();
        let hen: super::super::Record = serde_json::from_slice(&saved).unwrap();
        assert_eq!(hen.tied, None);
        assert!(!hen.story_stake);
        game.positions.insert(1, (11.5, 11.5, 0.));
        game.damage_animal(1, 1, 0.1);
        assert_eq!(game.animals.flights[&1].goal, (-5, -5));
    }

    #[test]
    fn hit_escape_continues_along_an_impassable_fence() {
        let start = (0, 0, 0);
        let mut flight = Flight::from_hit(start, (20, 0));
        let mut at = start;
        for _ in 0..12 {
            at = flight.step(at, |_, to| to.0 < 4).unwrap();
            assert!(at.0 < 4);
        }
        assert_eq!(at.0, 3);
        assert_eq!(at.1.abs(), 9);
        let mut blocked = Flight::from_hit(start, (20, 0));
        assert_eq!(blocked.step(start, |_, _| false), None);
    }

    #[test]
    fn flight_replans_when_a_detour_closes() {
        let mut flight = Flight::new((6, 0));
        let mut at = (1, 0, 0);
        let open = |_: At, p: At| p.0 != 2 || p.1.abs() > 1;
        at = flight.step(at, open).unwrap();
        let closed = *flight.path.last().unwrap();
        for _ in 0..16 {
            at = flight.step(at, |a, b| open(a, b) && b != closed).unwrap();
            assert_ne!(at, closed);
            if at == (6, 0, 0) {
                return;
            }
        }
        panic!("detour never completed");
    }

    #[test]
    fn flight_routes_around_the_authored_fence() {
        let media = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
        let mut game = crate::game::tests::game();
        game.set_world(std::sync::Arc::new(
            nec_game::WorldMap::open(&media, "Muldraugh, KY").unwrap(),
        ));
        let mut open = game.animal_step_checker();
        for y in 9468..=9473 {
            let a = (10651, y, 0);
            let b = (10652, y, 0);
            assert_eq!(open(a, b), y == 9468, "east at {y}");
            assert_eq!(open(b, a), y == 9468, "west at {y}");
        }
        let mut flight = Flight::new((10678, 9470));
        let mut at = (10648, 9470, 0);
        for _ in 0..20 {
            at = flight.step(at, &mut open).unwrap();
            if at.0 == 10652 {
                assert!(at.1 <= 9468);
            }
            if at.0 >= 10654 {
                return;
            }
        }
        panic!("stalled at {at:?}");
    }

    #[test]
    fn stock_rat_odds_scale_by_neighborhood_before_group_cap() {
        assert_eq!(odds(1, false, false), (400, 1));
        assert_eq!(odds(19, true, false), (200, 2));
        assert_eq!(odds(50, true, false), (200, 7));
        assert_eq!(odds(50, false, true), (800, 5));
        assert_eq!(odds(50, true, true), (400, 7));
        let zone=Zone::parse(r#"{ name = "", type = "TrailerPark", z = 0, geometry = "polygon", points = { 0, 0, 0, 10, 10, 0 } }"#).unwrap();
        assert!(zone.contains(1, 2));
        assert!(!zone.contains(8, 8));
        let zone=Zone::parse(r#"{ name = "Rich", type = "LootZone", x = 25, y = 30, z = 0, width = 8, height = 12 }"#).unwrap();
        assert_eq!(zone.tag, Tag::RichLoot);
        assert!(zone.contains(25, 30));
        assert!(!zone.contains(33, 30));
    }

    #[test]
    fn indoor_rat_wanders_without_a_threat() {
        let media = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
        let mut game = crate::game::tests::game();
        game.set_world(std::sync::Arc::new(
            nec_game::WorldMap::open(&media, "Muldraugh, KY").unwrap(),
        ));
        game.load_animals(Some(&media), "", super::super::AnimalRules::default())
            .unwrap();
        game.positions.clear();
        let at = (7446, 8318, 0);
        let next = (7447, 8318, 0);
        assert!(game.site(next).unwrap().room.is_some());
        assert!(game.vermin_free(next) && game.animal_step_checker()(at, next));
        let (id, record, _, _) = game.random_animal(at, "rat", "grey", &mut Rng::new(72)).unwrap();
        game.commit_animal(id, record, &[], vec![]).unwrap();
        game.animals.known.entry(1).or_default().insert(id);
        game.animals.next_relevance = 1000;
        game.animals.idle.entry(id).or_default().destination = Some((next.0, next.1));
        game.world_age += 0.03;
        game.tick_animals(500);
        assert_eq!(game.animals.records[&id].at(), next);
    }

    #[test]
    fn wild_rats_flee_nearby_living_players_only_while_observed() {
        let media = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
        let mut game = crate::game::tests::game();
        game.set_world(std::sync::Arc::new(
            nec_game::WorldMap::open(&media, "Muldraugh, KY").unwrap(),
        ));
        game.load_animals(Some(&media), "", super::super::AnimalRules::default())
            .unwrap();
        let at = (10636, 9468, 0);
        let (id, record, species, _) = game
            .random_animal(at, "rat", "grey", &mut Rng::new(72))
            .unwrap();
        let view = record.view(id, &species, super::super::Location::Ground, 0., false);
        assert!(view.wild);
        assert!(view.migration.is_empty());
        game.commit_animal(id, record, &[], vec![]).unwrap();
        game.positions.clear();
        game.positions.insert(1, (10635.5, 9468.5, 0.));
        game.tick_animal_flights(0);
        assert_eq!(game.animals.records[&id].at(), at);
        game.animals.known.entry(1).or_default().insert(id);
        game.dead.insert(1);
        game.tick_animal_flights(200);
        assert_eq!(game.animals.records[&id].at(), at);
        game.dead.remove(&1);
        game.tick_animal_flights(500);
        assert_eq!(game.animals.flights[&id].goal, (10666, 9468));
        assert_eq!(game.animals.records[&id].at(), (10637, 9468, 0));
    }

    #[test]
    fn rat_breeds_use_installed_genes_and_survive_reload() {
        use super::super::AnimalRules;
        let media = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
        let mut game = crate::game::tests::game();
        game.load_animals(Some(&media), "Muldraugh, KY", AnimalRules::default())
            .unwrap();
        assert!(game.animals.vermin.iter().any(|z| z.tag == Tag::Trailer));
        let mut rng = Rng::new(71);
        for kind in ["rat", "ratfemale"] {
            for breed in ["grey", "white"] {
                let (id, record, _, _) = game
                    .random_animal((10636, 9468, 0), kind, breed, &mut rng)
                    .unwrap();
                assert!(!record.genome.is_empty());
                assert!(record.born < game.world_age);
                game.commit_animal(id, record, &[], vec![]).unwrap();
            }
        }
        let mut restored = Game::new(game.inventory);
        restored
            .load_animals(Some(&media), "Muldraugh, KY", AnimalRules::default())
            .unwrap();
        assert_eq!(restored.animals.records.len(), 4);
        for (id, record) in restored.animals.records {
            assert_eq!(
                record.trapped.unwrap().breed,
                if id % 2 == 1 { "grey" } else { "white" }
            );
            assert_eq!(record.origin, (10636, 9468, 0));
        }
    }
}
