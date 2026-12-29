//! Authored ZoneStory rectangles. Roll once and wait for the full selected
//! area before publishing a scene, independent of vehicle spawn settings.
use super::{
    outdoor::{Outdoor, Resident},
    Game,
};
use nec_game::loot::Rng;
use std::{
    collections::{HashMap, HashSet},
    io,
    path::Path,
    sync::Arc,
};
mod roster;
pub(super) use roster::Kind;
use roster::{Rule, RULES};
use Kind::*;
mod camps;
mod contents;
mod pools;
#[cfg(test)]
mod tests;
type At = (i32, i32, i32);
#[derive(Default)]
pub(super) struct Index {
    // RandomizedWorldBase keeps the first vehicle carrier flag on the
    // registered story instance, which is recreated on a world load.
    pub(super) ambulance_key_given: bool,
    chunks: HashMap<(i32, i32), Vec<Arc<Site>>>,
    done: HashSet<String>,
    pending: HashMap<String, Pending>,
}
struct Pending {
    first_chunk: Option<(i32, i32)>,
    rule: Rule,
    origin: At,
    rng: Rng,
}
#[derive(Debug)]
struct Site {
    key: String,
    name: String,
    x: i32,
    y: i32,
    w: i32,
    h: i32,
}
impl Site {
    fn parse(map: &str, line: &str) -> Option<Self> {
        if !line.contains("type = \"ZoneStory\"") {
            return None;
        }
        let name = line
            .split_once("name = \"")?
            .1
            .split('"')
            .next()?
            .to_owned();
        let num = |key: &str| {
            line.split_once(key)?
                .1
                .split([',', '}'])
                .next()?
                .trim()
                .parse::<i32>()
                .ok()
        };
        let (x, y, w, h) = (
            num(" x = ")?,
            num(" y = ")?,
            num("width = ")?,
            num("height = ")?,
        );
        if w <= 0 || h <= 0 || num(" z = ")? != 0 {
            return None;
        }
        Some(Self {
            key: format!("story:zone:{map}:{name}:{x}:{y}:{w}:{h}"),
            name,
            x,
            y,
            w,
            h,
        })
    }
    fn eligible(&self, r: &Rule, day: u32) -> bool {
        r.names.contains(&self.name.as_str())
            && self.w >= r.size[0]
            && self.h >= r.size[1]
            && day >= r.day
    }
    fn choose(&self, option: u8, day: u32, rng: &mut Rng) -> Option<Rule> {
        if option == 1 {
            return None;
        }
        let rules = RULES.into_iter().filter(|r| self.eligible(r, day));
        if let Some(r) = rules.clone().rfind(|r| r.always) {
            return Some(r);
        }
        if rng.below(100) >= [6, 0, 2, 6, 12, 20, 40, 100][option.min(7) as usize] {
            return None;
        }
        let mut n = rng.below(rules.clone().map(|r| r.weight).sum());
        for r in rules {
            if n < r.weight {
                return Some(r);
            }
            n -= r.weight;
        }
        None
    }
}
impl Game {
    pub(crate) fn load_story_zones(&mut self, media: &Path, maps: &str) -> io::Result<()> {
        let mut index = Index::default();
        for map in maps.split(';').map(str::trim) {
            let src =
                match std::fs::read_to_string(media.join("maps").join(map).join("objects.lua")) {
                    Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
                    other => other?,
                };
            for site in src
                .lines()
                .filter_map(|line| Site::parse(map, line))
                .map(Arc::new)
            {
                for x in site.x.div_euclid(8)..=(site.x + site.w - 1).div_euclid(8) {
                    for y in site.y.div_euclid(8)..=(site.y + site.h - 1).div_euclid(8) {
                        index.chunks.entry((x, y)).or_default().push(site.clone());
                    }
                }
            }
        }
        self.story_zones = index;
        Ok(())
    }
    // A repeat packet request for the same loaded chunk isn't a fresh
    // IsoChunk.AddZombieZoneStory call. Re-arm it only on server unload.
    pub(super) fn release_story_chunks(&mut self) {
        for pending in self.story_zones.pending.values_mut() {
            if let Some((x, y)) = pending.first_chunk {
                if !self
                    .loaded_server_cells
                    .contains(&(x.div_euclid(8), y.div_euclid(8)))
                {
                    pending.first_chunk = None;
                }
            }
        }
    }

    pub(crate) fn prepare_story_zones(&mut self, wx: i32, wy: i32) -> io::Result<()> {
        let Some(sites) = self.story_zones.chunks.get(&(wx, wy)).cloned() else {
            return Ok(());
        };
        for site in sites {
            if self.story_zones.done.contains(&site.key) {
                continue;
            }
            if self.resume_outdoor(&site.key).map_err(io::Error::other)?
                || self.spawn_zone(&site, (wx, wy))?
            {
                self.story_zones.pending.remove(&site.key);
                self.story_zones.done.insert(site.key.clone());
            }
        }
        Ok(())
    }
    pub(super) fn debug_zone(
        &mut self, (x, y, z): At, kind: Kind, key: String, rng: Rng,
    ) -> io::Result<()> {
        let rule = *RULES.iter().find(|r| r.kind == kind)
            .ok_or_else(|| io::Error::other("missing registered zone story"))?;
        let [w, h] = rule.size;
        let site = Site {
            key,
            name: "debugstoryzone".into(),
            x: x - w / 2,
            y: y - h / 2,
            w: w + 2,
            h: h + 2,
        };
        let mut scene = Plan {
            site: &site,
            rule,
            origin: (x, y, z),
            out: Outdoor::default(),
            car: None,
            shelters: 0,
            rng,
        };
        scene.populate(self).map_err(io::Error::other)?;
        self.publish_zone_scene(scene, &site.key, kind)
    }

    fn spawn_zone(&mut self, site: &Site, chunk: (i32, i32)) -> io::Result<bool> {
        // Stock checks the previous selection before rolling a new one.
        // A one-chunk zone cannot publish on the initial visit.
        let (rule, (x, y, _), rng) = if let Some(saved) = self.story_zones.pending.get(&site.key) {
            if saved.first_chunk == Some(chunk) {
                return Ok(false);
            }
            (saved.rule, saved.origin, saved.rng.clone())
        } else {
            let mut rng = Rng::new(site.key.bytes().fold(self.zombie_seed, |acc, b| {
                acc.wrapping_mul(31).wrapping_add(b.into())
            }));
            let day = (self.world_age / 24.) as u32
                + 30 * u32::from(self.sandbox.time_since_apocalypse.saturating_sub(1));
            let Some(rule) = site.choose(self.sandbox.zone_story_chance, day, &mut rng) else {
                Outdoor::default()
                    .publish(self, &site.key, vec![])
                    .map_err(io::Error::other)?;
                return Ok(true);
            };
            let [a, b] = rule.size.map(|v| v / 2);
            let x = site.x + rng.below((site.w - a + 1) as u32) as i32;
            let y = site.y + rng.below((site.h - b + 1) as u32) as i32;
            // Stock loads the server cell before sending its chunks. If another
            // intersecting chunk is already resident, handle its callback now.
            // Waiting for a second network request loses floor edits on the
            // first chunk when its packet is already being assembled.
            let multi = [site.x, site.x + site.w - 1].into_iter().any(|sx| {
                [site.y, site.y + site.h - 1].into_iter().any(|sy| {
                    (sx.div_euclid(8), sy.div_euclid(8)) != chunk && self.server_cell_loaded(sx, sy)
                })
            });
            self.story_zones.pending.insert(
                site.key.clone(),
                Pending {
                    first_chunk: (!multi).then_some(chunk),
                    rule,
                    origin: (x, y, 0),
                    rng: rng.clone(),
                },
            );
            if !multi {
                return Ok(false);
            }
            (rule, (x, y, 0), rng)
        };
        let [a, b] = rule.size.map(|v| v / 2);
        for sx in [x - a - 2, x + a + 2] {
            for sy in [y - b - 2, y + b + 2] {
                if !self.server_cell_loaded(sx, sy) {
                    return Ok(false);
                }
            }
        }
        let map = self
            .map
            .clone()
            .ok_or_else(|| io::Error::other("no zone terrain"))?;
        map.with_square_reads(|| {
            for i in site.x..site.x + site.w {
                for j in site.y..site.y + site.h {
                    if !self.objects_on_site((i, j, 0)).is_empty()
                        || map.square(i, j, 0).is_some_and(|s| {
                            s.sprites.iter().any(|&v| map.tiles().is_water_tile(v))
                        })
                    {
                        Outdoor::default()
                            .publish(self, &site.key, vec![])
                            .map_err(io::Error::other)?;
                        return Ok(true);
                    }
                }
            }
            let mut scene = Plan {
                site,
                rule,
                origin: (x, y, 0),
                out: Outdoor::default(),
                car: None,
                shelters: 0,
                rng,
            };
            scene.populate(self).map_err(io::Error::other)?;
            self.publish_zone_scene(scene, &site.key, rule.kind)?;
            Ok(true)
        })
    }
}
pub(super) struct Plan<'a> {
    site: &'a Site,
    rule: Rule,
    origin: At,
    pub(super) out: Outdoor,
    pub(super) car: Option<(&'static str, i32, i32)>,
    shelters: u32,
    pub(super) rng: Rng,
}
impl Plan<'_> {
    fn n(&mut self, min: u32, end: u32) -> u32 {
        min + self.rng.below(end - min)
    }
    fn one(&mut self, n: u32) -> bool {
        self.rng.below(n) == 0
    }
    fn pick<T: Copy>(&mut self, pool: &[T]) -> T {
        pool[self.rng.below(pool.len() as u32) as usize]
    }
    fn square(&mut self, game: &Game) -> Option<At> {
        self.draw_square(game, false)
    }
    fn draw_square(&mut self, game: &Game, require_extra: bool) -> Option<At> {
        self.draw_outside_vehicle(game, require_extra, |_| false)
    }
    fn draw_outside_vehicle(
        &mut self,
        game: &Game,
        require_extra: bool,
        blocked: impl Fn(At) -> bool,
    ) -> Option<At> {
        let (x, y, _) = self.origin;
        let [a, b] = self.rule.size.map(|v| v / 2);
        let unoccupied = (require_extra && self.rule.kind == RockerParty) || matches!(
            self.rule.kind,
            AttachedAnimal | EscapedAnimal | EscapedHerd | OrphanedFawn
        );
        let extra = require_extra
            || unoccupied
            || matches!(
                self.rule.kind,
                FrankHemingway
                    | KirstyKormick
                    | JackieJaye
                    | SirTwiggy
                    | Duke
                    | CharcoalBurner
                    | HogWild
                    | FishingTrip
                    | BeachParty
                    | BBQParty
                    | MurderScene
                    | BuryingCamp
                    | ForestCampEaten
                    | ForestCamp
                    | HunterCamp
                    | TrapperCamp
                    | VanCamp
                    | WasteDump
                    | SurvivalistCamp
                    | HillbillyHoedown
                    | NastyMattress
                    | RockerParty
                    | SadCamp
                    | BurntWreck
            );
        let mut rejected = HashSet::new();
        for _ in 0..1000 {
            let (i, j) = if matches!(self.rule.kind, MusicFest | MusicFestStage) {
                (
                    self.site.x + self.rng.below(self.site.w as u32) as i32,
                    self.site.y + self.rng.below(self.site.h as u32) as i32,
                )
            } else {
                (
                    x - a + self.rng.below((2 * a).max(1) as u32) as i32,
                    y - b + self.rng.below((2 * b).max(1) as u32) as i32,
                )
            };
            if !rejected.insert((i, j)) {
                continue;
            }
            let at = (i, j, self.origin.2);
            if !blocked(at) && self.free_square(game, at, extra, unoccupied) {
                return Some(at);
            }
        }
        None
    }

    fn free_square(&self, game: &Game, at: At, extra: bool, unoccupied: bool) -> bool {
        let Some(world) = game.map.as_ref() else {
            return false;
        };
        let (i, j, _) = at;
        if extra
            && (!game.object_rows(at).is_empty()
                || self.out.tiles.iter().chain(&self.out.car_props).any(|(pos, _)| *pos == at)
                // IsoGridSquare adds a floor item to both worldObjects and
                // objects. Later extra-free draws see earlier scene drops.
                || self.out.edits.iter().any(|e| matches!(e.container,
                    nec_proto::inventory::ContainerId::Floor{x,y,z,..} if (x,y,z as i32)==at))
                || !game.inventory.floor_items_at(at).is_empty())
        {
            return false;
        }
        if unoccupied
            && (game.positions.values().any(|&(px, py, pz)| {
                (px.floor() as i32, py.floor() as i32, pz.floor() as i32) == at
            }) || self.out.packets.iter().any(|p| {
                (p.x.floor() as i32, p.y.floor() as i32, i32::from(p.z.unwrap_or(0))) == at
            }) || game.sensor_animal_positions().any(|[px, py, pz]| {
                (px.floor() as i32, py.floor() as i32, pz.floor() as i32) == at
            }) || game
                .zombies
                .living()
                .any(|(z, floor)| (z.x.floor() as i32, z.y.floor() as i32, i32::from(floor)) == at)
                || self
                    .out
                    .residents
                    .iter()
                    .any(|r| matches!(r, Resident::Animal{at:pos,..} if *pos==at)))
        {
            return false;
        }
        world.square(i, j, at.2).is_some_and(|mut s| {
            let tiles = world.tiles();
            if self.out.clearing.is_some() || self.out.clean_squares.contains(&at) {
                s.sprites
                    .retain(|&id| !self.out.clears_sprite(tiles, at, id));
            }
            tiles.is_walkable_floor(&s.sprites)
                && (!extra || s.sprites.len() < 2)
                && !s.sprites.iter().any(|&id| tiles.is_solid_trans(id))
        }) && !game.vehicle_intersects_square(at)
    }
    fn actor(
        &mut self,
        game: &mut Game,
        name: &str,
        female: u32,
    ) -> Result<Option<i16>, &'static str> {
        if game.sandbox.zombies.stock_options().0 == 6 {
            return Ok(None);
        }
        let Some(pos) = self.square(game) else {
            return Ok(None);
        };
        self.out
            .actor(game, pos, name, female, &mut self.rng)
            .map(Some)
    }
    fn crowd(
        &mut self,
        game: &mut Game,
        name: &str,
        female: u32,
        min: u32,
        end: u32,
    ) -> Result<(), &'static str> {
        for _ in 0..self.n(min, end) {
            self.actor(game, name, female)?;
        }
        Ok(())
    }
    fn scatter(&mut self, game: &mut Game, names: &[&str], min: u32, end: u32) {
        for _ in 0..self.n(min, end) {
            if let Some((x, y, _)) = self.square(game) {
                let name = self.pick(names);
                let pos = [
                    x as f32 + self.n(2, 9) as f32 / 10.,
                    y as f32 + self.n(2, 9) as f32 / 10.,
                ];
                self.out.item(game, pos, name);
            }
        }
    }
    // RandomizedWorldBase.addTileObject cleans its destination before adding
    // the next piece. Direct placements (for example the radio) do not.
    fn replace_tile(&mut self, game: &Game, at: At, name: &str) {
        if self.rule.kind == NastyMattress {
            self.out.stamp_dirt(game, at);
        }
        self.out.clean_squares.insert(at);
        self.out.tiles.retain(|(pos, _)| *pos != at);
        self.out.prop(game, at, name);
    }

    fn tile(&mut self, game: &Game, name: &str) {
        if let Some(sq) = self.square(game) {
            self.out.prop(game, sq, name)
        }
    }
}
