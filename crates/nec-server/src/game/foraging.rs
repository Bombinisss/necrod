use super::{ground_add_packet, Game, Target};
use nec_game::foraging::biomes::{BiomeZone, BiomeZones};
use nec_game::foraging::definitions::{Conditions, Definitions, ZoneDefinition};
use nec_game::inventory::Reject;
use nec_game::loot::Rng;
use nec_persist::{Key, Store, StoreWrite};
use nec_proto::foraging::{encode_pool, Icon, ItemFound, Spot, ZoneRequest};
use nec_proto::inventory::{encode_add_items, ContainerId};
use nec_proto::table::{Command, Value};
use nec_proto::timed_action::{self, Argument, TimedRequest};
use nec_proto::PacketType;
use nec_world::{ChunkSquare, ObjectClass, WorldMap};
use std::collections::{HashMap, HashSet};
use std::io;
use std::path::Path;

const REQUEST_GAP_MS: u64 = 250;
const RELEVANCE_MS: u64 = 2_000;
const POOL_GRACE_MS: u64 = 60_000;
const ZONE_MARGIN: i32 = 25;
const AFFINITY_RADIUS: i32 = 8;
const CHUNK_SIDE: i32 = 8;
const PICKUP_RANGE: f32 = 30.0;
const SCAVENGING: &str = "PlantScavenging";
pub(super) const PICKUP_DURATION: i64 = 50 * timed_action::DURATION_UNIT_MS;

#[derive(Clone, Debug, PartialEq)]
pub(super) struct Pickup {
    icon_id: String,
    destination: ContainerId,
}

type Positions = HashMap<i16, (f32, f32, f32)>;

pub(super) struct Foraging {
    biomes: BiomeZones,
    definitions: Definitions,
    nature: f64,
    other: f64,
    rng: Rng,
    affinities: HashMap<i32, Vec<String>>,
    players: HashMap<i16, PlayerPools>,
    next_relevance: u64,
}

impl Foraging {
    // IsoMetaChunk.getZoneAt prefers the last matching preferred zone.
    pub(super) fn ground_zone(&mut self, x: i32, y: i32) -> io::Result<Option<&BiomeZone>> {
        let mut last = None;
        let mut preferred = None;
        for zone in self.biomes.at(x, y)? {
            last = Some(zone);
            if matches!(zone.name.as_ref(), "DeepForest" | "Farm" | "FarmLand" | "Forest"
                | "Vegitation" | "Nav" | "TownZone" | "TrailerPark") {
                preferred = Some(zone);
            }
        }
        Ok(preferred.or(last))
    }

    pub(super) fn animal_path_allowed(&mut self, x: i32, y: i32) -> io::Result<bool> {
        self.biomes.animal_path_allowed(x, y)
    }

    pub(super) fn biome_names_at(&mut self, x: i32, y: i32) -> io::Result<Vec<String>> {
        Ok(self.biomes.at(x, y)?.map(|zone| zone.name.to_string()).collect())
    }
}

#[derive(Default)]
struct PlayerPools {
    last_request: Option<u64>,
    last_find: Option<(f32, f32)>,
    pools: HashMap<String, Pool>,
}

struct Pool {
    zone: BiomeZone,
    outside_since: Option<u64>,
    icons: Vec<Icon>,
    spotted: HashSet<String>,
    affinity_squares: HashSet<(i32, i32)>,
    affinity_chunks: HashSet<(i32, i32)>,
}

#[derive(Clone, Copy, Default)]
struct ZoneCount {
    left: u32,
    total: u32,
    last_refill: f64,
}

impl ZoneCount {
    fn load(store: &dyn Store, key: &str) -> io::Result<Option<Self>> {
        store
            .try_meta(key)?
            .map(|value| {
                Self::read(&value).ok_or_else(|| {
                    io::Error::new(
                        io::ErrorKind::InvalidData,
                        format!("invalid forage count {key}"),
                    )
                })
            })
            .transpose()
    }

    fn read(value: &[u8]) -> Option<Self> {
        let left = u32::from_be_bytes(value.get(..4)?.try_into().ok()?);
        let total = u32::from_be_bytes(value.get(4..8)?.try_into().ok()?);
        let last_refill = f64::from_be_bytes(value.get(8..)?.try_into().ok()?);
        (left <= total && last_refill.is_finite()).then_some(Self {
            left,
            total,
            last_refill,
        })
    }

    fn encode(self) -> [u8; 16] {
        let mut bytes = [0; 16];
        bytes[..4].copy_from_slice(&self.left.to_be_bytes());
        bytes[4..8].copy_from_slice(&self.total.to_be_bytes());
        bytes[8..].copy_from_slice(&self.last_refill.to_be_bytes());
        bytes
    }

    fn refresh(
        &mut self,
        zone: &BiomeZone,
        def: &ZoneDefinition,
        age: f64,
        abundance: f64,
        rng: &mut Rng,
    ) {
        if self.left >= self.total {
            let density = if def.density_min == def.density_max {
                def.density_min
            } else {
                let maximum = def.density_max * abundance;
                let fraction = (rng.next_u64() >> 11) as f64 / (1_u64 << 53) as f64;
                def.density_min + (maximum - def.density_min) * fraction
            };
            let mut count = (zone.area() * density / 2_000.0).floor() as u32;
            if count == 0 && rng.below(100) <= 10 {
                count = 1 + rng.below(3);
            }
            *self = Self {
                left: count,
                total: count,
                last_refill: age,
            };
        } else {
            let days = ((age - self.last_refill) / 24.0).floor();
            let refill = (f64::from(self.total) * days * def.refill_percent / 100.0).floor() as u32;
            if refill > 0 {
                self.left = self.total.min(self.left.saturating_add(refill));
                self.last_refill = age;
            }
        }
    }
}

fn zone_id(zone: &BiomeZone) -> String {
    format!(
        "{}:{}:{}:{}:{}",
        zone.name, zone.x, zone.y, zone.width, zone.height
    )
}

fn count_key(zone: &BiomeZone) -> String {
    format!("foraging:count:{}", zone_id(zone))
}

fn forage_zone(
    biomes: &mut BiomeZones,
    definitions: &Definitions,
    x: i32,
    y: i32,
) -> io::Result<Option<BiomeZone>> {
    Ok(biomes
        .at(x, y)?
        .filter(|zone| definitions.zones.contains_key(zone.name.as_ref()))
        .last()
        .cloned())
}

impl PlayerPools {
    fn find(&self, id: &str) -> Option<(&str, &Pool, &Icon)> {
        self.pools.iter().find_map(|(zone, pool)| {
            pool.icons
                .iter()
                .find(|icon| icon.id == id)
                .map(|icon| (zone.as_str(), pool, icon))
        })
    }
}

fn factor(overrides: &str, key: &str, values: &[f64], default: usize) -> f64 {
    let index = overrides
        .lines()
        .find_map(|line| {
            let (name, value) = line.trim().split_once('=')?;
            (name.trim() == key).then(|| {
                value
                    .trim()
                    .trim_end_matches(',')
                    .trim()
                    .parse::<usize>()
                    .ok()
            })?
        })
        .and_then(|index| index.checked_sub(1))
        .unwrap_or(default - 1);
    values.get(index).copied().unwrap_or(values[default - 1])
}

fn percent(rng: &mut Rng, chance: f64) -> bool {
    f64::from(rng.below(10_000)) < chance * 100.0
}

fn new_icon(
    rng: &mut Rng,
    at: (i32, i32, i32),
    full_type: &str,
    category: &str,
    count: u32,
) -> Icon {
    Icon {
        id: format!("{:016x}{:016x}", rng.next_u64(), rng.next_u64()),
        x: at.0,
        y: at.1,
        z: at.2,
        full_type: full_type.to_owned(),
        category: category.to_owned(),
        count,
    }
}

fn square_sprites(square: &ChunkSquare) -> impl Iterator<Item = i32> + '_ {
    square
        .sprites
        .iter()
        .copied()
        .enumerate()
        .flat_map(|(index, sprite)| {
            let floor = square
                .floor_overlays
                .as_ref()
                .filter(|(parent, _)| *parent == index);
            let attached = square
                .object_attachments
                .iter()
                .find(|(parent, _)| *parent == index);
            std::iter::once(sprite)
                .chain(
                    floor
                        .into_iter()
                        .flat_map(|(_, sprites)| sprites.iter().copied()),
                )
                .chain(
                    attached
                        .into_iter()
                        .flat_map(|(_, sprites)| sprites.iter().copied()),
                )
        })
}

fn scan_affinities(
    pool: &mut Pool,
    world: &WorldMap,
    definitions: &Definitions,
    affinities: &HashMap<i32, Vec<String>>,
    at: (i32, i32, i32),
    weather: Conditions,
    focus: &str,
    rng: &mut Rng,
) {
    if affinities.is_empty() {
        return;
    }
    let occupied: HashSet<_> = pool.icons.iter().map(|icon| (icon.x, icon.y)).collect();
    let mut chunks = HashMap::new();
    let xs = at.0.saturating_sub(AFFINITY_RADIUS)..=at.0.saturating_add(AFFINITY_RADIUS);
    let ys = at.1.saturating_sub(AFFINITY_RADIUS)..=at.1.saturating_add(AFFINITY_RADIUS);
    for x in xs {
        for y in ys.clone() {
            let xy = (x, y);
            if pool.affinity_squares.contains(&xy) || !pool.zone.contains(x, y) {
                continue;
            }
            let chunk_xy = (x.div_euclid(CHUNK_SIDE), y.div_euclid(CHUNK_SIDE));
            let blocked = pool.affinity_chunks.contains(&chunk_xy) || occupied.contains(&xy);
            let chunk = chunks
                .entry(chunk_xy)
                .or_insert_with(|| world.chunk(chunk_xy.0, chunk_xy.1));
            let square = chunk.as_ref().and_then(|chunk| {
                chunk.squares.iter().find(|square| {
                    i32::from(square.x) == x.rem_euclid(CHUNK_SIDE)
                        && i32::from(square.y) == y.rem_euclid(CHUNK_SIDE)
                        && square.z == at.2
                })
            });
            let Some(square) = square else { continue };
            pool.affinity_squares.insert(xy);
            if blocked
                || square.sprites.iter().any(|&sprite| {
                    matches!(world.tiles().class_of(sprite), Some(ObjectClass::Tree(_)))
                })
            {
                continue;
            }
            let roll = square_sprites(square).find_map(|sprite| {
                let categories = affinities.get(&sprite)?;
                let focused = categories.iter().any(|category| category == focus)
                    && percent(
                        rng,
                        (definitions.categories[focus].affinity_move_chance * 2.0).max(75.0),
                    );
                let category = if focused {
                    focus
                } else {
                    categories[rng.below(categories.len() as u32) as usize].as_str()
                };
                let def = &definitions.categories[category];
                percent(rng, def.affinity_create_chance)
                    .then(|| definitions.roll(&pool.zone.name, weather, Some(category), rng))
                    .flatten()
            });
            if let Some((full_type, category, _, count)) = roll {
                pool.icons
                    .push(new_icon(rng, (x, y, at.2), full_type, category, count));
                pool.affinity_chunks.insert(chunk_xy);
            }
        }
    }
}

impl Foraging {
    fn request(
        &mut self,
        store: &mut dyn Store,
        player: i16,
        position: (f32, f32, f32),
        clock: (u64, f64),
        weather: Conditions,
        focus: (&str, u8),
        world: Option<&WorldMap>,
    ) -> io::Result<Option<Vec<u8>>> {
        let (now, age) = clock;
        let player_pools = self.players.entry(player).or_default();
        if player_pools
            .last_request
            .is_some_and(|last| now.saturating_sub(last) < REQUEST_GAP_MS)
        {
            return Ok(None);
        }
        player_pools.last_request = Some(now);
        let (x, y, _) = position;
        let zone = forage_zone(
            &mut self.biomes,
            &self.definitions,
            x.floor() as i32,
            y.floor() as i32,
        )?;
        let Some(zone) = zone else { return Ok(None) };
        let definition = &self.definitions.zones[zone.name.as_ref()];
        let id = zone_id(&zone);
        let key = count_key(&zone);
        let mut count = ZoneCount::load(store, &key)?.unwrap_or_default();
        let previous_count = count.encode();
        let abundance = match definition.abundance_setting.as_str() {
            "OtherLoot" => self.other,
            _ => self.nature,
        };
        count.refresh(&zone, definition, age, abundance, &mut self.rng);
        if count.encode() != previous_count {
            store.set_meta(&key, &count.encode())?;
        }
        let pool = player_pools.pools.entry(id.clone()).or_insert_with(|| {
            let target = count.left.min(2_000);
            let mut icons = Vec::with_capacity(target as usize);
            for _ in 0..target * 4 + 8 {
                if icons.len() == target as usize {
                    break;
                }
                let Some(mut roll) =
                    self.definitions
                        .roll(&zone.name, weather, None, &mut self.rng)
                else {
                    continue;
                };
                let (focus, level) = focus;
                if focus != roll.1 {
                    if let Some(def) = self.definitions.categories.get(focus) {
                        let chance = def.focus_chance_min
                            + (def.focus_chance_max - def.focus_chance_min).abs()
                                / f64::from(10_u8.saturating_sub(level).max(1));
                        if level >= def.focus_level && percent(&mut self.rng, chance) {
                            if let Some(picked) = self.definitions.roll(
                                &zone.name,
                                weather,
                                Some(focus),
                                &mut self.rng,
                            ) {
                                roll = picked;
                            }
                        }
                    }
                }
                let Some((x, y)) = zone.random_tile(&mut self.rng) else {
                    continue;
                };
                icons.push(new_icon(&mut self.rng, (x, y, 0), roll.0, roll.1, roll.3));
            }
            Pool {
                zone,
                outside_since: None,
                icons,
                spotted: HashSet::new(),
                affinity_squares: HashSet::new(),
                affinity_chunks: HashSet::new(),
            }
        });
        if let Some(world) = world {
            scan_affinities(
                pool,
                world,
                &self.definitions,
                &self.affinities,
                (
                    x.floor() as i32,
                    y.floor() as i32,
                    position.2.floor() as i32,
                ),
                weather,
                focus.0,
                &mut self.rng,
            );
        }
        pool.outside_since = None;
        Ok(Some(encode_pool(player, &id, &pool.icons)))
    }

    fn cleanup(&mut self, now: u64, positions: &Positions) {
        if now < self.next_relevance {
            return;
        }
        self.next_relevance = now + RELEVANCE_MS;
        for (&player, state) in &mut self.players {
            let Some(&(x, y, _)) = positions.get(&player) else {
                continue;
            };
            state.pools.retain(|_, pool| {
                if pool.zone.near(x, y, ZONE_MARGIN) {
                    pool.outside_since = None;
                    return true;
                }
                let left = *pool.outside_since.get_or_insert(now);
                now.saturating_sub(left) < POOL_GRACE_MS
            });
        }
    }
}

impl Game {
    pub(crate) fn on_forage_item_found(&mut self, player: i16, payload: &[u8]) {
        let Ok(found) = ItemFound::decode(payload) else {
            return;
        };
        if self.slots.get(&player) != Some(&found.slot)
            || self.dead.contains(&player)
            || !found.distance.is_finite()
            || found.distance < 0.0
        {
            return;
        }
        let Some(&(x, y, z)) = self.positions.get(&player) else {
            return;
        };
        let Some(pools) = self.foraging.as_ref().and_then(|f| f.players.get(&player)) else {
            return;
        };
        // A type alone is not proof of a discovery. Bind it to the nearest
        // owned icon within forageSystem.visionRadiusCap, including spotted
        // icons so a retry cannot silently select another of the same type.
        let Some(icon) = pools
            .pools
            .values()
            .flat_map(|pool| &pool.icons)
            .filter(|icon| icon.full_type == found.full_type && icon.z == z.floor() as i32)
            .filter_map(|icon| {
                let range = (x - (icon.x as f32 + 0.5)).hypot(y - (icon.y as f32 + 0.5));
                (range <= 15.0).then_some((range, &icon.id))
            })
            .min_by(|a, b| a.0.total_cmp(&b.0).then_with(|| a.1.cmp(b.1)))
            .map(|(_, id)| id.clone())
        else {
            return;
        };
        self.credit_forage_find(player, icon, Some(found.distance.min(20.0)));
    }

    pub(crate) fn on_forage_spot(&mut self, player: i16, payload: &[u8]) {
        let Ok(spot) = Spot::decode(payload) else {
            return;
        };
        if self.slots.get(&player) != Some(&spot.slot) || self.dead.contains(&player) {
            return;
        }
        self.credit_forage_find(player, spot.icon_id, None);
    }

    fn credit_forage_find(&mut self, player: i16, icon_id: String, reported: Option<f32>) {
        let Some(&(x, y, _)) = self.positions.get(&player) else {
            return;
        };
        let Some(foraging) = self.foraging.as_ref() else {
            return;
        };
        let Some(pools) = foraging.players.get(&player) else {
            return;
        };
        let Some((zone, pool, icon)) = pools.find(&icon_id) else {
            return;
        };
        if pool.spotted.contains(&icon_id) {
            return;
        }
        let Some(def) = foraging.definitions.items.get(&icon.full_type) else {
            return;
        };
        let Some(mut body) = self.bodies.get(&player).cloned() else {
            return;
        };
        let level = super::medical::crafting::craft_skill_level(&body.condition, SCAVENGING);
        let distance = reported.unwrap_or_else(|| {
            pools
                .last_find
                .map_or(1.0, |(ox, oy)| (x - ox).hypot(y - oy).clamp(1.0, 20.0))
        });
        let xp =
            (distance * 4.0 * (1.0 - (f32::from(level) - f32::from(def.skill)) * 0.05)).max(1.0);
        let zone = zone.to_owned();
        self.award_xp(player, &mut body.condition, SCAVENGING, xp);
        let Some(write) = self.profile_write(player, &body) else {
            return;
        };
        if let Err(error) = self.inventory.store_mut().commit(&[write]) {
            eprintln!("foraging: could not save spotting experience: {error}");
            return;
        }
        if let Some(pools) = self
            .foraging
            .as_mut()
            .and_then(|state| state.players.get_mut(&player))
        {
            if let Some(pool) = pools.pools.get_mut(&zone) {
                pool.spotted.insert(icon_id);
            }
            if reported.is_none() {
                pools.last_find = Some((x, y));
            }
        }
        let payload = body.condition.player_xp(player);
        self.bodies.insert(player, body);
        self.push(Target::Player(player), PacketType::PlayerXp, payload);
    }

    fn forage_pickup_position(
        &self,
        player: i16,
        icon: &Icon,
    ) -> Result<(i32, i32, i32), &'static str> {
        let &(x, y, z) = self
            .positions
            .get(&player)
            .ok_or("forager position missing")?;
        if self.dead.contains(&player)
            || z.floor() as i32 != icon.z
            || (x - icon.x as f32).hypot(y - icon.y as f32) > PICKUP_RANGE
        {
            return Err("forage find is out of reach");
        }
        Ok((x.floor() as i32, y.floor() as i32, z.floor() as i32))
    }

    pub(super) fn prepare_forage_pickup(
        &self,
        player: i16,
        request: &TimedRequest,
    ) -> Result<Pickup, &'static str> {
        let args =
            timed_action::arguments(&request.arguments).map_err(|_| "invalid forage arguments")?;
        let Some(Argument::Text(icon_id)) = Argument::named(&args, "iconID") else {
            return Err("forage icon ID missing");
        };
        let (_, _, icon) = self
            .foraging
            .as_ref()
            .and_then(|state| state.players.get(&player))
            .and_then(|pools| pools.find(icon_id))
            .ok_or("forage find is no longer available")?;
        self.forage_pickup_position(player, icon)?;
        let mut destination = match Argument::named(&args, "targetContainer") {
            None | Some(Argument::Null) => ContainerId::PlayerInventory { player },
            Some(Argument::Container(container)) => container.clone(),
            _ => return Err("invalid forage destination"),
        };
        self.resolve_container_player(player, &mut destination);
        if !self.craft_container_allowed(player, &destination) {
            return Err("forage destination is inaccessible");
        }
        Ok(Pickup {
            icon_id: icon_id.clone(),
            destination,
        })
    }

    pub(super) fn finish_forage_pickup(&mut self, player: i16, job: Pickup) -> Result<(), Reject> {
        let state = self.foraging.as_ref().ok_or(Reject::NotInSource)?;
        let (pool_id, pool, icon) = state
            .players
            .get(&player)
            .and_then(|pools| pools.find(&job.icon_id))
            .ok_or(Reject::NotInSource)?;
        let at = self
            .forage_pickup_position(player, icon)
            .map_err(Reject::Unsupported)?;
        if !self.craft_container_allowed(player, &job.destination) {
            return Err(Reject::Unsupported("forage destination is inaccessible"));
        }
        let mut body = self
            .bodies
            .get(&player)
            .cloned()
            .ok_or(Reject::NotInSource)?;
        let pool_id = pool_id.to_owned();
        let origin = pool.zone.clone();
        let location = (icon.x, icon.y);
        let amount = icon.count;
        let full_type = icon.full_type.clone();
        let floor = ContainerId::Floor {
            x: at.0,
            y: at.1,
            z: at.2 as i8,
            squares: Vec::new(),
        };
        let (primary, secondary) = self.hands.get(&player).copied().unwrap_or((-1, -1));
        let worn = self.worn_garments.get(&player);
        let equipped = |id| {
            id == primary
                || id == secondary
                || worn.is_some_and(|garments| garments.iter().any(|garment| garment.item_id == id))
        };
        let organized = if nec_game::condition::has_trait(&body.condition, "organized") {
            Some(true)
        } else if nec_game::condition::has_trait(&body.condition, "disorganized") {
            Some(false)
        } else {
            None
        };
        let carry_limit = if self.player_unlimited_carry(player) {
            None
        } else {
            self.inventory
                .player_inventory_capacity(player)
                .map(|capacity| capacity as f32)
        };
        let state = self.foraging.as_mut().expect("checked above");
        let depleted_zone = forage_zone(
            &mut state.biomes,
            &state.definitions,
            location.0,
            location.1,
        )
        .map_err(|error| Reject::Storage(error.to_string()))?
        .unwrap_or(origin);
        let zone_key = count_key(&depleted_zone);
        let mut remaining = match ZoneCount::load(self.inventory.store(), &zone_key)
            .map_err(|err| Reject::Storage(err.to_string()))?
        {
            Some(count) => count,
            None => {
                let mut count = ZoneCount::default();
                let def = &state.definitions.zones[depleted_zone.name.as_ref()];
                let abundance = if def.abundance_setting == "OtherLoot" {
                    state.other
                } else {
                    state.nature
                };
                count.refresh(
                    &depleted_zone,
                    def,
                    self.world_age,
                    abundance,
                    &mut state.rng,
                );
                count
            }
        };
        remaining.left = remaining.left.saturating_sub(1);
        let definition = state
            .definitions
            .items
            .get(&full_type)
            .ok_or(Reject::Unsupported("unknown forage item"))?;
        let levels: u32 = definition
            .perks
            .iter()
            .map(|name| {
                u32::from(super::medical::crafting::craft_skill_level(
                    &body.condition,
                    name,
                ))
            })
            .sum();
        let level = levels.div_ceil((definition.perks.len() as u32).max(1));
        let trap_sizes = state
            .definitions
            .trap_sizes
            .get(&full_type)
            .map_or(&[][..], Vec::as_slice);
        let items = nec_game::foraging::spawn::collect(
            &mut self.inventory,
            definition,
            &full_type,
            amount,
            self.world_age,
            level,
            trap_sizes,
            &mut state.rng,
        )?;
        let edits = self.inventory.plan_collection(
            player,
            &job.destination,
            &floor,
            items,
            carry_limit,
            (equipped, self.health_rules.equipped_carry_multiplier),
            organized,
        )?;
        let mut floor_index = if edits.iter().any(|edit| edit.container == floor) {
            let objects = self
                .inventory
                .ground_objects(at.0, at.1, at.2)
                .ok_or(Reject::Unsupported("forager square missing"))?;
            let loose = self.inventory.items_in(&floor)?.len();
            i32::try_from(objects + loose)
                .map_err(|_| Reject::Unsupported("forager square index out of range"))?
        } else {
            0
        };
        let stats = &mut body.condition.stats;
        stats[nec_proto::health::ENDURANCE] =
            (stats[nec_proto::health::ENDURANCE] - 0.015).max(0.0);
        stats[nec_proto::health::FATIGUE] = (stats[nec_proto::health::FATIGUE] - 0.001).max(0.0);
        let profile = self
            .profile_write(player, &body)
            .ok_or(Reject::NotInSource)?;
        let writes = vec![
            profile,
            StoreWrite::put(Key::Meta(zone_key), remaining.encode().to_vec()),
        ];
        let offset = (0.0, 0.0, 0.0);
        let edits = self
            .inventory
            .commit_item_edits_with_floor_offset(&edits, writes, offset)?;
        if let Some(pool) = self
            .foraging
            .as_mut()
            .and_then(|state| state.players.get_mut(&player))
            .and_then(|pools| pools.pools.get_mut(&pool_id))
        {
            pool.icons.retain(|icon| icon.id != job.icon_id);
            pool.spotted.remove(&job.icon_id);
        }
        self.bodies.insert(player, body);
        // 42.23 forageClient uses ipairs. Send each committed item, including
        // bonus seeds and any overflow dropped on the square, exactly once.
        let mut items = Vec::new();
        for edit in edits {
            let Some(item) = edit.insert else { continue };
            items.push((
                Value::Number((items.len() + 1) as f64),
                Value::Item(item.clone()),
            ));
            if edit.container == floor {
                self.announce_m8_square(
                    at,
                    PacketType::AddItemToMap,
                    ground_add_packet(self.inventory.world_hours(), at.0, at.1, at.2, floor_index, offset, item),
                );
                floor_index += 1;
            } else {
                self.send_craft_change(
                    player,
                    &edit.container,
                    PacketType::AddInventoryItemToContainer,
                    encode_add_items(&edit.container, &[item]),
                );
            }
        }
        self.send_condition(player);
        self.sync_carry_change(player);
        let halo = Command {
            slot: 0,
            module: "forage".into(),
            verb: "showForageHalo".into(),
            args: vec![
                (
                    Value::Text("onlineID".into()),
                    Value::Number(f64::from(player)),
                ),
                (Value::Text("items".into()), Value::Table(items)),
            ],
        };
        self.push(
            Target::Player(player),
            PacketType::ClientCommand,
            halo.encode_server(),
        );
        Ok(())
    }

    pub(super) fn replace_forage_definitions(&mut self, definitions: Definitions) {
        let affinities = self.forage_affinities(&definitions);
        if let Some(state) = &mut self.foraging {
            state.affinities = affinities;
            state.definitions = definitions;
        }
    }

    fn forage_affinities(&self, definitions: &Definitions) -> HashMap<i32, Vec<String>> {
        self
            .map
            .as_ref()
            .map(|world| {
                definitions
                    .affinities
                    .iter()
                    .filter_map(|(name, categories)| {
                        Some((world.tiles().sprite_id(name)?, categories.clone()))
                    })
                    .collect()
            })
            .unwrap_or_default()
    }

    pub(crate) fn load_foraging(
        &mut self,
        media: Option<&Path>,
        maps: &str,
        sandbox: &str,
        seed: u64,
    ) -> io::Result<()> {
        let Some(media) = media else { return Ok(()) };
        let definitions = Definitions::load(media, self.inventory.catalog())?;
        if definitions.items.is_empty() {
            return Ok(());
        }
        eprintln!(
            "foraging: loaded {} items across {} zone types",
            definitions.items.len(),
            definitions.zones.len()
        );
        let affinities = self.forage_affinities(&definitions);
        self.replenishment = Default::default();
        self.foraging = Some(Foraging {
            biomes: BiomeZones::load(media, maps)?,
            definitions,
            nature: factor(sandbox, "NatureAbundance", &[0.25, 0.5, 1.0, 1.5, 2.0], 3),
            other: factor(
                sandbox,
                "OtherLoot",
                &[0.0, 0.05, 0.25, 0.5, 1.0, 1.5, 2.0],
                5,
            ),
            rng: Rng::new(seed ^ 0x666f_7261_6769_6e67),
            affinities,
            players: HashMap::new(),
            next_relevance: 0,
        });
        Ok(())
    }

    pub(crate) fn on_forage_request(&mut self, player: i16, payload: &[u8]) {
        let Ok(request) = ZoneRequest::decode(payload) else {
            return;
        };
        if self.slots.get(&player) != Some(&request.slot) || self.dead.contains(&player) {
            return;
        }
        let Some(&position) = self.positions.get(&player) else {
            return;
        };
        let weather = self.forage_weather();
        let clock = (self.now_ms(), self.world_age);
        let level = self
            .foraging
            .as_ref()
            .and_then(|foraging| foraging.definitions.categories.get(&request.focus))
            .and_then(|category| {
                self.bodies.get(&player).map(|body| {
                    super::medical::crafting::craft_skill_level(
                        &body.condition,
                        &category.focus_perk,
                    )
                })
            })
            .unwrap_or(0);
        let Some(foraging) = self.foraging.as_mut() else {
            return;
        };
        match foraging.request(
            self.inventory.store_mut(),
            player,
            position,
            clock,
            weather,
            (&request.focus, level),
            self.map.as_deref(),
        ) {
            Ok(Some(pool)) => self.push(Target::Player(player), PacketType::ForagePool, pool),
            Ok(None) => {}
            Err(error) => eprintln!("foraging: could not build zone pool: {error}"),
        }
    }

    pub(super) fn tick_foraging(&mut self, now: u64) {
        if let Some(foraging) = self.foraging.as_mut() {
            foraging.cleanup(now, &self.positions);
        }
    }

    pub(super) fn leave_foraging(&mut self, player: i16) {
        if let Some(foraging) = self.foraging.as_mut() {
            foraging.players.remove(&player);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use nec_proto::services::{put_i16, put_i32, put_utf};

    #[test]
    fn forage_item_found_credits_one_owned_icon_across_both_notifications() {
        let assets = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
        let data = nec_game::GameData::load(&assets, "Muldraugh, KY").unwrap();
        let (store, fail) = nec_game::fixtures::store_with_failure_injection(Box::new(
            nec_persist::MemoryStore::new(),
        ));
        let mut game = Game::new(data.inventory(store, 19));
        game.load_foraging(Some(&assets), &data.game_map, "", 19)
            .unwrap();
        game.prepare_character(4, "forager", 0, &[], &[], &[])
            .unwrap();
        game.slots.insert(4, 0);
        game.positions.insert(4, (10655.5, 10266.5, 0.0));
        game.on_forage_request(4, &[0; 4]);
        let state = game.foraging.as_mut().unwrap();
        let pool = state
            .players
            .get_mut(&4)
            .unwrap()
            .pools
            .values_mut()
            .next()
            .unwrap();
        let icon = pool.icons[0].clone();
        let mut other = icon.clone();
        other.id.push_str("-neighbor");
        other.x += 1;
        pool.icons = vec![other, icon.clone()];
        let at = (icon.x as f32 + 0.5, icon.y as f32 + 0.5, icon.z as f32);
        let notice = |slot, name: &str, distance: f32| {
            let mut msg = Vec::new();
            put_i16(&mut msg, slot);
            put_utf(&mut msg, name);
            msg.extend(distance.to_be_bytes());
            msg
        };
        let msg = notice(0, &icon.full_type, 3.0);
        game.outbox.clear();
        for pos in [(at.0 + 20., at.1, at.2), (at.0, at.1, at.2 + 1.)] {
            game.positions.insert(4, pos);
            game.on_forage_item_found(4, &msg);
        }
        game.positions.insert(4, at);
        for bad in [
            notice(1, &icon.full_type, 3.0),
            notice(0, "Base.Unknown", 3.0),
            notice(0, &icon.full_type, f32::NAN),
            notice(0, &icon.full_type, -1.0),
            msg[..msg.len() - 1].to_vec(),
            [msg.as_slice(), &[1]].concat(),
        ] {
            game.on_forage_item_found(4, &bad);
        }
        assert!(game.outbox.is_empty());
        fail();
        game.on_forage_item_found(4, &msg);
        assert!(game.outbox.is_empty());
        game.on_forage_item_found(4, &msg);
        let xp = game.bodies[&4].condition.other_skill_xp[SCAVENGING];
        assert!(xp > 0.0);
        assert_eq!(game.outbox.len(), 1);
        game.on_forage_item_found(4, &msg);
        let mut spot = vec![0, 0];
        put_utf(&mut spot, &icon.id);
        game.on_forage_spot(4, &spot);
        assert_eq!(game.outbox.len(), 1);
        assert_eq!(game.bodies[&4].condition.other_skill_xp[SCAVENGING], xp);
        let pools = &game.foraging.as_ref().unwrap().players[&4];
        assert_eq!(pools.last_find, None);
        assert_eq!(pools.find(&icon.id).unwrap().1.spotted.len(), 1);
    }

    #[test]
    fn forage_pickup_depletes_once_and_only_the_owner_can_collect() {
        check_pickup(false);
    }

    #[test]
    fn forage_seed_halo_matches_the_committed_inventory() {
        check_pickup(true);
    }

    fn check_pickup(crop: bool) {
        let assets = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
        let data = nec_game::GameData::load(&assets, "Muldraugh, KY").unwrap();
        let inventory = data.inventory(Box::new(nec_persist::MemoryStore::new()), 19);
        let mut game = Game::new(inventory);
        game.load_foraging(Some(&assets), &data.game_map, "", 19)
            .unwrap();
        for (actor, name) in [(1, "forager"), (2, "neighbor")] {
            game.prepare_character(actor, name, 0, &[], &[], &[])
                .unwrap();
            game.slots.insert(actor, 0);
            game.positions.insert(actor, (10655.5, 10266.5, 0.0));
        }
        let mut request = vec![0, 0];
        put_utf(&mut request, "");
        game.on_forage_request(1, &request);
        let state = game.foraging.as_mut().unwrap();
        let pool = state
            .players
            .get_mut(&1)
            .unwrap()
            .pools
            .values_mut()
            .next()
            .unwrap();
        let icon = pool
            .icons
            .iter_mut()
            .find(|icon| state.definitions.items[&icon.full_type].spawn.is_empty())
            .unwrap();
        if crop {
            icon.full_type = "Base.Carrots".into();
            icon.count = 2;
            state.rng = Rng::new(42);
        }
        let icon = icon.clone();
        let key = count_key(&pool.zone);
        let mut remaining = ZoneCount::load(game.inventory.store(), &key)
            .unwrap()
            .unwrap();
        remaining.left = 1;
        game.inventory
            .store_mut()
            .set_meta(&key, &remaining.encode())
            .unwrap();
        game.positions
            .insert(1, (icon.x as f32 + 0.5, icon.y as f32 + 0.5, 0.0));
        let mut spot = Vec::new();
        put_i16(&mut spot, 0);
        put_utf(&mut spot, &icon.id);
        game.on_forage_spot(2, &spot);
        assert!(!game.bodies[&2]
            .condition
            .other_skill_xp
            .contains_key(SCAVENGING));
        game.on_forage_spot(1, &spot);
        let xp = game.bodies[&1].condition.other_skill_xp[SCAVENGING];
        assert!(xp > 0.0);
        game.on_forage_spot(1, &spot);
        assert_eq!(game.bodies[&1].condition.other_skill_xp[SCAVENGING], xp);

        let mut arguments = Vec::new();
        put_i32(&mut arguments, 1);
        arguments.push(1);
        put_utf(&mut arguments, "iconID");
        arguments.push(1);
        put_utf(&mut arguments, &icon.id);
        let timed = TimedRequest {
            kind: "ISForageAction".into(),
            name: String::new(),
            object: None,
            equip: None,
            wear_item: None,
            lock: None,
            health: None,
            arguments,
        };
        assert!(game.prepare_forage_pickup(2, &timed).is_err());
        let job = game.prepare_forage_pickup(1, &timed).unwrap();
        let before = game.bodies[&1].condition.stats[nec_proto::health::ENDURANCE];
        game.outbox.clear();
        game.finish_forage_pickup(1, job.clone()).unwrap();
        assert!(game.finish_forage_pickup(1, job).is_err());
        assert_eq!(
            game.bodies[&1].condition.stats[nec_proto::health::ENDURANCE],
            before - 0.015
        );
        let root = ContainerId::PlayerInventory { player: 1 };
        let registry = game.inventory.catalog().lookup(&icon.full_type).unwrap();
        let mut commands = game
            .outbox
            .iter()
            .filter(|p| p.kind == PacketType::ClientCommand);
        let packet = commands.next().unwrap();
        assert_eq!(packet.target, Target::Player(1));
        assert!(commands.next().is_none());
        let mut reader = nec_proto::Reader::new(&packet.payload);
        let halo = Command::read_body(0, &mut reader).unwrap();
        reader.finish().unwrap();
        assert_eq!(halo.module, "forage");
        assert_eq!(halo.verb, "showForageHalo");
        assert_eq!(halo.integer("onlineID"), Some(1));
        let Some(Value::Table(shown)) = Value::get(&halo.args, "items") else {
            panic!()
        };
        let collected = game.inventory.items_in(&root).unwrap();
        if crop {
            let seed = game.inventory.catalog().lookup("Base.CarrotSeed").unwrap();
            let count = collected.iter().filter(|i| i.registry_id() == seed).count();
            assert!((2..=10).contains(&count), "{count} seeds");
        }
        assert_eq!(shown.len(), collected.len());
        for (index, item) in collected.into_iter().enumerate() {
            assert_eq!(
                shown[index],
                (Value::Number((index + 1) as f64), Value::Item(item))
            );
        }
        assert_eq!(
            game.inventory
                .items_in(&root)
                .unwrap()
                .iter()
                .filter(|item| item.registry_id() == registry)
                .count(),
            icon.count as usize
        );
        assert_eq!(
            ZoneCount::load(game.inventory.store(), &key)
                .unwrap()
                .unwrap()
                .left,
            0
        );
        game.on_forage_request(2, &request);
        assert!(game.foraging.as_ref().unwrap().players[&2]
            .pools
            .values()
            .next()
            .unwrap()
            .icons
            .is_empty());
    }
}
