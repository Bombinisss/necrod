use super::{storage, stored_coords, At, Flame, Game, Target};
use crate::game::topology::{Form, Object};
use nec_persist::StoreWrite;
use nec_proto::inventory::encode_object_replacement;
use nec_proto::PacketType;
use nec_world::tiles::TileTable;
use nec_world::ObjectClass;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashSet};
use std::io;

mod building;

const BURNT: &str = "m8:burnt-square:";
const IMMUNE_REQUIREMENT: i32 = 800_000;
const RUBBLE: &str = "floors_burnt_01_1";

#[derive(Serialize, Deserialize)]
pub(super) struct BurntSquare {
    sprites: BTreeMap<usize, i32>,
}

struct BurnChanges {
    at: At,
    square: BurntSquare,
    replacements: Vec<(usize, i32)>,
    removed_rows: Vec<usize>,
    base: usize,
    fuel_power: u32,
}

impl BurnChanges {
    // A fueled generator removed by BurnWalls adds 20 to this square's
    // secondary ignition chance. Only a newly burning square can chain.
    fn queue_fuel_fires(
        &self,
        rng: &mut nec_game::loot::Rng,
        fires: &mut BTreeMap<At, (bool, i32)>,
    ) {
        queue_explosion(self.at, self.fuel_power, rng, fires);
    }
}

// IsoFireManager.explode is shared by the brush and secondary fuel fires.
fn queue_explosion(
    at: At,
    power: u32,
    rng: &mut nec_game::loot::Rng,
    fires: &mut BTreeMap<At, (bool, i32)>,
) {
    if power == 0 {
        return;
    }
    let (x, y, z) = at;
    for dx in -2..=2 {
        for dy in -2..=2 {
            for dz in 0..=1 {
                if rng.below(100) < power {
                    fires.entry((x + dx, y + dy, z + dz)).or_insert_with(|| {
                        (true, 100 + rng.below(150 + power) as i32)
                    });
                }
            }
        }
    }
}

impl super::Fires {
    pub(in crate::game) fn burnt_sprite(&self, at: At, index: usize) -> Option<i32> {
        self.burnt.get(&at)?.sprites.get(&index).copied()
    }

    pub(in crate::game) fn map_object_removed(&mut self, at: At, removed: usize) {
        if let Some(square) = self.burnt.get_mut(&at) {
            let mut shifted = square.sprites.split_off(&removed);
            shifted.remove(&removed);
            square
                .sprites
                .extend(shifted.into_iter().map(|(index, sprite)| (index - 1, sprite)));
        }
    }
}

impl Game {
    pub(super) fn load_burnt_squares(&mut self) -> io::Result<()> {
        for (key, bytes) in self.inventory.store().meta_entries(BURNT)? {
            if let Some(at) = stored_coords(BURNT, &key) {
                let mut square: BurntSquare = serde_json::from_slice(&bytes)?;
                if let Some(site) = self
                    .map
                    .as_ref()
                    .and_then(|map| map.square(at.0, at.1, at.2))
                {
                    square.sprites = square
                        .sprites
                        .into_iter()
                        .filter_map(|(index, sprite)| {
                            site.live_object_index(index).map(|live| (live, sprite))
                        })
                        .collect();
                }
                self.set_burnt_square(at, square);
            }
        }
        Ok(())
    }

    fn set_burnt_square(&mut self, at: At, square: BurntSquare) {
        for &index in square.sprites.keys() {
            self.inventory.mark_burnt_map_object(at, index as i16);
        }
        self.fires.burnt.insert(at, square);
        self.invalidate_redistribution_collision(at);
    }

    pub(crate) fn burnt_chunk_squares(&self, wx: i32, wy: i32) -> Vec<(u8, u8, i32)> {
        self.fires
            .burnt
            .range((wx * 8, i32::MIN, i32::MIN)..=(wx * 8 + 7, i32::MAX, i32::MAX))
            .filter_map(|(&(x, y, z), _)| {
                (y.div_euclid(8) == wy).then_some((x.rem_euclid(8) as u8, y.rem_euclid(8) as u8, z))
            })
            .collect()
    }

    pub(super) fn brush_fire_allowed(&self, at: At, smoke: bool, anywhere: bool) -> bool {
        let Some(site) = self.site(at) else {
            return false;
        };
        let Some(map) = &self.map else { return false };
        if self.water_tile(at)
            || self.fires.flames.contains_key(&at)
            || self.fires.campfires.get(&at).is_some_and(|camp| camp.lit)
            || (site.sprites.is_empty() && self.objects_on_site(at).is_empty())
            || (!smoke && !self.fire_allowed(at))
        {
            return false;
        }
        anywhere
            || (!self.fires.burnt.contains_key(&at)
                && !site.sprites.iter().any(|&sprite| {
                    map.tiles()
                        .fire_properties(sprite)
                        .is_some_and(|fire| fire.unflammable || fire.burnt)
                }))
    }

    pub(super) fn brush_floor_requirement(&self, at: At) -> Option<i32> {
        let tiles = self.map.as_ref()?.tiles();
        let floor = self
            .site(at)?
            .sprites
            .into_iter()
            .find(|&sprite| tiles.is_floor(sprite))?;
        Some(
            tiles
                .fire_properties(floor)
                .map_or(0, |fire| fire.requirement),
        )
    }

    /// A brush fire crossing life stage one commits rubble and item loss with the
    /// advanced flame row. Failed writes leave a burning square eligible for retry.
    pub(super) fn advance_brush_burn(
        &mut self,
        at: At,
        flame: Flame,
    ) -> Result<(), &'static str> {
        let age = self.world_age;
        if flame.smoke
            || self.fires.burnt.contains_key(&at)
            || !self.fire_allowed(at)
            || flame.running_ticks(age) < flame.stage_duration()
        {
            return Ok(());
        }
        self.burn_square_with_records(at, Some(flame), Vec::new())
    }

    /// Immediate destruction uses the same durable topology and item-loss
    /// transaction as brush fire, without requiring a live flame object.
    pub(in crate::game) fn burn_impact_square(&mut self, at: At, extra: Vec<StoreWrite>) -> Result<(), &'static str> {
        if !self.fire_allowed(at) {
            return self.inventory.store_mut().commit(&extra).map_err(|_| "burn record commit failed");
        }
        self.burn_square_with_records(at, None, extra)
    }

    pub(super) fn burn_square_with_records(
        &mut self,
        at: At,
        flame: Option<Flame>,
        extra: Vec<StoreWrite>,
    ) -> Result<(), &'static str> {
        if self.fires.burnt.contains_key(&at) {
            return self
                .inventory
                .store_mut()
                .commit(&extra)
                .map_err(|_| "burn record commit failed");
        }
        self.commit_fire_batch(Vec::new(), extra, |_| BTreeMap::new(), Some((at, flame)))
    }

    pub(in crate::game) fn commit_generator_fires(
        &mut self,
        squares: Vec<(At, Vec<Object>)>,
        writes: Vec<StoreWrite>,
        fires: BTreeMap<At, (bool, i32)>,
    ) -> Result<(), &'static str> {
        self.commit_fire_batch(squares, writes, |_| fires, None)
    }

    pub(super) fn brush_explosion(&mut self, at: At) -> Result<(), &'static str> {
        self.commit_fire_batch(Vec::new(), Vec::new(), |rng| {
            let mut fires = BTreeMap::new();
            queue_explosion(at, 100, rng, &mut fires);
            fires
        }, None)
    }

    fn commit_fire_batch(
        &mut self,
        squares: Vec<(At, Vec<Object>)>,
        mut writes: Vec<StoreWrite>,
        seed_fires: impl FnOnce(&mut nec_game::loot::Rng) -> BTreeMap<At, (bool, i32)>,
        mut existing: Option<(At, Option<Flame>)>,
    ) -> Result<(), &'static str> {
        let mut staged: BTreeMap<_, _> = squares.into_iter().collect();
        let mut destroyed = HashSet::new();
        let mut changes = Vec::new();
        let mut flames = Vec::new();
        let mut rng = self.bite_rng.clone();
        let mut fires = seed_fires(&mut rng);
        let mut visited = HashSet::new();
        if let Some((at, flame)) = &mut existing {
            let rows = staged
                .entry(*at)
                .or_insert_with(|| self.objects_on_site(*at));
            let change = self.stage_burn(*at, rows, flame.as_mut(), None, &mut writes, &mut destroyed)?;
            visited.insert(*at);
            change.queue_fuel_fires(&mut rng, &mut fires);
            changes.push(change);
        }
        while let Some((at, (burn, energy))) = fires.pop_first() {
            if !visited.insert(at) {
                continue;
            }
            if !self.brush_fire_allowed(at, false, true) {
                continue;
            }
            let rows = staged.entry(at).or_insert_with(|| self.objects_on_site(at));
            if self.fires.flames.len() + flames.len() < super::MAX_FIRES {
                self.settle_square_player_fire(at)?;
                let id = self
                    .next_object_id()
                    .and_then(|id| id.checked_add(flames.len() as i32))
                    .ok_or("fire IDs exhausted")?;
                let sprite = self.fire_sprite().ok_or("missing fire sprite")?;
                let site = self.site(at).ok_or("missing fire site")?;
                let tiles = self.map.as_ref().ok_or("missing fire tiles")?.tiles();
                let vegetation = site
                    .sprites
                    .iter()
                    .copied()
                    .chain(rows.iter().map(|row| row.sprite))
                    .any(|sprite| tiles.fire_properties(sprite).is_some_and(|p| p.vegetation));
                let flame = self.stock_ignition(at, id, energy, self.world_age, vegetation, &mut rng);
                rows.push(
                    flame
                        .object(self.world_age, sprite)
                        .ok_or("invalid fire object")?,
                );
                writes.push(flame.write(at)?);
                flames.push((at, flame));
            }
            if burn && !self.fires.burnt.contains_key(&at) {
                let change = self.stage_burn(at, rows, None, None, &mut writes, &mut destroyed)?;
                change.queue_fuel_fires(&mut rng, &mut fires);
                changes.push(change);
            }
        }
        // IsoHutch.handleBurning follows the master, then burns the remaining
        // footprint without recursively igniting neighbouring structures.
        let roots: std::collections::BTreeSet<_> = changes.iter()
            .flat_map(|c| self.hutch_roots_at(c.at)).collect();
        let mut released = Vec::new();
        let mut drops = Vec::new();
        let mut edits = Vec::new();
        for &root in &roots {
            for dx in 0..=1 {
                for dy in -1..=0 {
                    let at = (root.0 + dx, root.1 + dy, root.2);
                    if changes.iter().any(|c| c.at == at) || !self.hutch_roots_at(at).contains(&root) {
                        continue;
                    }
                    let rows = staged.entry(at).or_insert_with(|| self.objects_on_site(at));
                    changes.push(self.stage_burn(at, rows, None, None, &mut writes, &mut destroyed)?);
                }
            }
            released.extend(self.stage_hutch_release(root, &mut writes)?);
            writes.push(Self::hutch_removal(root));
            let eggs = self.hutch_eggs(root);
            if eggs.iter().all(Vec::is_empty) {
                continue;
            }
            let floor = nec_proto::inventory::ContainerId::Floor {
                x: root.0, y: root.1, z: root.2 as i8, squares: Vec::new(),
            };
            let first = self.inventory.ground_objects(root.0, root.1, root.2)
                .ok_or("missing hutch floor")?
                + self.inventory.items_in(&floor).map_err(|_| "invalid hutch floor")?.len();
            for (n, item) in eggs.into_iter().flatten().enumerate() {
                edits.push(nec_game::inventory::ItemEdit {
                    container: floor.clone(), remove: None, insert: Some(item.clone()),
                });
                drops.push((root, first + n, item));
            }
        }
        // A door overlay and its underlying hutch occupy separate indices.
        // Leave one ash object per square and retire the extra authored slot.
        let mut overlays = Vec::new();
        if !roots.is_empty() {
            for change in &mut changes {
                let at = change.at;
                let site = self.site(at).ok_or("missing burnt hutch square")?;
                let mut parts = site.sprites.iter().enumerate()
                    .filter(|(_, sprite)| self.hutch_root(at, **sprite).is_some());
                if let Some((index, &sprite)) = parts.nth(1) {
                    let mut removal = self.stage_authored_removal(
                        at, index as i16, site.legacy_object_index(index), sprite, &site.sprites,
                    ).map_err(|_| "cannot remove hutch overlay")?;
                    writes.append(&mut removal.writes);
                    change.replacements.retain(|(slot, _)| *slot != index);
                    overlays.push((index, removal));
                }
            }
        }
        self.commit_topology_edits(staged.into_iter().collect(), &edits, writes, Some(&destroyed))?;
        for at in roots {
            self.retire_hutch(at);
        }
        self.finish_hutch_release(released);
        self.bite_rng = rng;
        if let Some((at, Some(flame))) = existing {
            self.fires.flames.insert(at, flame);
        }
        for (at, flame) in flames {
            self.publish_flame(at, flame);
        }
        for (at, index, item) in drops {
            let packet = crate::game::ground_add_packet(self.inventory.world_hours(), at.0, at.1, at.2, index as i32, (0.5, 0.5, 0.), item);
            self.announce_m8_square(at, PacketType::AddItemToMap, packet);
        }
        for change in changes {
            self.publish_burn(change, Self::announce_m8_square);
        }
        for (index, removal) in overlays {
            let at = removal.object.square;
            self.finish_authored_removal(removal.object, removal.laundry);
            for (owner, reply) in self.transactions.object_removed(at, index) {
                self.push(Target::Player(owner as i16), PacketType::ItemTransaction, reply.encode());
            }
            self.tell_topology_removed(at, index);
        }
        Ok(())
    }

    fn stage_burn(
        &self,
        at: At,
        rows: &mut Vec<Object>,
        mut flame: Option<&mut Flame>,
        mut story: Option<&mut nec_game::loot::Rng>,
        extra: &mut Vec<StoreWrite>,
        destroyed: &mut HashSet<i32>,
    ) -> Result<BurnChanges, &'static str> {
        let age = self.world_age;
        let site = self.site(at).ok_or("no burn square")?;
        let tiles = self.map.as_ref().ok_or("no burn tiles")?.tiles();
        let mut square = BurntSquare {
            sprites: BTreeMap::new(),
        };
        let mut replacements = Vec::new();
        for (index, &sprite) in site.sprites.iter().enumerate() {
            let replacement = match story.as_deref_mut() {
                Some(rng) => building::burnt_tile(tiles, sprite, rng),
                None if self.hutch_root(at, sprite).is_some() => tiles.sprite_id(RUBBLE),
                None => replacement(tiles, sprite, false, tiles.containers_of(sprite).is_some()),
            };
            if let Some(burnt) = replacement {
                square.sprites.insert(index, burnt);
                replacements.push((index, burnt));
                extra.extend(self.inventory.map_object_burn_writes(at, index as i16));
            }
        }
        let base = site.sprites.len();
        let mut removed_rows = Vec::new();
        let mut hutch_ash = false;
        let mut fuel_power = 0;
        let flame_sprite = self.fire_sprite();
        for (local, row) in rows.iter_mut().enumerate() {
            if let Some(flame) = flame.as_deref_mut().filter(|flame| row.id == flame.id) {
                flame.checkpoint(age, self.brush_ticks_per_hour());
                if let Some(snapshot) = flame.object(age, flame_sprite.ok_or("no flame sprite")?) {
                    *row = snapshot;
                }
            } else if let Form::Generator(generator) = &row.form {
                if generator.fuel > 0.0 {
                    fuel_power += 20;
                }
                removed_rows.push(local);
            } else if matches!(row.form, Form::Fixture { class: 38, .. }) && self.hutch_root(at, row.sprite).is_some() {
                if hutch_ash {
                    removed_rows.push(local);
                    continue;
                }
                hutch_ash = true;
                row.sprite = tiles.sprite_id(RUBBLE).ok_or("missing ash sprite")?;
                row.name = "BurntRubble".into();
                row.form = Form::Fixture { class: 0, special: false, header: 0, body: Vec::new() };
                replacements.push((base + local, row.sprite));
            } else if matches!(row.form, Form::Thumpable { .. }) {
                if let Some(burnt) = replacement(tiles, row.sprite, true, row.container().is_some())
                {
                    if row.container().is_some() {
                        destroyed.insert(row.id);
                    }
                    row.sprite = burnt;
                    row.name = "BurntRubble".to_owned();
                    row.form = Form::Fixture {
                        class: 0,
                        special: false,
                        header: 0,
                        body: Vec::new(),
                    };
                    replacements.push((base + local, burnt));
                }
            }
        }
        let disk = BurntSquare {
            sprites: square
                .sprites
                .iter()
                .map(|(&index, &sprite)| (site.legacy_object_index(index), sprite))
                .collect(),
        };
        let saved = serde_json::to_vec(&disk).map_err(|_| "invalid burn record")?;
        extra.push(StoreWrite::put(storage(BURNT, at), saved));
        if let Some(flame) = &flame {
            extra.push(flame.write(at)?);
        }
        for &local in removed_rows.iter().rev() {
            rows.remove(local);
        }
        Ok(BurnChanges {
            at,
            square,
            replacements,
            removed_rows,
            fuel_power,
            base,
        })
    }

    fn publish_burn(
        &mut self,
        changes: BurnChanges,
        announce: fn(&mut Self, At, PacketType, Vec<u8>),
    ) {
        let BurnChanges {
            at,
            square,
            replacements,
            removed_rows,
            fuel_power,
            base,
        } = changes;
        self.set_burnt_square(at, square);
        if fuel_power > 0 {
            self.emit_square_audio(at, "BurnedObjectExploded", 50.0);
        }
        let indices: Vec<_> = replacements.iter().map(|&(index, _)| index).collect();
        for (owner, reply) in self.transactions.objects_replaced(at, &indices) {
            self.push(
                Target::Player(owner as i16),
                PacketType::ItemTransaction,
                reply.encode(),
            );
        }
        for (index, sprite) in replacements {
            announce(
                self,
                at,
                PacketType::ObjectChange,
                encode_object_replacement(at, index as i32, sprite),
            );
        }
        for local in removed_rows.into_iter().rev() {
            let index = base + local;
            for (owner, reply) in self.transactions.object_removed(at, index) {
                self.push(
                    Target::Player(owner as i16),
                    PacketType::ItemTransaction,
                    reply.encode(),
                );
            }
            self.tell_generator_removed(at, index);
        }
        self.publish_region_changes(&[at]);
    }
}

fn replacement(tiles: &TileTable, sprite: i32, construction: bool, container: bool) -> Option<i32> {
    let fire = tiles.fire_properties(sprite);
    if fire.is_some_and(|fire| fire.requirement >= IMMUNE_REQUIREMENT || fire.burnt)
        || tiles.water_source(sprite).is_some()
        || matches!(
            tiles.class_of(sprite),
            Some(ObjectClass::Door(_) | ObjectClass::Window(_))
        ) && !construction
    {
        return None;
    }
    if let Some(name) = fire.and_then(|fire| fire.burnt_sprite.as_deref()) {
        return tiles.sprite_id(name);
    }
    if let Some(index) = fire.and_then(|fire| fire.wall_burnt) {
        return tiles.sprite_id(&format!("walls_burnt_01_{index}"));
    }
    if fire.is_some_and(|fire| fire.interior_floor) {
        return tiles.sprite_id("floors_burnt_01_0");
    }
    if matches!(tiles.class_of(sprite), Some(ObjectClass::Tree(_))) {
        return tiles.sprite_id("fencing_burnt_01_16");
    }
    if container || construction {
        return tiles.sprite_id(RUBBLE);
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use nec_game::fixtures::store_with_failure_injection;
    use nec_persist::{Key, SqliteStore};
    use nec_proto::inventory::{ContainerId, ItemTransaction, TransactionEntry, TransactionState};
    use nec_proto::Reader;
    use std::path::Path;

    #[test]
    fn brush_placement_gates_smoke_safehouses_water_and_normal_spread() {
        let media = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
        let data = nec_game::GameData::load(&media, "Muldraugh, KY").unwrap();
        let mut game = Game::new(data.inventory(Box::new(nec_persist::MemoryStore::new()), 81));
        game.set_world(data.world.clone());
        game.load_topology(Some(&media)).unwrap();
        let state = br#"{"factions":{},"houses":{"220":{"roster":{"title":"Home","owner":"Alice","members":{}},"rect":{"x":10760,"y":9423,"w":1,"h":1},"hit_points":0,"created":900,"visited":900,"respawn":{}}},"zones":{}}"#;
        game.inventory
            .store_mut()
            .set_meta("m7:groups:v1", state)
            .unwrap();
        game.load_services().unwrap();
        let path = std::env::temp_dir().join(format!("necrod-fire-policy-{}.ini", std::process::id()));
        let ini = "NoFire=true\nSafehouseAllowFire=false";
        std::fs::write(&path, ini).unwrap();
        game.setup_m7_options(ini, Some(&path), None).unwrap();
        game.load_fires("").unwrap();
        let at = (10_760, 9_423, 0);
        let meadow = (10_761, 9_423, 0);
        assert!(!game.brush_fire_allowed(meadow, false, true));
        assert!(game.ignite(at, true, 100, true));
        assert!(!game.brush_fire_allowed(at, true, true));
        let start = game.world_age;
        game.world_age = start + 0.6;
        game.tick_fires(0);
        assert!(game.fires.burnt.is_empty());
        assert!(!game.fires.flames.contains_key(&at));
        let water = (10_721, 9_250, 0);
        assert!(game.water_tile(water));
        assert!(!game.brush_fire_allowed(water, true, true));
        assert!(!game.brush_fire_allowed((10_760, 9_423, 31), true, true));
        assert!(game.console_command("changeoption NoFire false").contains("now"));
        assert!(!game.brush_fire_allowed(at, false, true));
        assert!(game.brush_fire_allowed(meadow, false, false));
        std::fs::write(&path, "SafehouseAllowFire=true").unwrap();
        game.reload_m7_options().unwrap();
        std::fs::remove_file(path).unwrap();
        assert!(game.ignite(at, false, 100, false));
        game.fires.flames.get_mut(&at).unwrap().spread_delay = 21;
        game.world_age += 120.0 / game.brush_ticks_per_hour();
        game.tick_fires(0);
        assert!(game.fires.flames.contains_key(&meadow));
        assert!(game.fires.burnt.contains_key(&at));
        assert!(!game.brush_fire_allowed(at, false, false));
    }

    #[test]
    fn stocked_map_and_built_crates_burn_atomically_and_reload_as_rubble() {
        use crate::game::topology::Object;
        let media = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
        let data = nec_game::GameData::load(&media, "Muldraugh, KY").unwrap();
        let save = std::env::temp_dir().join(format!("necrod-burn-{}.db", std::process::id()));
        let open = || {
            let (store, fail) =
                store_with_failure_injection(Box::new(SqliteStore::open(&save).unwrap()));
            let mut game = Game::new(data.inventory(store, 81));
            game.set_world(data.world.clone());
            game.load_topology(Some(&media)).unwrap();
            game.load_fires("FireSpread=false").unwrap();
            (game, fail)
        };
        let (mut game, fail) = open();
        let tiles = data.world.tiles();
        let rubble = tiles.sprite_id(RUBBLE).unwrap();
        let (at, real_crate) = (9_400..9_432)
            .flat_map(|y| (10_725..10_764).map(move |x| (x, y, 0)))
            .find_map(|at| {
                let site = game.site(at)?;
                let walls = site
                    .sprites
                    .iter()
                    .fold(0, |flags, &sprite| flags | tiles.region_properties(sprite))
                    & 3;
                if walls == 3 {
                    return None;
                }
                if !game.brush_fire_allowed(at, false, false) {
                    return None;
                }
                site.sprites
                    .into_iter()
                    .enumerate()
                    .find_map(|(index, sprite)| {
                        (tiles
                            .containers_of(sprite)
                            .and_then(|spec| spec.primary.as_deref())
                            == Some("crate")
                            && replacement(tiles, sprite, false, true) == Some(rubble))
                        .then_some((at, index))
                    })
            })
            .expect("an ordinary flammable stock crate in installed Muldraugh");
        let built_crate = game.site(at).unwrap().sprites.len();
        let site = game.site(at).unwrap();
        let north_obstacle = site
            .sprites
            .iter()
            .all(|&sprite| tiles.region_properties(sprite) & 1 == 0);
        let crate_sprite = site.sprites[real_crate];
        let original = Object {
            id: 1,
            name: "Crate".into(),
            sprite: crate_sprite,
            health: 100,
            max_health: 100,
            form: Form::Thumpable {
                materials: Default::default(),
                north: false,
                frame: false,
                door: false,
                open: false,
                open_sprite: None,
                lock_key: -1,
                lock_code: 0,
                padlocked: false, entity_build: None, finish: None,
                container: true,
            },
        };
        let obstacle = Object {
            id: 2,
            name: "Obstacle".into(),
            sprite: crate_sprite,
            health: 100,
            max_health: 100,
            form: Form::Thumpable {
                materials: Default::default(),
                north: north_obstacle,
                frame: false,
                door: false,
                open: false,
                open_sprite: None,
                lock_key: -1,
                lock_code: 0,
                padlocked: false, entity_build: None, finish: None,
                container: false,
            },
        };
        game.commit_topology(at, vec![original, obstacle], &[], Vec::new())
            .unwrap();
        let id = |index| ContainerId::ObjectContainer {
            x: at.0,
            y: at.1,
            z: 0,
            index: index as i16,
            container_index: 0,
        };
        let floor = ContainerId::Floor {
            x: at.0,
            y: at.1,
            z: 0,
            squares: Vec::new(),
        };
        let x = at.0 as f32;
        let y = at.1 as f32;
        game.positions.extend([
            (1, (x + 1.5, y, 0.0)),
            (2, (x - 2.5, y, 0.0)),
            (3, (x + 100.0, y, 0.0)),
        ]);
        game.inventory.player_joined(1, "fire-test", 0);
        let plank = game.inventory.catalog().lookup("Base.Plank").unwrap();
        let item = game.inventory.build_item(plank, 6_123_001).unwrap();
        let other = game.inventory.build_item(plank, 6_123_002).unwrap();
        let destination = ContainerId::PlayerInventory { player: 1 };
        game.inventory
            .insert_item(&id(real_crate), item.clone())
            .unwrap();
        game.inventory
            .insert_item(&id(built_crate), other.clone())
            .unwrap();
        let pending = ItemTransaction {
            id: 1,
            state: TransactionState::Request,
            player: 1,
            extra: None,
            direction: None,
            duration: None,
            offset: None,
            entries: vec![TransactionEntry {
                item_id: item.id(),
                source: id(real_crate),
                destination: destination.clone(),
            }],
        };
        assert_eq!(
            game.transactions
                .request(&mut game.inventory, 1, 0, pending)
                .state,
            TransactionState::Accept
        );
        let chunk_at = (at.0.div_euclid(8), at.1.div_euclid(8));
        let terrain = data.world.chunk(chunk_at.0, chunk_at.1).unwrap();
        let index = (at.0.rem_euclid(8) + 8 * at.1.rem_euclid(8)) as usize;
        let before = game.region_chunk(chunk_at.0, chunk_at.1, &terrain).unwrap();
        let built_edge = if north_obstacle { 1 } else { 2 };
        assert_eq!(before[44 + index] & built_edge, built_edge);
        assert!(game.ignite(at, false, 100, false));
        assert!(!game.ignite(at, false, 100, true));
        assert!(!game.ignite(at, true, 100, true));
        let start = game.world_age;
        let rate = game.brush_ticks_per_hour();
        game.world_age = start + 100.0 / rate;
        game.outbox.clear();
        fail();
        game.tick_fires(0);
        assert_eq!(game.transactions.pending(), 1);
        assert!(game.fires.burnt.is_empty());
        assert!(game.outbox.is_empty());
        assert_eq!(game.inventory.items_in(&id(real_crate)).unwrap(), [item]);
        assert_eq!(game.inventory.items_in(&id(built_crate)).unwrap(), [other]);
        game.world_age = start + 101.0 / rate;
        game.tick_fires(0);
        assert_eq!(game.transactions.pending(), 0);
        assert!(game.inventory.items_in(&destination).unwrap().is_empty());
        assert!(game.inventory.items_in(&id(real_crate)).is_err());
        assert!(game.inventory.items_in(&id(built_crate)).is_err());
        assert!(game.inventory.items_in(&floor).unwrap().is_empty());
        assert_eq!(game.site(at).unwrap().sprites[real_crate], rubble);
        assert!(game
            .inventory
            .store()
            .meta("m8:built-container:1")
            .is_none());
        assert!(game
            .inventory
            .store()
            .get(&Key::ObjectContainer {
                x: at.0,
                y: at.1,
                z: 0,
                object: real_crate as i16,
                container: 0
            })
            .is_none());
        assert_eq!(game.inventory.built_contents(1), None);
        for actor in [1, 2, 3] {
            let indices: Vec<_> = game
                .outbox
                .iter()
                .filter(|packet| {
                    packet.target == Target::Player(actor)
                        && packet.kind == PacketType::ObjectChange
                })
                .map(|packet| {
                    let mut read = Reader::new(&packet.payload);
                    assert_eq!(read.u8().unwrap(), 0);
                    assert_eq!(
                        (
                            read.f32().unwrap(),
                            read.f32().unwrap(),
                            read.f32().unwrap()
                        ),
                        (x, y, 0.0)
                    );
                    let index = read.i32().unwrap() as usize;
                    assert_eq!(read.u8().unwrap(), 6);
                    assert_eq!(&read.rest()[..2], &[1, 0]);
                    index
                })
                .collect();
            assert_eq!(indices.contains(&real_crate), actor != 3);
            assert_eq!(indices.contains(&built_crate), actor != 3);
            assert!(indices.windows(2).all(|pair| pair[0] < pair[1]));
        }
        let after = game.region_chunk(chunk_at.0, chunk_at.1, &terrain).unwrap();
        assert_eq!(after[44 + index] & built_edge, 0);
        // IsoGridSquare.BurnWalls skips object conversion on an already burnt
        // square. A second event must still commit its own completion record.
        let second = Key::Meta("test:second-square-update".into());
        game.outbox.clear();
        game.burn_impact_square(at, vec![StoreWrite::put(second.clone(), vec![1])])
            .unwrap();
        assert!(game.outbox.is_empty());
        assert_eq!(game.site(at).unwrap().sprites[real_crate], rubble);
        assert_eq!(game.inventory.store().get(&second), Some(vec![1]));
        drop(game);
        let (mut reopened, _) = open();
        assert_eq!(reopened.inventory.store().get(&second), Some(vec![1]));
        assert!(reopened.fires.flames.contains_key(&at));
        assert!(reopened.inventory.items_in(&id(real_crate)).is_err());
        let region = reopened
            .region_chunk(chunk_at.0, chunk_at.1, &terrain)
            .unwrap();
        assert_eq!(&region[8..], &after[8..]);
        reopened.world_age = start + 1.0;
        reopened.tick_fires(0);
        assert!(!reopened.fires.flames.contains_key(&at));
        assert!(!reopened.brush_fire_allowed(at, false, false));
        let dynamic = reopened.dynamic_chunk_objects(chunk_at.0, chunk_at.1, &terrain);
        let burnt = reopened.burnt_chunk_squares(chunk_at.0, chunk_at.1);
        assert_eq!(
            burnt,
            [(at.0.rem_euclid(8) as u8, at.1.rem_euclid(8) as u8, 0)]
        );
        let raw = nec_world::ChunkLookup::Chunk(terrain);
        let (blob, _) =
            data.chunk_blob_with_dynamic(chunk_at, &raw, &[], &[], &[], &dynamic, &[], &burnt);
        let squares = nec_proto::chunk::map_object_classes(&blob).unwrap();
        let burned = squares
            .iter()
            .find(|row| (row.0, row.1, row.2) == burnt[0])
            .unwrap();
        assert_eq!(burned.3[real_crate], (0, rubble, false));
        assert_eq!(burned.3[built_crate], (0, rubble, false));
        assert_eq!(burned.3.len(), site.sprites.len() + 2);
        drop(reopened);
        let (mut final_reload, fail) = open();
        assert!(final_reload.fires.flames.is_empty());
        assert!(final_reload.inventory.items_in(&id(real_crate)).is_err());
        assert!(final_reload.inventory.items_in(&id(built_crate)).is_err());
        assert_eq!(final_reload.objects_on_site(at).len(), 2);
        final_reload.inventory.player_joined(1, "fire-test", 0);
        final_reload.positions.insert(1, (x + 5.5, y, 0.0));
        assert!(final_reload.ash_job(1, at, real_crate as i16).is_err());
        final_reload.positions.insert(1, (x + 0.5, y + 0.5, 0.0));
        assert!(final_reload.ash_job(1, at, 0).is_err());
        let built = final_reload.ash_job(1, at, built_crate as i16).unwrap();
        let authored = final_reload.ash_job(1, at, real_crate as i16).unwrap();
        fail();
        assert!(final_reload.finish_ash_removal(1, authored.clone()).is_err());
        assert_eq!(final_reload.site(at).unwrap().sprites[real_crate], rubble);
        assert!(final_reload.outbox.iter().all(|m| m.kind != PacketType::RemoveItemFromSquare));
        final_reload.finish_ash_removal(1, authored.clone()).unwrap();
        assert!(final_reload.finish_ash_removal(1, authored).is_err());
        // The shifted index may now name another pile. Never remove that neighbor.
        assert!(final_reload.finish_ash_removal(1, built).is_err());
        let built = final_reload.ash_job(1, at, (built_crate - 1) as i16).unwrap();
        fail();
        assert!(final_reload.finish_ash_removal(1, built.clone()).is_err());
        assert_eq!(final_reload.objects_on_site(at).len(), 2);
        final_reload.finish_ash_removal(1, built).unwrap();
        drop(final_reload);
        let fresh = nec_game::GameData::load(&media, "Muldraugh, KY").unwrap();
        let mut restored = Game::new(fresh.inventory(Box::new(SqliteStore::open(&save).unwrap()), 81));
        restored.set_world(fresh.world.clone());
        restored.load_topology(Some(&media)).unwrap();
        restored.load_fires("FireSpread=false").unwrap();
        assert_eq!(restored.site(at).unwrap().sprites.len(), built_crate - 1);
        assert_eq!(restored.objects_on_site(at).len(), 1);
        assert!(restored.objects_on_site(at).iter().all(|row| row.id != 1));
        drop(restored);
        std::fs::remove_file(save).unwrap();
    }
}
