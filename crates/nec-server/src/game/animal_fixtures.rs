//! Native IsoHutch and IsoFeedingTrough hosts and authoritative fixture contents.
use super::farming::{field, global_row};
use super::topology::{At, Form, Object};
use super::{Game, Target};
use nec_game::inventory::{ItemEdit, Reject};
use nec_persist::{Key, StoreWrite};
use nec_proto::fluid::FluidContainer;
use nec_proto::inventory::{ContainerId, SyncIsoObject};
use nec_proto::item::{ItemContainerData, ItemRecord};
use nec_proto::map_object::ObjectBody;
use nec_proto::services::{put_i16, put_i32, put_utf};
use nec_proto::table::{self, Command, Table, Value};
use nec_proto::timed_action::ObjectRef;
use nec_proto::PacketType;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::io;

pub(super) const TROUGH_SYSTEM: &str = "feedingTrough";
pub(super) const BUTCHER_HOOK_CLASS: u8 = 40;
const HUTCH_PREFIX: &str = "m8:hutch:";
const TROUGH_PREFIX: &str = "m8:trough:";
const TILE_PREFIX: &str = "location_farm_accesories_01_";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(super) enum HutchHost {
    Terrain { index: usize, sprite: i32 },
    Built(i32),
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(super) struct NestEgg {
    pub bytes: Vec<u8>,
    #[serde(default)]
    pub incubated_hour: Option<i64>,
}

impl NestEgg {
    pub(super) fn item(&self) -> Result<ItemRecord, nec_proto::DecodeError> {
        ItemRecord::from_bytes(self.bytes.clone())
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub(super) struct Hutch {
    door: bool,
    latch: bool,
    floor_clean_age: f64,
    nest_clean_age: f64,
    // Legacy saves used only cleaning timestamps. Materialize them once.
    #[serde(default)]
    pub(super) dirt: Option<[f32; 2]>,
    #[serde(default)]
    pub egg_host: Option<HutchHost>,
    #[serde(default)]
    pub eggs: [Vec<NestEgg>; 4],
}

impl Hutch {
    pub(super) fn write(&self, at: At) -> Result<StoreWrite, &'static str> {
        fixture_write(HUTCH_PREFIX, at, self)
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub(super) struct Trough {
    water: f32,
    tainted: bool,
    feed: BTreeMap<String, f32>,
}

#[derive(Default)]
pub(super) struct Fixtures {
    sprites: HashMap<i32, u8>,
    trough_offsets: HashMap<u8, i32>,
    hook_sprite: Option<i32>,
    hutches: BTreeMap<At, Hutch>,
    map_hutches: HashSet<At>,
    troughs: BTreeMap<At, (Trough, TroughSpec)>,
    sent_troughs: HashMap<i16, HashSet<At>>,
    // Per-client corrections to the global-object baseline on chunk load.
    trough_floor: HashMap<i16, HashSet<At>>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct TroughSpec {
    linked: Option<At>,
    north: bool,
    feed: i32,
    water: i32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::game) enum TroughHost {
    Terrain(i32),
    Built(i32),
}

pub(super) struct TroughVisit {
    pub at: At,
    index: usize,
    state: Trough,
    spec: TroughSpec,
    pub thirst: f32,
    pub hunger: f32,
    pub edits: Vec<ItemEdit>,
}

impl TroughVisit {
    pub fn write(&self) -> Result<StoreWrite, &'static str> {
        fixture_write(TROUGH_PREFIX, self.at, &self.state)
    }
}

fn trough_spec(tile: u8) -> Option<TroughSpec> {
    let (north, feed, water) = match tile {
        4 | 5 => (false, 50, 50),
        6 | 7 => (true, 50, 50),
        14 => (false, 25, 50),
        15 => (true, 25, 50),
        16..=19 => (true, 200, 100),
        20..=23 => (false, 200, 100),
        24..=26 => (true, 150, 150),
        27..=29 => (false, 150, 150),
        32 | 33 => (true, 100, 100),
        34 | 35 => (false, 100, 100),
        _ => return None,
    };
    Some(TroughSpec { north, feed, water, linked: None })
}

/// Stable per square, independent of client arrival and chunk request order.
fn initial_trough(seed: u64, at: At, spec: TroughSpec) -> (Trough, [(&'static str, u32); 3]) {
    let mut rng = nec_game::loot::Rng::new(
        seed ^ ((at.0 as u64) << 32) ^ ((at.1 as u64) << 8) ^ at.2 as u64 ^ 0x7472_6f75_6768,
    );
    let mut state = Trough::default();
    let mut contents = [("Base.HayTuft", 0), ("Base.GrassTuft", 0), ("Base.AnimalFeedBag", 0)];
    if rng.below(6) == 0 {
        state.water = (30 + rng.below(spec.water as u32 - 30)) as f32;
        state.tainted = true;
    } else {
        for ((_, count), (chance, minimum, range)) in
            contents.iter_mut().zip([(4, 10, 20), (4, 10, 20), (6, 3, 5)])
        {
            if rng.below(chance) == 0 {
                *count = minimum + rng.below(range);
            }
        }
    }
    (state, contents)
}

fn hutch_master(tile: u8) -> Option<u8> {
    match tile {
        41..=50 => Some(50),
        57..=66 => Some(66),
        _ => None,
    }
}

pub(super) fn trough_container_ref(id: &ContainerId) -> Option<(At, i16)> {
    let ContainerId::ObjectContainer { x, y, z, index, .. } = *id else {
        return None;
    };
    Some(((x, y, i32::from(z)), index))
}

fn fixture_key(prefix: &str, at: At) -> Key {
    Key::Meta(format!("{prefix}{}:{}:{}", at.0, at.1, at.2))
}

fn fixture_position(prefix: &str, key: &str) -> Option<At> {
    let mut coords = key.strip_prefix(prefix)?.split(':');
    Some((
        coords.next()?.parse().ok()?,
        coords.next()?.parse().ok()?,
        coords.next()?.parse().ok()?,
    ))
}

fn fixture_write<T: Serialize>(
    prefix: &str,
    at: At,
    state: &T,
) -> Result<StoreWrite, &'static str> {
    Ok(StoreWrite::put(
        fixture_key(prefix, at),
        serde_json::to_vec(state).map_err(|_| "invalid animal fixture")?,
    ))
}

impl Trough {
    fn fluid(&self, spec: TroughSpec) -> FluidContainer {
        FluidContainer::water_catcher(spec.water as f32, self.water, self.tainted, 0.55)
            .expect("installed trough capacity is positive")
    }

    fn fields(&self, spec: TroughSpec) -> Table {
        self.loaded_fields(spec, false)
    }

    fn loaded_fields(&self, spec: TroughSpec, floor: bool) -> Table {
        // IsoFeedingTrough(cell) creates a component before initWithDef.
        // Without saved fluid data its capacity remains at setCapacity's
        // minimum when SFeedingTroughGlobalObject reconciles the object.
        let (feed, water) = if spec.linked.is_some() { (0, 0) } else { (spec.feed, spec.water) };
        let water = if floor { f64::from(0.05_f32) } else { f64::from(water) };
        vec![
            field(
                "feedAmount",
                Value::Table(
                    self.feed
                        .iter()
                        .map(|(kind, amount)| field(kind, Value::Number(f64::from(*amount))))
                        .collect(),
                ),
            ),
            field("maxFeed", Value::Number(f64::from(feed))),
            field("maxWater", Value::Number(water)),
            field("linkedX", Value::Number(spec.linked.map_or(0., |p| p.0 as f64))),
            field("linkedY", Value::Number(spec.linked.map_or(0., |p| p.1 as f64))),
            field("water", Value::Number(f64::from(self.water))),
        ]
    }

    fn body(&self, spec: TroughSpec, inventory: Option<&ItemContainerData>) -> ObjectBody {
        let mut body = vec![8]; // named IsoObject
        put_utf(&mut body, "FeedingTrough");
        // Slave tiles have no storage. checkWaterFromRain removes the
        // component on a master while its container holds dry food.
        let save_fluid = spec.linked.is_none() && inventory.is_none_or(|c| c.items.is_empty());
        let mut flags = if save_fluid { 4096 } else { 0 };
        if inventory.is_some() {
            flags |= 2;
        }
        if flags != 0 {
            put_i16(&mut body, flags);
        }
        if let Some(inventory) = inventory {
            body.push(1);
            inventory.write(&mut body);
        }
        if save_fluid {
            let fluid = self.fluid(spec).encode();
            body.push(1);
            put_i32(&mut body, (2 + fluid.len()) as i32);
            put_i16(&mut body, 2);
            body.extend(fluid);
        }
        put_i32(&mut body, self.feed.len() as i32);
        for (kind, amount) in &self.feed {
            put_utf(&mut body, kind);
            body.extend(amount.to_be_bytes());
        }
        body.extend(0_f32.to_be_bytes()); // pre-entity water field
        body.push(u8::from(spec.linked.is_some()));
        if let Some((x, y, _)) = spec.linked {
            put_i32(&mut body, x);
            put_i32(&mut body, y);
        }
        body.push(u8::from(spec.north));
        ObjectBody::Custom {
            class: 37,
            special: true,
            header: if flags == 0 { 4 } else { 68 },
            body,
        }
    }
}

fn hutch_body(
    at: At,
    tile: u8,
    linked: Option<At>,
    state: &Hutch,
    dirt: [f32; 2],
    eggs: &[Vec<ItemRecord>; 4],
) -> ObjectBody {
    let mut body = Vec::new();
    let (x, y, z) = linked.unwrap_or((0, 0, 0));
    for coord in [x, y, z] {
        put_i32(&mut body, coord);
    }
    if linked.is_none() {
        put_utf(&mut body, &format!("{TILE_PREFIX}{tile}"));
        body.extend([u8::from(state.door), u8::from(state.latch)]);
        for coord in [at.0, at.1, at.2] {
            put_i32(&mut body, coord);
        }
        put_i32(&mut body, 1);
        body.push(0); // Animals in the master are loaded through AnimalUpdate.
        for value in dirt {
            body.extend(value.to_be_bytes());
        }
        body.push(4);
        for nest in eggs {
            encode_eggs(nest, &mut body);
            body.push(0); // no animal is seated on this nest
        }
    }
    ObjectBody::Custom {
        class: 38,
        special: true,
        header: 0,
        body,
    }
}

fn butcher_hook_body() -> ObjectBody {
    ObjectBody::Custom {
        class: BUTCHER_HOOK_CLASS,
        special: false,
        header: 0,
        body: Vec::new(),
    }
}

fn encode_eggs(eggs: &[ItemRecord], out: &mut Vec<u8>) {
    out.push(eggs.len() as u8);
    for item in eggs {
        put_i32(out, item.as_bytes().len() as i32);
        out.extend_from_slice(item.as_bytes());
    }
}

fn hutch_offset(tile: u8) -> (i32, i32) {
    match (tile - 41) % 16 {
        0 | 8 => (0, 1),
        1 | 4 | 6 => (-1, 0),
        2 => (-1, 1),
        _ => (0, 0),
    }
}

impl Game {
    pub(super) fn initialize_animal_fixture_sprites(&mut self) {
        if let Some(map) = &self.map {
            self.animal_fixtures.hook_sprite = map.tiles().sprite_id("crafted_04_120");
            for tile in 4..=66 {
                if hutch_master(tile).is_none() && trough_spec(tile).is_none() {
                    continue;
                }
                if let Some(sprite) = map.tiles().sprite_id(&format!("{TILE_PREFIX}{tile}")) {
                    self.animal_fixtures.sprites.insert(sprite, tile);
                    if let Some((index, count)) = map.tiles().moveable_by_id(sprite).and_then(|v| v.grid) {
                        self.animal_fixtures.trough_offsets.insert(tile, count - index);
                    }
                }
            }
        }
    }

    pub(super) fn load_animal_fixtures(&mut self) -> io::Result<()> {
        self.initialize_animal_fixture_sprites();
        for (key, bytes) in self.inventory.store().meta_entries(HUTCH_PREFIX)? {
            if let Some(at) = fixture_position(HUTCH_PREFIX, &key) {
                let hutch: Hutch = serde_json::from_slice(&bytes)?;
                let mut reserved = ItemContainerData::new("nest", 40);
                for egg in hutch.eggs.iter().flatten() {
                    reserved.items.push(egg.item().map_err(io::Error::other)?);
                }
                self.inventory.reserve_item_ids(&reserved);
                self.animal_fixtures.hutches.insert(at, hutch);
            }
        }
        for (key, bytes) in self.inventory.store().meta_entries(TROUGH_PREFIX)? {
            if let Some(at) = fixture_position(TROUGH_PREFIX, &key) {
                if let Some((_, spec)) = self.trough_host(at) {
                    self.animal_fixtures
                        .troughs
                        .insert(at, (serde_json::from_slice(&bytes)?, spec));
                }
            }
        }
        Ok(())
    }

    fn terrain_fixture<T>(&self, at: At, select: impl Fn(u8) -> Option<T>) -> Option<(usize, T)> {
        let site = self.site(at)?;
        let sprites = &self.animal_fixtures.sprites;
        site.sprites.iter().enumerate().find_map(|(index, sprite)| {
            if self.fires.burnt_sprite(at, index).is_some() {
                return None;
            }
            let data = select(*sprites.get(sprite)?)?;
            Some((index, data))
        })
    }

    pub(super) fn hutch_root(&self, at: At, sprite: i32) -> Option<At> {
        let tile = *self.animal_fixtures.sprites.get(&sprite)?;
        let master = hutch_master(tile)?;
        if matches!(tile, 48 | 50 | 64 | 66) {
            return Some(at);
        }
        let (dx, dy) = hutch_offset(tile);
        let root = (at.0 + dx, at.1 + dy, at.2);
        (self.hutch_host(root)?.1 == master).then_some(root)
    }

    pub(super) fn hutch_roots_at(&self, at: At) -> Vec<At> {
        let mut roots = Vec::new();
        if let Some(site) = self.site(at) {
            for (i, &sprite) in site.sprites.iter().enumerate() {
                if self.fires.burnt_sprite(at, i).is_none() {
                    roots.extend(self.hutch_root(at, sprite));
                }
            }
        }
        for row in self.objects_on_site(at) {
            if matches!(row.form, Form::Fixture { class: 38, .. }) {
                roots.extend(self.hutch_root(at, row.sprite));
            }
        }
        roots
    }

    pub(super) fn retire_hutch(&mut self, at: At) {
        self.animal_fixtures.hutches.remove(&at);
        self.animal_fixtures.map_hutches.remove(&at);
    }

    pub(super) fn hutch_removal(at: At) -> StoreWrite {
        StoreWrite::delete(fixture_key(HUTCH_PREFIX, at))
    }

    pub(super) fn hutch_host(&self, at: At) -> Option<(usize, u8)> {
        self.terrain_fixture(at, |tile| {
            matches!(tile, 48 | 50 | 64 | 66).then_some(hutch_master(tile).unwrap_or(0))
        })
        .or_else(|| {
            let base = self.site(at)?.sprites.len();
            self.objects_on_site(at)
                .iter()
                .enumerate()
                .find_map(|(offset, row)| {
                    let tile = self.animal_fixtures.sprites.get(&row.sprite).copied()?;
                    (matches!(row.form, Form::Fixture { class: 38, .. }) && matches!(tile, 50 | 66))
                        .then_some((base + offset, hutch_master(tile)?))
                })
        })
    }

    pub(super) fn hutch_identity(&self, at: At) -> Option<HutchHost> {
        let (index, _) = self.hutch_host(at)?;
        let site = self.site(at)?;
        if let Some(&sprite) = site.sprites.get(index) {
            Some(HutchHost::Terrain { index, sprite })
        } else {
            let local = index.checked_sub(site.sprites.len())?;
            Some(HutchHost::Built(self.objects_on_site(at).get(local)?.id))
        }
    }

    // IsoFeedingTrough links every non-final grid cell to the last cell.
    fn trough_spec_at(&self, at: At, tile: u8) -> Option<TroughSpec> {
        let mut spec = trough_spec(tile)?;
        let offset = self.animal_fixtures.trough_offsets.get(&tile).copied()
            .unwrap_or_else(|| i32::from(matches!(tile, 5 | 6)));
        let (dx, dy) = if spec.north { (offset, 0) } else { (0, offset) };
        if (dx, dy) != (0, 0) {
            spec.linked = Some((at.0 + dx, at.1 + dy, at.2));
        }
        Some(spec)
    }

    fn trough_host(&self, at: At) -> Option<(usize, TroughSpec)> {
        self.terrain_fixture(at, |tile| self.trough_spec_at(at, tile)).or_else(|| {
            let base = self.site(at)?.sprites.len();
            self.objects_on_site(at)
                .iter()
                .enumerate()
                .find_map(|(offset, row)| {
                    let tile = self.animal_fixtures.sprites.get(&row.sprite).copied()?;
                    matches!(row.form, Form::Fixture { class: 37, .. })
                        .then_some((base + offset, self.trough_spec_at(at, tile)?))
                })
        })
    }

    pub(super) fn butcher_hook_host(&self, at: At) -> Option<usize> {
        let site = self.site(at)?;
        let sprite = self.animal_fixtures.hook_sprite?;
        site.sprites
            .iter()
            .position(|id| *id == sprite)
            .or_else(|| {
                let rows = self.objects_on_site(at);
                rows.iter()
                    .position(|row| {
                        matches!(
                            row.form,
                            Form::Fixture {
                                class: BUTCHER_HOOK_CLASS,
                                ..
                            }
                        )
                    })
                    .map(|local| site.sprites.len() + local)
            })
    }

    pub(super) fn animal_terrain_body(
        &mut self,
        at: At,
        index: usize,
        sprite: i32,
    ) -> Option<ObjectBody> {
        if self.animal_fixtures.hook_sprite == Some(sprite) {
            return Some(butcher_hook_body());
        }
        let tile = self.animal_fixtures.sprites.get(&sprite).copied()?;
        if let Some(spec) = self.trough_spec_at(at, tile) {
            return Some(self.trough_body(at, index, spec));
        }
        let master = hutch_master(tile)?;
        if matches!(tile, 48 | 50 | 64 | 66) {
            return Some(self.hutch_body(at, master));
        }
        let (dx, dy) = hutch_offset(tile);
        let linked = (at.0 + dx, at.1 + dy, at.2);
        (self.hutch_host(linked).map(|(_, tile)| tile) == Some(master)).then(|| {
            hutch_body(
                at,
                tile,
                Some(linked),
                &Hutch::default(),
                [0.0; 2],
                &std::array::from_fn(|_| Vec::new()),
            )
        })
    }

    pub(super) fn animal_dynamic_body(
        &mut self,
        at: At,
        index: usize,
        row: &Object,
    ) -> Option<ObjectBody> {
        let Form::Fixture { class, .. } = row.form else {
            return None;
        };
        let tile = self.animal_fixtures.sprites.get(&row.sprite).copied()?;
        match class {
            37 => Some(self.trough_body(at, index, self.trough_spec_at(at, tile)?)),
            38 if matches!(tile, 48 | 50 | 64 | 66) => {
                Some(self.hutch_body(at, hutch_master(tile)?))
            }
            _ => None,
        }
    }

    fn trough_body(&mut self, at: At, index: usize, spec: TroughSpec) -> ObjectBody {
        let state = self
            .animal_fixtures
            .troughs
            .get(&at)
            .map(|(state, _)| state.clone())
            .unwrap_or_default();
        let container = (spec.linked.is_none() && state.water <= 0.0).then(|| {
            self.dynamic_object(at, index as i32)
                .map(|(_, row)| row.id)
                .and_then(|id| self.inventory.built_contents(id))
                .or_else(|| {
                    self.inventory
                        .object_containers(at.0, at.1, at.2, index as i16)
                        .ok()
                        .and_then(|mut rows| rows.pop())
                })
                .unwrap_or_else(|| ItemContainerData::new("trough", spec.feed))
        });
        state.body(spec, container.as_ref())
    }

    fn hutch_state(&self, at: At) -> Hutch {
        self.animal_fixtures
            .hutches
            .get(&at)
            .cloned()
            .unwrap_or(Hutch {
                door: true,
                floor_clean_age: self.world_age,
                nest_clean_age: self.world_age,
                ..Hutch::default()
            })
    }

    pub(super) fn hutch_egg_state(
        &self,
        at: At,
        expected: HutchHost,
    ) -> Result<Hutch, &'static str> {
        if self.hutch_identity(at) != Some(expected) {
            return Err("hutch was replaced");
        }
        let mut state = self.hutch_state(at);
        if state.egg_host.is_some_and(|host| host != expected)
            && state.eggs.iter().any(|nest| !nest.is_empty())
        {
            return Err("stored eggs belong to a different hutch");
        }
        state.egg_host = Some(expected);
        Ok(state)
    }

    pub(super) fn hutch_eggs(&self, at: At) -> [Vec<ItemRecord>; 4] {
        let state =
            self.animal_fixtures.hutches.get(&at).filter(|state| {
                state.egg_host.is_some() && state.egg_host == self.hutch_identity(at)
            });
        std::array::from_fn(|nest| {
            state
                .into_iter()
                .flat_map(|state| &state.eggs[nest])
                .filter_map(|egg| egg.item().ok())
                .collect()
        })
    }

    pub(super) fn publish_hutch_state(&mut self, at: At, state: Hutch) {
        self.animal_fixtures.hutches.insert(at, state);
        self.publish_hutch(at);
    }

    pub(super) fn hutch_holds_eggs(&self, at: At, durable: i32) -> bool {
        self.animal_fixtures.hutches.get(&at).is_some_and(|state| {
            state.egg_host == Some(HutchHost::Built(durable))
                && state.eggs.iter().any(|nest| !nest.is_empty())
        })
    }

    // Index authored masters as their chunks stream. Built hutches already
    // have saved state. Recheck the host on use in case it was dismantled.
    pub(crate) fn index_map_hutches(&mut self, wx: i32, wy: i32, terrain: &nec_world::Chunk) {
        let fixtures = &mut self.animal_fixtures;
        for tile in &terrain.squares {
            if tile.sprites.iter().any(|id| matches!(fixtures.sprites.get(id), Some(48 | 50 | 64 | 66))) {
                fixtures.map_hutches.insert((wx * 8 + i32::from(tile.x), wy * 8 + i32::from(tile.y), tile.z));
            }
        }
    }

    pub(super) fn hutch_sites(&self) -> impl Iterator<Item = At> + '_ {
        self.animal_fixtures.map_hutches.iter().chain(self.animal_fixtures.hutches.keys()).copied()
    }

    pub(super) fn stocked_hutch_sites(&self) -> Vec<At> {
        self.animal_fixtures
            .hutches
            .iter()
            .filter(|(_, state)| state.eggs.iter().any(|nest| !nest.is_empty()))
            .map(|(&at, _)| at)
            .collect()
    }

    pub(super) fn hutch_can_accept(&self, at: At, kind: &str) -> bool {
        let state = self.hutch_state(at);
        (state.door || state.latch) && self.hutch_supports_species(at, kind)
    }

    pub(super) fn hutch_supports_species(&self, at: At, kind: &str) -> bool {
        self.hutch_host(at).is_some_and(|(_, tile)| match tile {
            50 => matches!(kind, "hen" | "cockerel" | "chick"),
            66 => matches!(kind, "turkeyhen" | "gobblers" | "turkeypoult"),
            _ => false,
        })
    }

    pub(super) fn advance_hutch_dirt(&mut self, at: At, add: [u32; 2]) {
        if add == [0, 0] && self.animal_fixtures.hutches.get(&at).is_some_and(|s| s.dirt.is_some()) {
            return;
        }
        let Some(state) = self.staged_hutch_dirt(at, add) else { return };
        let Ok(write) = state.write(at) else { return };
        if self.inventory.apply_item_edits(&[], vec![write]).is_ok() {
            self.publish_hutch_state(at, state);
        }
    }

    pub(super) fn staged_hutch_dirt(&self, at: At, add: [u32; 2]) -> Option<Hutch> {
        self.hutch_host(at)?;
        let mut state = self.hutch_state(at);
        let mut dirt = self.hutch_dirt(at, &state);
        for (value, delta) in dirt.iter_mut().zip(add) {
            *value = (*value + delta as f32).min(100.0);
        }
        if state.dirt == Some(dirt) {
            return None;
        }
        state.dirt = Some(dirt);
        Some(state)
    }

    pub(super) fn hutch_door_open(&self, at: At) -> bool {
        self.hutch_host(at).is_some() && self.hutch_state(at).door
    }

    pub(super) fn hutch_nest_dirt(&self, at: At) -> f32 {
        self.hutch_dirt(at, &self.hutch_state(at))[1]
    }

    pub(super) fn editor_hutch_dirt(&mut self, actor: i16, command: &Command) -> Option<()> {
        let index = match command.verb.as_str() {
            "dirt" => 0,
            "nestBoxDirt" => 1,
            _ => return None,
        };
        let at = (command.integer("x")?, command.integer("y")?, command.integer("z")?);
        let &Value::Number(value) = Value::get(&command.args, "dirt")? else { return None };
        if command.args.len() != 4 || !(0.0..=100.0).contains(&value)
            || !self.player_animal_cheat(actor) || self.pending_player_deaths.contains_key(&actor)
            || !self.editor_hutch_access(actor, at)
        {
            return None;
        }
        let mut state = self.hutch_state(at);
        let mut dirt = self.hutch_dirt(at, &state);
        dirt[index] = value as f32;
        if state.dirt != Some(dirt) {
            state.dirt = Some(dirt);
            self.inventory.apply_item_edits(&[], vec![state.write(at).ok()?]).ok()?;
            self.animal_fixtures.hutches.insert(at, state);
        }
        // ClientCommands.lua broadcasts the command. ServerCommands.lua
        // resolves it only for clients with that hutch loaded.
        self.push(Target::Near, PacketType::ClientCommand, command.encode_server());
        Some(())
    }

    pub(super) fn advance_nest_cleaning(
        &mut self,
        actor: i16,
        at: At,
        host: HutchHost,
        remaining: u64,
    ) -> Result<Option<u64>, Reject> {
        if self.dead.contains(&actor) || self.pending_player_deaths.contains_key(&actor)
            || self.hutch_identity(at) != Some(host) || !self.near_site(actor, at, 3.0)
            || !self.house_interaction_allowed(actor, at.0, at.1)
        {
            return Err(Reject::Unsupported("hutch no longer available"));
        }
        let mut state = self.hutch_state(at);
        let mut dirt = self.hutch_dirt(at, &state);
        if dirt[1] > 0. {
            dirt[1] = if remaining == 0 { 0. } else { (dirt[1] - 1.).max(0.) };
            state.dirt = Some(dirt);
            self.inventory.apply_item_edits(&[], vec![state.write(at).map_err(Reject::Unsupported)?])?;
            self.publish_hutch_state(at, state);
        }
        Ok((remaining > 0).then_some(remaining.min(super::animals::NEST_STEP_MS)))
    }

    pub(super) fn hutch_floor_dirt(&self, at: At) -> f32 {
        self.hutch_dirt(at, &self.hutch_state(at))[0]
    }

    fn hutch_dirt(&self, at: At, state: &Hutch) -> [f32; 2] {
        if let Some(dirt) = state.dirt {
            return dirt;
        }
        let occupants = self.hutch_occupants(at) as f64;
        let scale = |age: f64, time: f64| {
            ((self.world_age - age) * occupants / time).clamp(0.0, 100.0).floor() as f32
        };
        [
            scale(state.floor_clean_age, 4.0),
            scale(state.nest_clean_age, 8.0),
        ]
    }

    fn hutch_body(&self, at: At, tile: u8) -> ObjectBody {
        let state = self.hutch_state(at);
        hutch_body(
            at,
            tile,
            None,
            &state,
            self.hutch_dirt(at, &state),
            &self.hutch_eggs(at),
        )
    }

    pub(super) fn publish_hutch(&mut self, at: At) {
        let Some((index, _)) = self.hutch_host(at) else {
            return;
        };
        let Ok(index) = u8::try_from(index) else {
            return;
        };
        let state = self.hutch_state(at);
        let mut out = Vec::new();
        for coord in [at.0, at.1, at.2] {
            put_i32(&mut out, coord);
        }
        out.extend([index, 1, 0, nec_proto::map_object::CLASS_HUTCH, u8::from(state.door), u8::from(state.latch)]);
        for dirt in self.hutch_dirt(at, &state) {
            out.extend(dirt.to_be_bytes());
        }
        out.push(4);
        for nest in self.hutch_eggs(at) {
            encode_eggs(&nest, &mut out);
        }
        self.announce_m8_square(at, PacketType::SyncIsoObject, out);
    }

    pub(super) fn hutch_change(
        &mut self,
        actor: i16,
        at: At,
        kind: &str,
    ) -> Result<(), &'static str> {
        if self.hutch_host(at).is_none()
            || !self.near_site(actor, at, 3.0)
            || !self.house_interaction_allowed(actor, at.0, at.1)
        {
            return Err("hutch not reachable");
        }
        let mut state = self.hutch_state(at);
        let mut dirt = self.hutch_dirt(at, &state);
        match kind {
            "door" => state.door = !state.door,
            "hatch" => state.latch = !state.latch,
            "nest" => dirt[1] = 0.0,
            "settle" => {}
            _ => return Err("unknown hutch action"),
        }
        state.dirt = Some(dirt);
        self.inventory
            .apply_item_edits(&[], vec![fixture_write(HUTCH_PREFIX, at, &state)?])
            .map_err(|_| "hutch write failed")?;
        self.animal_fixtures.hutches.insert(at, state);
        self.publish_hutch(at);
        Ok(())
    }

    pub(super) fn clean_hutch_floor(
        &mut self,
        actor: i16,
        at: At,
        water: (&ContainerId, i32),
        mop: (&ContainerId, i32),
        bleach: Option<(&ContainerId, i32)>,
    ) -> Result<bool, &'static str> {
        if self.dead.contains(&actor)
            || self.hutch_host(at).is_none()
            || !self.near_site(actor, at, 3.0)
            || !self.house_interaction_allowed(actor, at.0, at.1)
        {
            return Err("hutch not reachable");
        }
        let mop = self
            .own_inventory_item(actor, mop.0, mop.1)
            .filter(|mop| mop.condition() != Some(0))
            .and_then(|mop| self.inventory.catalog().info(mop.registry_id()))
            .is_some_and(|info| info.script.tags.iter().any(|tag| tag == "base:cleanstains"));
        if !mop {
            return Err("an owned cleaning tool is required");
        }
        let mut state = self.hutch_state(at);
        let [dirt, nest] = self.hutch_dirt(at, &state);
        if dirt <= 0.0 {
            return Ok(false);
        }
        let water_item = self
            .own_inventory_item(actor, water.0, water.1)
            .ok_or("water source is missing")?;
        let mut water_fluid = self
            .inventory_fluid(&water_item)
            .filter(FluidContainer::water_source)
            .ok_or("water required")?;
        let amount = water_fluid.amount().min(0.01);
        water_fluid.consume(amount).ok_or("water required")?;
        let changed = water_fluid
            .write_item(&water_item)
            .ok_or("could not save water item")?;
        let mut edits = vec![ItemEdit {
            container: water.0.clone(),
            remove: Some(water.1),
            insert: Some(changed),
        }];
        let mut force = 1.0;
        if let Some((container, id)) = bleach {
            if let Some((item, mut fluid)) =
                self.own_inventory_item(actor, container, id)
                    .and_then(|item| {
                        let fluid = self.inventory_fluid(&item)?;
                        (fluid.amount() > 0.0
                            && fluid
                                .ingredients()
                                .all(|(kind, _)| matches!(kind, Some("Bleach" | "CleaningLiquid"))))
                        .then_some((item, fluid))
                    })
            {
                let amount = fluid.amount().min(0.002);
                fluid.consume(amount).ok_or("cleaner required")?;
                let changed = fluid.write_item(&item).ok_or("could not save cleaner")?;
                edits.push(ItemEdit {
                    container: container.clone(),
                    remove: Some(id),
                    insert: Some(changed),
                });
                force = 2.0;
            }
        }
        let remaining = (dirt - force).max(0.0);
        state.dirt = Some([remaining, nest]);
        self.inventory
            .apply_item_edits(&edits, vec![fixture_write(HUTCH_PREFIX, at, &state)?])
            .map_err(|_| "hutch cleaning write failed")?;
        self.animal_fixtures.hutches.insert(at, state);
        self.publish_hutch(at);
        self.publish_item_edits(actor, edits);
        Ok(remaining > 0.0 && water_fluid.amount() > 0.0)
    }

    pub(super) fn feeding_trough_initial(&self) -> Table {
        let objects = self
            .animal_fixtures
            .troughs
            .iter()
            .enumerate()
            .map(|(index, (&at, (state, spec)))| {
                (
                    Value::Number((index + 1) as f64),
                    global_row(&state.fields(*spec), at),
                )
            })
            .collect();
        vec![field("_objects", Value::Table(objects))]
    }

    pub fn trough_baseline_sent(&mut self, actor: i16) {
        self.animal_fixtures.trough_floor.remove(&actor);
        self.animal_fixtures.sent_troughs.insert(
            actor,
            self.animal_fixtures.troughs.keys().copied().collect(),
        );
    }

    pub(super) fn animal_trough_visit(
        &mut self,
        animal: &super::animals::Record,
        species: &super::animals::Species,
    ) -> Option<TroughVisit> {
        let at = animal.at();
        let trigger = species.hunger_trigger;
        if animal.hunger < trigger && animal.thirst < trigger {
            return None;
        }
        let nearby: Vec<_> = self
            .animal_fixtures
            .troughs
            .range((at.0 - 3, i32::MIN, i32::MIN)..=(at.0 + 3, i32::MAX, i32::MAX))
            .filter(|(point, _)| point.2 == at.2 && at.1.abs_diff(point.1) <= 3)
            .map(|(&point, (state, spec))| (point, state.clone(), *spec))
            .collect();
        for (point, mut state, spec) in nearby {
            let distance = ((point.0 - at.0) as f32).hypot((point.1 - at.1) as f32);
            if spec.linked.is_some() || distance > species.eat_distance {
                continue;
            }
            let Some((index, _)) = self.trough_host(point) else {
                continue;
            };
            let mut visit = TroughVisit {
                at: point,
                index,
                state: state.clone(),
                spec,
                hunger: 0.0,
                thirst: 0.0,
                edits: Vec::new(),
            };
            if animal.thirst >= trigger && state.water > 0.0 {
                // AnimalData.drink applies the full benefit even to the last short sip.
                let dose = (0.4 + 0.2 * self.craft_wear_rng.below(1_000_000) as f32 / 1_000_000.)
                    / species.thirst_boost;
                visit.thirst = 0.2 * species.thirst_boost;
                state.water = (state.water - dose).max(0.);
            } else if animal.hunger >= trigger && state.water <= 0.0 {
                let container = ContainerId::ObjectContainer {
                    x: point.0,
                    y: point.1,
                    z: point.2 as i8,
                    index: index as i16,
                    container_index: 0,
                };
                for item in self.inventory.items_in(&container).unwrap_or_default() {
                    if let Some((hunger, thirst, insert)) = self.trough_meal(animal, species, &item)
                    {
                        visit.hunger = hunger;
                        visit.thirst = thirst;
                        visit.edits.push(ItemEdit {
                            container: container.clone(),
                            remove: Some(item.id()),
                            insert,
                        });
                        break;
                    }
                }
                // Older saves stored tufts as counts instead of individual container items.
                if visit.edits.is_empty() {
                    for (kind, amount) in &mut state.feed {
                        let Some(registry) = self.inventory.catalog().lookup(kind) else {
                            continue;
                        };
                        let id = self.inventory.allocate_container_id();
                        let Some(item) = self.inventory.build_item(registry, id) else {
                            continue;
                        };
                        if let Some((hunger, thirst, insert)) =
                            self.trough_meal(animal, species, &item)
                        {
                            visit.hunger = hunger;
                            visit.thirst = thirst;
                            *amount -= 1.;
                            if insert.is_some() {
                                visit.edits.push(ItemEdit {
                                    container,
                                    remove: None,
                                    insert,
                                });
                            }
                            break;
                        }
                    }
                    state.feed.retain(|_, amount| *amount > 0.);
                }
            }
            if visit.hunger > 0.0 || visit.thirst > 0.0 {
                visit.state = state;
                return Some(visit);
            }
        }
        None
    }

    pub(super) fn publish_animal_trough_visit(&mut self, visit: TroughVisit) {
        let TroughVisit {
            at,
            index,
            state,
            spec,
            ..
        } = visit;
        self.animal_fixtures
            .troughs
            .insert(at, (state.clone(), spec));
        self.publish_trough(at, index, &state, spec);
    }

    /// MOFeedingTrough.ReplaceExistingObject generates contents only on
    /// the master of a new map trough, before the first chunk is sent.
    pub(crate) fn prepare_map_troughs(
        &mut self, wx: i32, wy: i32, terrain: &nec_world::Chunk,
    ) -> io::Result<()> {
        for square in &terrain.squares {
            let at = (wx * 8 + i32::from(square.x), wy * 8 + i32::from(square.y), square.z);
            for (index, sprite) in square.sprites.iter().enumerate() {
                let Some(&tile) = self.animal_fixtures.sprites.get(sprite) else { continue };
                let Some(spec) = self.trough_spec_at(at, tile) else { continue };
                if spec.linked.is_some() || self.animal_fixtures.troughs.contains_key(&at)
                    || self.fires.burnt_sprite(at, index).is_some()
                    || !self.map.as_ref().and_then(|map| map.tiles().containers_of(*sprite))
                        .is_some_and(|c| c.primary.is_some() && c.primary_capacity.is_some())
                {
                    continue;
                }
                let (mut state, contents) = initial_trough(self.inventory.world_seed(), at, spec);
                let marker = fixture_write(TROUGH_PREFIX, at, &state).map_err(io::Error::other)?;
                let container = ContainerId::ObjectContainer {
                    x: at.0, y: at.1, z: at.2 as i8, index: index as i16, container_index: 0,
                };
                if !self.inventory.initialize_map_fixture(container, &contents, marker)
                    .map_err(|e| io::Error::other(format!("map trough {at:?}: {e:?}")))?
                {
                    // A legacy dry container is already authoritative.
                    state = Trough::default();
                }
                self.animal_fixtures.troughs.insert(at, (state, spec));
            }
        }
        Ok(())
    }

    pub fn feeding_trough_chunk(&mut self, actor: i16, x: i32, y: i32, terrain: &nec_world::Chunk) {
        let mut updates = Vec::new();
        for square in &terrain.squares {
            let at = (
                x * 8 + i32::from(square.x),
                y * 8 + i32::from(square.y),
                square.z,
            );
            let Some((index, spec)) = square.sprites.iter().enumerate().find_map(|(i, sprite)| {
                let tile = *self.animal_fixtures.sprites.get(sprite)?;
                Some((i, self.trough_spec_at(at, tile)?))
            }) else { continue };
            let row = self
                .animal_fixtures
                .troughs
                .entry(at)
                .or_insert_with(|| (Trough::default(), spec));
            if self
                .animal_fixtures
                .sent_troughs
                .entry(actor)
                .or_default()
                .insert(at)
            {
                updates.push((3, at, row.0.fields(row.1)));
            }
            let floor = spec.linked.is_some() || (row.0.water <= 0.0 && self.inventory
                .object_containers(at.0, at.1, at.2, index as i16)
                .is_ok_and(|rows| rows.last().is_some_and(|c| !c.items.is_empty())));
            let floors = self.animal_fixtures.trough_floor.entry(actor).or_default();
            let changed = if floor { floors.insert(at) } else { floors.remove(&at) };
            if changed {
                updates.push((5, at, row.0.loaded_fields(row.1, floor)));
            }
        }
        for (kind, at, fields) in updates {
            self.push(
                Target::Connection(actor),
                PacketType::GlobalObjects,
                table::object_message(kind, TROUGH_SYSTEM, at, &fields),
            );
        }
    }

    pub(super) fn leave_animal_fixtures(&mut self, actor: i16) {
        self.animal_fixtures.sent_troughs.remove(&actor);
        self.animal_fixtures.trough_floor.remove(&actor);
    }

    fn build_butcher_hook(
        &mut self,
        actor: i16,
        at: At,
        sprite: i32,
        health: i32,
        edits: &[ItemEdit],
        extra: Vec<StoreWrite>,
    ) -> Result<(), &'static str> {
        let site = self.site(at).ok_or("hook needs an existing floor")?;
        if self.butcher_hook_host(at).is_some()
            || self.water_tile(at)
            || !self.house_interaction_allowed(actor, at.0, at.1)
            || !self.objects_on_site(at).is_empty()
        {
            return Err("butcher hook location is blocked");
        }
        let row = Object {
            id: self.next_object_id().ok_or("object IDs exhausted")?,
            name: "ButcherHook".to_owned(),
            sprite,
            health,
            max_health: health,
            form: Form::Fixture {
                class: BUTCHER_HOOK_CLASS,
                special: false,
                header: 0,
                body: Vec::new(),
            },
        };
        self.commit_topology(at, vec![row.clone()], edits, extra)?;
        self.publish_build_materials(actor, edits.to_vec());
        self.tell_topology_added(at, site.sprites.len(), &row);
        Ok(())
    }

    pub(super) fn build_animal_fixture(
        &mut self,
        actor: i16,
        at: At,
        sprite: i32,
        name: &str,
        health: i32,
        edits: &[ItemEdit],
        mut extra: Vec<StoreWrite>,
    ) -> Result<(), &'static str> {
        if self.animal_fixtures.hook_sprite == Some(sprite) {
            return self.build_butcher_hook(actor, at, sprite, health, edits, extra);
        }
        let tile = *self
            .animal_fixtures
            .sprites
            .get(&sprite)
            .ok_or("fixture sprite missing")?;
        let mut planned = Vec::new();
        if let Some(master) = hutch_master(tile) {
            let (dx, dy) = hutch_offset(tile);
            let master_at = (at.0 + dx, at.1 + dy, at.2);
            let state = Hutch {
                floor_clean_age: self.world_age,
                nest_clean_age: self.world_age,
                ..Hutch::default()
            };
            extra.push(fixture_write(HUTCH_PREFIX, master_at, &state)?);
            let variants = [
                master,
                master - 8,
                master - 7,
                master - 9,
                master - 6,
                master - 5,
            ];
            for (slot, value) in variants.into_iter().enumerate() {
                let (dx, dy) = [(0, 0), (1, 0), (1, -1), (0, -1), (0, 0), (1, 0)][slot];
                let square = (master_at.0 + dx, master_at.1 + dy, at.2);
                let body = hutch_body(
                    square,
                    value,
                    (slot != 0).then_some(master_at),
                    &Hutch::default(),
                    [0.0; 2],
                    &std::array::from_fn(|_| Vec::new()),
                );
                planned.push((square, value, body));
            }
        } else if let Some(spec) = self.trough_spec_at(at, tile) {
            planned.push((at, tile, Trough::default().body(spec, None)));
            if matches!(tile, 4..=7 | 32..=35) {
                let (other, dx, dy) = match tile {
                    4 => (5, 0, -1),
                    5 => (4, 0, 1),
                    6 => (7, 1, 0),
                    7 => (6, -1, 0),
                    32 => (33, 1, 0),
                    33 => (32, -1, 0),
                    34 => (35, 0, -1),
                    _ => (34, 0, 1),
                };
                let square = (at.0 + dx, at.1 + dy, at.2);
                let partner = self.trough_spec_at(square, other).ok_or("invalid trough partner")?;
                planned.push((
                    square,
                    other,
                    Trough::default().body(partner, None),
                ));
            }
        } else {
            return Err("unknown fixture");
        }
        let mut squares = BTreeMap::new();
        let mut published = Vec::new();
        let mut id = self.next_object_id().ok_or("object IDs exhausted")?;
        for (square, tile, body) in planned {
            let site = self
                .site(square)
                .ok_or("fixture requires supported terrain")?;
            if !self.house_interaction_allowed(actor, square.0, square.1)
                || site.room.is_some()
                || self.water_tile(square)
                || site
                    .sprites
                    .iter()
                    .any(|sprite| self.animal_fixtures.sprites.contains_key(sprite))
                || !self.objects_on_site(square).is_empty()
            {
                return Err("fixture footprint is blocked");
            }
            let sprite = self
                .map
                .as_ref()
                .and_then(|map| map.tiles().sprite_id(&format!("{TILE_PREFIX}{tile}")))
                .ok_or("fixture piece sprite missing")?;
            let ObjectBody::Custom {
                class,
                special,
                header,
                body,
            } = body
            else {
                return Err("invalid animal fixture encoding");
            };
            let row = Object {
                id,
                name: name.to_owned(),
                sprite,
                health,
                max_health: health,
                form: Form::Fixture {
                    class,
                    special,
                    header,
                    body,
                },
            };
            id = id.checked_add(1).ok_or("object IDs exhausted")?;
            let next: &mut Vec<Object> = squares.entry(square).or_default();
            published.push((square, site.sprites.len() + next.len(), row.clone()));
            if class == 37 {
                extra.push(fixture_write(TROUGH_PREFIX, square, &Trough::default())?);
            }
            next.push(row);
        }
        self.commit_topologies(squares.into_iter().collect(), edits, extra)?;
        self.publish_build_materials(actor, edits.to_vec());
        for (square, index, row) in published {
            if hutch_master(*self.animal_fixtures.sprites.get(&row.sprite).unwrap_or(&0))
                == Some(*self.animal_fixtures.sprites.get(&row.sprite).unwrap_or(&0))
            {
                self.animal_fixtures.hutches.insert(
                    square,
                    Hutch {
                        floor_clean_age: self.world_age,
                        nest_clean_age: self.world_age,
                        ..Hutch::default()
                    },
                );
            }
            self.tell_topology_added(square, index, &row);
            if let Some(spec) = self
                .animal_fixtures
                .sprites
                .get(&row.sprite)
                .and_then(|tile| self.trough_spec_at(square, *tile))
            {
                let state = Trough::default();
                let payload = table::object_message(3, TROUGH_SYSTEM, square, &state.fields(spec));
                for actor in self.m8_recipients(square, 88.0) {
                    self.push(
                        Target::Player(actor),
                        PacketType::GlobalObjects,
                        payload.clone(),
                    );
                    self.animal_fixtures
                        .sent_troughs
                        .entry(actor)
                        .or_default()
                        .insert(square);
                }
                self.animal_fixtures.troughs.insert(square, (state, spec));
            }
        }
        Ok(())
    }

    pub(super) fn fixture_container(&self, sprite: i32, form: &Form) -> Option<(String, i32)> {
        if !matches!(form, Form::Fixture { class: 37, .. }) {
            return None;
        }
        let spec = trough_spec(*self.animal_fixtures.sprites.get(&sprite)?)?;
        Some(("trough".to_owned(), spec.feed))
    }

    pub(super) fn wet_troughs(&self) -> HashSet<(At, i16)> {
        self.animal_fixtures
            .troughs
            .iter()
            .filter(|(_, (state, _))| state.water > 0.0)
            .filter_map(|(&point, _)| {
                self.trough_host(point)
                    .map(|(index, _)| (point, index as i16))
            })
            .collect()
    }

    pub(super) fn trough_container_allowed(&self, id: &ContainerId) -> bool {
        let Some((at, index)) = trough_container_ref(id) else {
            return true;
        };
        self.animal_fixtures
            .troughs
            .get(&at)
            .is_none_or(|(state, spec)| spec.linked.is_none() && state.water <= 0.0)
            || self
                .trough_host(at)
                .is_none_or(|(host, _)| host as i16 != index)
    }

    pub(super) fn trough_has_space(&self, object: ObjectRef) -> bool {
        let at = (object.x, object.y, i32::from(object.z));
        let Some((index, spec)) = self.trough_host(at) else {
            return false;
        };
        spec.linked.is_none() && index as i16 == object.index
            && self
                .animal_fixtures
                .troughs
                .get(&at)
                .is_none_or(|(state, _)| state.water + 0.001 < spec.water as f32)
    }

    fn trough_fluid_host(&self, object: ObjectRef) -> Option<(At, TroughSpec, TroughHost)> {
        let at = (object.x, object.y, i32::from(object.z));
        let (index, spec) = self.trough_host(at)?;
        if spec.linked.is_some() || usize::try_from(object.index).ok()? != index {
            return None;
        }
        let host = match self.site(at)?.sprites.get(index) {
            Some(sprite) => TroughHost::Terrain(*sprite),
            None => TroughHost::Built(self.dynamic_object(at, i32::from(object.index))?.1.id),
        };
        Some((at, spec, host))
    }

    pub(super) fn trough_fluid(&self, object: ObjectRef) -> Option<(TroughHost, FluidContainer)> {
        let (at, spec, host) = self.trough_fluid_host(object)?;
        let (state, _) = self.animal_fixtures.troughs.get(&at)?;
        Some((host, state.fluid(spec)))
    }

    /// Stage both endpoints before changing storage or notifying any viewer.
    pub(super) fn commit_trough_fluids(
        &mut self,
        changes: &[(ObjectRef, TroughHost, &FluidContainer)],
        collectors: &[(At, i32, FluidContainer)],
        edits: &[ItemEdit],
    ) -> Result<(), Reject> {
        let mut writes = Vec::new();
        let mut staged = Vec::new();
        let mut drained = Vec::new();
        for &(object, host, fluid) in changes {
            let (at, spec, _) = self.trough_fluid_host(object)
                .filter(|(_, _, current)| *current == host)
                .ok_or(Reject::Unsupported("feeding trough changed"))?;
            let index = i8::try_from(object.index)
                .map_err(|_| Reject::Unsupported("feeding trough index is out of range"))?;
            let mut state = self.animal_fixtures.troughs.get(&at)
                .ok_or(Reject::Unsupported("feeding trough water missing"))?.0.clone();
            if fluid.amount() > 0.0 && !fluid.water_source() {
                return Err(Reject::Unsupported("feeding trough requires water"));
            }
            if state.water <= 0.0 && fluid.amount() > 0.0 {
                let dry = ContainerId::ObjectContainer {
                    x: at.0, y: at.1, z: object.z, index: object.index, container_index: 0,
                };
                if state.feed.values().any(|amount| *amount > 0.0)
                    || self.inventory.items_in(&dry).is_ok_and(|items| !items.is_empty())
                {
                    return Err(Reject::Unsupported("feeding trough contains food"));
                }
            }
            if state.water > 0.0 && fluid.amount() <= 0.0 {
                let dry = ContainerId::ObjectContainer {
                    x: at.0, y: at.1, z: object.z, index: object.index, container_index: 0,
                };
                drained.push(self.inventory.stage_drained_trough(&dry, &mut writes)?);
            }
            state.water = fluid.amount();
            state.tainted = fluid.ingredients().any(|(kind, _)| kind == Some("TaintedWater"));
            writes.push(fixture_write(TROUGH_PREFIX, at, &state).map_err(Reject::Unsupported)?);
            staged.push((at, index, state, spec, fluid));
        }
        self.commit_collector_fluids_with(collectors, edits, writes)?;
        for storage in drained {
            self.inventory.install_drained_trough(storage);
        }
        for (at, index, state, spec, fluid) in staged {
            self.announce_trough_state(at, &state, spec);
            self.animal_fixtures.troughs.insert(at, (state, spec));
            // IsoFeedingTrough inherits IsoObject's in-place fluid sync.
            let mut body = vec![0, 0, 0, 0, 1];
            body.extend(fluid.encode());
            let packet = SyncIsoObject {
                class_id: nec_proto::map_object::CLASS_FEEDING_TROUGH,
                x: at.0, y: at.1, z: at.2, index, exist: 1, state: 0, body,
            };
            self.announce_m8_square(at, PacketType::SyncIsoObject, packet.encode());
        }
        Ok(())
    }

    pub(super) fn finish_trough_water(
        &mut self,
        actor: i16,
        object: ObjectRef,
        source: Option<(ContainerId, i32)>,
    ) -> Result<(), &'static str> {
        let at = (object.x, object.y, i32::from(object.z));
        let (index, spec) = self.trough_host(at).ok_or("feeding trough missing")?;
        if spec.linked.is_some() {
            return Err("select the main trough");
        }
        if index as i16 != object.index
            || !self.near_site(actor, at, 3.0)
            || !self.house_interaction_allowed(actor, at.0, at.1)
        {
            return Err("feeding trough inaccessible");
        }
        let mut state = self
            .animal_fixtures
            .troughs
            .get(&at)
            .map(|(row, _)| row.clone())
            .unwrap_or_default();
        let mut edits = Vec::new();
        if let Some((container, id)) = source {
            let item = self
                .own_inventory_item(actor, &container, id)
                .ok_or("water source is missing")?;
            let mut fluid = self
                .inventory_fluid(&item)
                .filter(FluidContainer::water_source)
                .ok_or("water required")?;
            let dry_storage = ContainerId::ObjectContainer {
                x: at.0,
                y: at.1,
                z: at.2 as i8,
                index: index as i16,
                container_index: 0,
            };
            if state.feed.values().sum::<f32>() > 0.0
                || self
                    .inventory
                    .items_in(&dry_storage)
                    .is_ok_and(|items| !items.is_empty())
            {
                return Err("empty dry feed before adding water");
            }
            let amount = fluid.amount().min(spec.water as f32 - state.water).min(1.0);
            let tainted = fluid
                .ingredients()
                .any(|(kind, _)| kind == Some("TaintedWater"));
            fluid.consume(amount).ok_or("feeding trough is full")?;
            state.water += amount;
            state.tainted |= tainted;
            edits.push(ItemEdit {
                container,
                remove: Some(id),
                insert: fluid.write_item(&item),
            });
        } else {
            state.water = 0.0;
            state.tainted = false;
        }
        self.commit_trough(actor, at, index, state, spec, edits)
    }

    pub(super) fn on_trough_command(&mut self, actor: i16, command: &Command) {
        if command.verb != "addFeed" {
            return;
        }
        let (Some(x), Some(y), Some(z), Some(kind)) = (
            command.integer("x"),
            command.integer("y"),
            command.integer("z"),
            command.text("type"),
        ) else {
            return;
        };
        let at = (x, y, z);
        let Some((index, spec)) = self.trough_host(at) else {
            return;
        };
        if spec.linked.is_some() || !self.near_site(actor, at, 3.0)
            || !self.house_interaction_allowed(actor, x, y)
        {
            return;
        }
        let Some(item_kind) = (match kind {
            "AnimalFeedBag" | "Base.AnimalFeedBag" => Some("Base.AnimalFeedBag"),
            "HayTuft" | "Base.HayTuft" => Some("Base.HayTuft"),
            "GrassTuft" | "Base.GrassTuft" => Some("Base.GrassTuft"),
            _ => None,
        }) else {
            return;
        };
        let Some(registry) = self.inventory.catalog().lookup(item_kind) else {
            return;
        };
        let container = ContainerId::PlayerInventory { player: actor };
        let Ok(items) = self.inventory.items_in(&container) else {
            return;
        };
        let Some(item) = items
            .into_iter()
            .find(|item| item.registry_id() == registry)
        else {
            return;
        };
        let mut state = self
            .animal_fixtures
            .troughs
            .get(&at)
            .map(|(row, _)| row.clone())
            .unwrap_or_default();
        if state.water > 0.0 || state.feed.values().sum::<f32>() >= spec.feed as f32 {
            return;
        }
        *state.feed.entry(item_kind.to_owned()).or_default() += 1.0;
        let _ = self.commit_trough(
            actor,
            at,
            index,
            state,
            spec,
            vec![ItemEdit {
                container,
                remove: Some(item.id()),
                insert: None,
            }],
        );
    }

    fn commit_trough(
        &mut self,
        actor: i16,
        at: At,
        index: usize,
        state: Trough,
        spec: TroughSpec,
        edits: Vec<ItemEdit>,
    ) -> Result<(), &'static str> {
        self.store_trough(at, &state, spec, &edits)
            .map_err(|_| "feeding trough transaction failed")?;
        self.publish_item_edits(actor, edits);
        self.publish_trough(at, index, &state, spec);
        Ok(())
    }

    fn store_trough(
        &mut self,
        at: At,
        state: &Trough,
        spec: TroughSpec,
        edits: &[ItemEdit],
    ) -> Result<(), Reject> {
        let write = fixture_write(TROUGH_PREFIX, at, state).map_err(Reject::Unsupported)?;
        self.inventory.apply_item_edits(edits, vec![write])?;
        self.animal_fixtures.troughs.insert(at, (state.clone(), spec));
        Ok(())
    }

    fn announce_trough_state(&mut self, at: At, state: &Trough, spec: TroughSpec) {
        self.announce_m8_square(
            at,
            PacketType::GlobalObjects,
            table::object_message(5, TROUGH_SYSTEM, at, &state.fields(spec)),
        );
    }

    fn publish_trough(&mut self, at: At, index: usize, state: &Trough, spec: TroughSpec) {
        self.announce_trough_state(at, state, spec);
        let Some(sprite) = self
            .site(at)
            .and_then(|site| site.sprites.get(index).copied())
            .or_else(|| {
                self.dynamic_object(at, index as i32)
                    .map(|(_, row)| row.sprite)
            })
        else {
            return;
        };
        let body = self.trough_body(at, index, spec);
        self.tell_topology_removed(at, index);
        self.announce_m8_square(
            at,
            PacketType::AddItemToMap,
            body.to_remote(sprite, at, index as i32),
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use nec_proto::Reader;

    #[test]
    fn map_trough_rolls_cover_wet_empty_and_independent_dry_contents() {
        for tile in [4, 14, 16, 24, 32] {
            let spec = trough_spec(tile).unwrap();
            let mut cases = HashSet::new();
            for seed in 0..4096 {
                let (state, items) = initial_trough(seed, (80, 90, 0), spec);
                let counts = items.map(|(_, n)| n);
                if state.tainted {
                    assert!((30.0..spec.water as f32).contains(&state.water));
                    assert_eq!(counts, [0; 3]);
                    cases.insert(8);
                } else {
                    assert_eq!(state.water, 0.0);
                    let mut mask = 0;
                    for (i, count) in counts.into_iter().enumerate() {
                        if count != 0 {
                            assert!((if i == 2 { 3..8 } else { 10..30 }).contains(&count));
                            mask |= 1 << i;
                        }
                    }
                    cases.insert(mask);
                }
            }
            assert_eq!(cases.len(), 9);
        }
    }

    #[test]
    fn authored_troughs_persist_water_empty_and_dry_rolls_without_refilling() {
        use nec_game::fixtures::store_with_failure_injection;
        use nec_persist::SqliteStore;
        let media = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
        let data = nec_game::GameData::load(&media, "Muldraugh, KY").unwrap();
        let path = std::env::temp_dir().join(format!("necrod-map-trough-{}.db", std::process::id()));
        let open = |seed| {
            let (store, fail) = store_with_failure_injection(Box::new(SqliteStore::open(&path).unwrap()));
            let mut game = Game::new(data.inventory(store, seed));
            game.set_world(data.world.clone());
            game.load_animal_fixtures().unwrap();
            (game, fail)
        };
        let (mut game, fail) = open(9457);
        let wet = (10615, 10269, 0);
        let empty = (10616, 10269, 0);
        let linked = (10615, 10270, 0);
        let dry = (10616, 10270, 0);
        let load = |g: &mut Game, x: i32| {
            let (wx, wy) = (x / 8, 10269 / 8);
            let chunk = data.world.chunk(wx, wy).unwrap();
            g.prepare_map_troughs(wx, wy, &chunk)
        };
        let id = |at: At| ContainerId::ObjectContainer {
            x: at.0, y: at.1, z: 0, index: 1, container_index: 0,
        };
        fail();
        assert!(load(&mut game, dry.0).is_err());
        assert!(!game.animal_fixtures.troughs.contains_key(&empty));
        load(&mut game, dry.0).unwrap();
        load(&mut game, wet.0).unwrap();
        assert!(game.inventory.store().get(&fixture_key(TROUGH_PREFIX, linked)).is_none());
        let check = |g: &mut Game| {
            let troughs = &g.animal_fixtures.troughs;
            assert_eq!(troughs[&wet].0.water, 36.);
            assert!(troughs[&wet].0.tainted);
            assert_eq!(troughs[&empty].0.water, 0.);
            assert!(g.inventory.open_container(&id(empty)).unwrap().is_empty());
            assert!(g.inventory.is_explored(&id(dry)).unwrap());
        };
        check(&mut game);
        let items = game.inventory.open_container(&id(dry)).unwrap();
        for (name, count) in [("Base.HayTuft", 13), ("Base.GrassTuft", 18), ("Base.AnimalFeedBag", 7)] {
            let reg = data.items.lookup(name).unwrap();
            assert_eq!(items.iter().filter(|i| i.registry_id() == reg).count(), count, "{name}");
        }
        let removed = items[0].id();
        game.inventory.remove_item(&id(dry), removed).unwrap();
        let before = game.inventory.open_container(&id(dry)).unwrap();
        assert_eq!(before.len(), 37);
        load(&mut game, dry.0).unwrap();
        assert_eq!(before, game.inventory.open_container(&id(dry)).unwrap());
        drop(game);
        let (mut reopened, _) = open(4242);
        load(&mut reopened, wet.0).unwrap();
        load(&mut reopened, dry.0).unwrap();
        check(&mut reopened);
        assert_eq!(before, reopened.inventory.open_container(&id(dry)).unwrap());
        // A reconnect has already received master definitions in its baseline.
        // Both linked halves and the dry master lack saved fluid data.
        let other_link = (10617, 10270, 0);
        reopened.trough_baseline_sent(7);
        for wx in [wet.0 / 8, dry.0 / 8] {
            reopened.feeding_trough_chunk(7, wx, 1283, &data.world.chunk(wx, 1283).unwrap());
        }
        assert_eq!(reopened.animal_fixtures.trough_floor[&7], HashSet::from([linked, other_link, dry]));
        for (at, header, flags) in [(linked, 4, None), (dry, 68, Some(2)),
                                    (wet, 68, Some(4096)), (empty, 68, Some(4098))] {
            let spec = reopened.animal_fixtures.troughs[&at].1;
            let ObjectBody::Custom { header: actual, body, .. } = reopened.trough_body(at, 1, spec)
                else { panic!() };
            assert_eq!(actual, header);
            let mut reader = Reader::new(&body);
            assert_eq!(reader.u8().unwrap(), 8);
            assert_eq!(reader.utf().unwrap(), "FeedingTrough");
            if let Some(flags) = flags {
                assert_eq!(reader.i16().unwrap(), flags);
            } else {
                assert_eq!(reader.i32().unwrap(), 0);
                assert_eq!(reader.f32().unwrap(), 0.);
                assert!(reader.bool().unwrap());
                assert_eq!((reader.i32().unwrap(), reader.i32().unwrap()), (dry.0, dry.1));
            }
        }
        for item in before {
            reopened.inventory.remove_item(&id(dry), item.id()).unwrap();
        }
        let wx = dry.0 / 8;
        reopened.feeding_trough_chunk(7, wx, 1283, &data.world.chunk(wx, 1283).unwrap());
        assert_eq!(reopened.animal_fixtures.trough_floor[&7], HashSet::from([linked, other_link]));
        reopened.leave_animal_fixtures(7);
        assert!(!reopened.animal_fixtures.trough_floor.contains_key(&7));
        drop(reopened);
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn legacy_trough_storage_prevents_a_new_roll_even_when_empty() {
        use nec_persist::{MemoryStore, Store};
        let media = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
        let data = nec_game::GameData::load(&media, "Muldraugh, KY").unwrap();
        let mut store = MemoryStore::new();
        // Pre-generator saves have container rows but no trough marker.
        let mut dry = ItemContainerData::new("trough", 100);
        let hay = data.items.lookup("Base.HayTuft").unwrap();
        dry.items.push(data.items.build(hay, 777, 9457).unwrap());
        let empty = ItemContainerData::new("trough", 25);
        let key = |x, y| Key::ObjectContainer { x, y, z: 0, object: 1, container: 0 };
        store.commit(&[
            StoreWrite::put(key(10615, 10269), empty.encode()),
            StoreWrite::put(key(10616, 10270), dry.encode()),
        ]).unwrap();
        let mut game = Game::new(data.inventory(Box::new(store), 9457));
        game.set_world(data.world.clone());
        game.load_animal_fixtures().unwrap();
        for wx in [1326, 1327] {
            game.prepare_map_troughs(wx, 1283, &data.world.chunk(wx, 1283).unwrap()).unwrap();
        }
        assert_eq!(game.animal_fixtures.troughs[&(10615, 10269, 0)].0.water, 0.);
        for (x, y, mut expected) in [(10615, 10269, empty), (10616, 10270, dry)] {
            assert_eq!(game.inventory.store().get(&key(x, y)), Some(expected.encode()));
            // Opening mapped storage initializes both food clocks on legacy hay.
            // Keep the entire item comparison, including the original ID and age.
            for item in &mut expected.items {
                let mut food = item.food().unwrap();
                food.last_aged = game.world_age as f32;
                food.last_frozen_update = Some(game.world_age as f32);
                *item = item.with_food(&food).unwrap();
            }
            assert_eq!(game.inventory.object_containers(x, y, 0, 1).unwrap()[0].items, expected.items);
            assert_eq!(game.inventory.store().get(&key(x, y)), Some(expected.encode()));
        }
    }

    #[test]
    fn ordinary_build_request_creates_a_fillable_trough_with_durable_host() {
        let media = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
        let data = nec_game::GameData::load(&media, "Muldraugh, KY").unwrap();
        let mut game = Game::new(data.inventory(Box::new(nec_persist::MemoryStore::new()), 19));
        game.set_world(data.world.clone());
        game.load_topology(Some(&media)).unwrap();
        game.load_animal_fixtures().unwrap();
        let master = (10722, 9394, 0);
        assert_eq!(game.trough_host(master).unwrap().1.linked, None);
        assert_eq!(game.trough_host((10722, 9393, 0)).unwrap().1.linked, Some(master));
        for (x, y, link, feed, water) in [
            (10615, 10269, None, 25, 50),
            (10616, 10269, None, 25, 50),
            (10615, 10270, Some((10616, 10270, 0)), 0, 0),
            (10616, 10270, None, 100, 100),
        ] {
            let (_, spec) = game.trough_host((x, y, 0)).unwrap();
            assert_eq!(spec.linked, link);
            let state = Trough::default();
            let fields = state.fields(spec);
            assert!(fields.contains(&field("maxFeed", Value::Number(f64::from(feed)))));
            assert!(fields.contains(&field("maxWater", Value::Number(f64::from(water)))));
            state.body(spec, None);
        }
        let mut desc = nec_proto::default_survivor_desc("builder", "test");
        let start = desc
            .windows(10)
            .position(|word| word == b"unemployed")
            .unwrap();
        let mut profession = Vec::new();
        put_utf(&mut profession, "carpenter");
        desc.splice(start - 2..start + 10, profession);
        game.prepare_character(1, "builder", 0, &[], &desc, &[])
            .unwrap();
        let at = (10735..10755)
            .flat_map(|x| (9400..9420).map(move |y| (x, y, 0)))
            .find(|&at| {
                game.site(at).is_some_and(|tile| {
                    tile.room.is_none() && data.world.tiles().is_walkable_floor(&tile.sprites)
                }) && !game.water_tile(at)
            })
            .unwrap();
        let index = game.site(at).unwrap().sprites.len() as i16;
        game.positions
            .insert(1, (at.0 as f32 + 0.5, at.1 as f32 + 0.5, 0.0));
        game.slots.insert(1, 0);
        let bag = ContainerId::PlayerInventory { player: 1 };
        for name in [
            "Base.Plank",
            "Base.Plank",
            "Base.Nails",
            "Base.Nails",
            "Base.Hammer",
        ] {
            let registry = game.inventory.catalog().lookup(name).unwrap();
            let id = game.inventory.allocate_container_id();
            let item = game.inventory.build_item(registry, id).unwrap();
            game.inventory.insert_item(&bag, item).unwrap();
        }
        let mut request = vec![42, 1, 0, 0];
        for coord in [at.0 as f32, at.1 as f32, at.2 as f32] {
            request.extend(coord.to_be_bytes());
        }
        request.push(1);
        put_utf(&mut request, "location_farm_accesories_01_15");
        game.on_build_action(1, &request);
        assert_eq!(game.outbox.last().unwrap().payload, [42, 0, 0, 1]);
        let mut wrong_class = request.clone();
        crate::game::topology::legacy_build_table(&mut wrong_class, "ISBaseTimedAction");
        game.on_build_action(1, &wrong_class);
        assert_eq!(game.outbox.last().unwrap().payload, [42, 0, 0, 1]);
        game.outbox.clear();
        crate::game::topology::legacy_build_table(&mut request, "ISFeedingTrough");
        game.on_build_action(1, &request);
        assert!(
            game.outbox
                .iter()
                .any(|message| message.kind == PacketType::BuildAction
                    && message.payload.get(1) == Some(&2)),
            "{:?}",
            game.outbox
        );
        game.skew_ms = 5_000;
        game.tick();
        assert_eq!(game.trough_host(at).map(|(i, _)| i), Some(index as usize));
        assert!(game
            .inventory
            .store()
            .get(&fixture_key(TROUGH_PREFIX, at))
            .is_some());
        let registry = game.inventory.catalog().lookup("Base.WaterBottle").unwrap();
        let id = game.inventory.allocate_container_id();
        let bottle = game.inventory.build_item(registry, id).unwrap();
        let bottle = FluidContainer::filled(1.0, "", "Water", 1.0)
            .unwrap()
            .write_item(&bottle)
            .unwrap();
        game.inventory.insert_item(&bag, bottle).unwrap();
        let object = ObjectRef {
            index,
            x: at.0,
            y: at.1,
            z: 0,
        };
        game.finish_trough_water(1, object, Some((bag.clone(), id)))
            .unwrap();
        assert_eq!(game.animal_fixtures.troughs[&at].0.water, 1.0);
        assert!(game
            .finish_trough_water(1, object, Some((bag, id)))
            .is_err());
        let (mut hen, mut species) = super::super::animals::trough_test_hen(at);
        hen.thirst = 0.75;
        species.thirst_boost = 15.;
        let visit = game.animal_trough_visit(&hen, &species).unwrap();
        assert_eq!(visit.thirst, 3.);
        assert!((0.95999..=0.97334).contains(&visit.state.water));
        assert_eq!(game.animal_fixtures.troughs[&at].0.water, 1.);
        game.animal_fixtures.troughs.get_mut(&at).unwrap().0.water = 0.01;
        let last = game.animal_trough_visit(&hen, &species).unwrap();
        assert_eq!((last.state.water, last.thirst), (0., 3.));
    }

    #[test]
    fn stock_fixture_saves_keep_linked_coordinates_and_fluid_component() {
        let at = (10742, 9413, 0);
        let state = Hutch {
            door: true,
            ..Hutch::default()
        };
        let eggs = std::array::from_fn(|_| Vec::new());
        let ObjectBody::Custom {
            class,
            header,
            body,
            ..
        } = hutch_body(at, 50, None, &state, [3.0, 7.0], &eggs)
        else {
            panic!()
        };
        assert_eq!((class, header), (38, 0));
        let mut r = Reader::new(&body);
        for expected in [0, 0, 0] {
            assert_eq!(r.i32().unwrap(), expected);
        }
        assert_eq!(r.utf().unwrap(), "location_farm_accesories_01_50");
        assert!(r.bool().unwrap());
        assert!(!r.bool().unwrap());
        for expected in [at.0, at.1, at.2, 1] {
            assert_eq!(r.i32().unwrap(), expected);
        }
        assert_eq!(r.u8().unwrap(), 0);
        assert_eq!(r.f32().unwrap(), 3.0);
        assert_eq!(r.f32().unwrap(), 7.0);
        assert_eq!(r.u8().unwrap(), 4);
        for _ in 0..8 {
            assert_eq!(r.u8().unwrap(), 0);
        }
        r.finish().unwrap();

        let ObjectBody::Custom {
            class,
            header,
            body,
            ..
        } = Trough {
            water: 8.0,
            ..Trough::default()
        }
        .body(trough_spec(15).unwrap(), None)
        else {
            panic!()
        };
        assert_eq!((class, header), (37, 68));
        let mut r = Reader::new(&body);
        assert_eq!(r.u8().unwrap(), 8);
        assert_eq!(r.utf().unwrap(), "FeedingTrough");
        assert_eq!(r.i16().unwrap(), 4096);
        assert_eq!(r.u8().unwrap(), 1);
        let component_size = r.i32().unwrap();
        let component_start = r.consumed();
        assert_eq!(r.i16().unwrap(), 2);
        assert_eq!(r.i16().unwrap(), 0x024f);
        assert_eq!(r.f32().unwrap(), 50.0);
        assert_eq!(r.u8().unwrap(), 1);
        assert_eq!(r.u8().unwrap(), 1);
        assert_eq!(r.f32().unwrap(), 8.0);
        // FluidFilter.save includes the enum IDs and the names added with them.
        assert_eq!(r.take(5).unwrap(), [1, 2, 1, 4, 2]);
        assert_eq!(r.utf().unwrap(), "Water");
        assert_eq!(r.utf().unwrap(), "TaintedWater");
        assert_eq!(r.u8().unwrap(), 0); // categories
        assert_eq!(r.f32().unwrap(), 0.55);
        assert_eq!(r.consumed() - component_start, component_size as usize);
        assert_eq!(r.i32().unwrap(), 0);
        assert_eq!(r.f32().unwrap(), 0.0);
        assert!(!r.bool().unwrap());
        assert!(r.bool().unwrap());
        r.finish().unwrap();
    }
}
