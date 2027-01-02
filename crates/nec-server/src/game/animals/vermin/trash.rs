//! First-load trash encounters (IsoChunk.addRatsAfterLoading). This runs
//! independently of corpse attraction and of the zombie population multiplier.
use super::super::{idle::Idle, AnimalChange};
use super::{adjacent, odds, At, ContainerId, Game, ItemEdit, PacketType, Rng};
use nec_persist::{Key, StoreWrite};
use std::collections::{HashMap, HashSet};
use std::io;

#[derive(Default)]
struct Encounter {
    animals: Vec<(AnimalChange, Idle)>,
    items: Vec<ItemEdit>,
    offsets: HashMap<i32, (f32, f32, f32)>,
    writes: Vec<StoreWrite>,
}

fn rodent_kind(mice: bool, female: bool) -> &'static str {
    match (mice, female) {
        (true, true) => "mousefemale",
        (true, false) => "mouse",
        (false, true) => "ratfemale",
        (false, false) => "rat",
    }
}

impl Encounter {
    fn animal(
        &mut self,
        game: &mut Game,
        at: At,
        kind: &str,
        breed: &str,
        rng: &mut Rng,
        idle: Idle,
    ) -> io::Result<()> {
        let id = game
            .animals
            .next
            .checked_add(self.animals.len() as i16 + 1)
            .ok_or_else(|| io::Error::other("animal IDs exhausted"))?;
        let (record, _, _) = game
            .random_animal_record(id, at, kind, breed, rng)
            .map_err(io::Error::other)?;
        let change = game
            .prepare_animal_change(id, record, &mut self.writes)
            .map_err(io::Error::other)?;
        self.animals.push((change, idle));
        Ok(())
    }

    fn dung(&mut self, game: &mut Game, dest: At, slot: Option<i16>, name: &str, rng: &mut Rng) {
        let (x, y, z) = dest;
        // Only ItemSpawner on the floor consults RemoveStoryLoot. The bin
        // receives direct inserts before ordinary container exploration.
        if slot.is_none() && !game.inventory.story_item_allowed(&game.sandbox, name) {
            return;
        }
        let Some(reg) = game.inventory.catalog().lookup(name) else {
            return;
        };
        let id = game.inventory.allocate_container_id();
        let Some(item) = game.inventory.build_item(reg, id) else {
            return;
        };
        let (container, offset) = if let Some(index) = slot {
            (
                ContainerId::ObjectContainer {
                    x,
                    y,
                    z: z as i8,
                    index,
                    container_index: 0,
                },
                (0., 0., 0.),
            )
        } else {
            let mut draw = || 0.2 + rng.below(6000) as f32 / 10_000.;
            (
                ContainerId::Floor {
                    x,
                    y,
                    z: z as i8,
                    squares: vec![],
                },
                (draw(), draw(), 0.),
            )
        };
        self.offsets.insert(id, offset);
        self.items.push(ItemEdit {
            container,
            remove: None,
            insert: Some(item),
        });
    }

    fn commit(mut self, game: &mut Game, marker: String) -> io::Result<()> {
        // A failed save must not publish the group, spend the first visit or
        // leave its trash in the world. The final ID is the chunk high water.
        if let Some((last, _)) = self.animals.last() {
            let cursor = Key::Meta(super::super::STATE.to_owned());
            self.writes.retain(|w| w.key != cursor);
            self.writes
                .push(StoreWrite::put(cursor, last.id.to_be_bytes().to_vec()));
        }
        self.writes
            .push(StoreWrite::put(Key::Meta(marker), vec![1]));
        game.inventory
            .commit_story_batch(&self.items, self.writes, &self.offsets)
            .map_err(|e| io::Error::other(format!("trash encounter: {e:?}")))?;
        for (change, idle) in self.animals {
            game.animals.idle.insert(change.id, idle);
            game.install_animal_change(change);
            game.animals.next_relevance = 0;
        }
        // A draw on the other side of a chunk boundary can be visible already.
        for edit in self.items {
            let ContainerId::Floor { x, y, z, .. } = edit.container else {
                continue;
            };
            let pos = (x, y, i32::from(z));
            if !game.has_streamed_recipient(pos) {
                continue;
            }
            let Some(item) = edit.insert else { continue };
            let Some(base) = game.inventory.ground_objects(x, y, pos.2) else {
                continue;
            };
            let container = ContainerId::Floor {
                x,
                y,
                z,
                squares: vec![],
            };
            let Ok(saved) = game.inventory.items_in(&container) else {
                continue;
            };
            if let Some(index) = saved.iter().position(|i| i.id() == item.id()) {
                let body = crate::game::ground_add_packet(
                    game.inventory.world_hours(),
                    x,
                    y,
                    pos.2,
                    (base + index) as i32,
                    self.offsets[&item.id()],
                    saved[index].clone(),
                );
                game.announce_streamed_floor_item(pos, PacketType::AddItemToMap, body);
            }
        }
        Ok(())
    }
}

impl Game {
    pub(crate) fn prepare_trash_vermin(
        &mut self,
        wx: i32,
        wy: i32,
        chunk: &nec_world::Chunk,
    ) -> io::Result<()> {
        if self.animals.species.is_empty() || !self.chunk_needs_zombies(wx, wy) {
            return Ok(());
        }
        let Some(world) = self.map.clone() else {
            return Ok(());
        };
        let tiles = world.tiles();
        let mut sites = Vec::new();
        for sq in &chunk.squares {
            let mut trash = false;
            let mut slot = None;
            for (i, &id) in sq.sprites.iter().enumerate() {
                if tiles.containers_of(id).is_some_and(|c| c.is_trash_can) {
                    slot = Some(i as i16);
                    trash = true;
                    break;
                }
                trash |= tiles
                    .sheet_of(id)
                    .is_some_and(|(sheet, _)| sheet.contains("trash"));
            }
            if trash {
                sites.push((
                    (wx * 8 + i32::from(sq.x), wy * 8 + i32::from(sq.y), sq.z),
                    sq.room.is_none(),
                    slot,
                    tiles.supports_standing(&sq.sprites),
                ));
            }
        }
        if sites.is_empty() {
            return Ok(());
        }
        let marker = format!("story:trash-vermin:{wx}:{wy}");
        if self.inventory.store().try_meta(&marker)?.is_some() {
            return Ok(());
        }
        let mut encounter = Encounter::default();
        let index = self.sandbox.current_rat_index(self.world_age);
        if index > 0 {
            sites.sort_by_key(|&((x, y, z), ..)| (z, x, y));
            let mut rng = Rng::new(
                self.inventory.world_seed()
                    ^ 0x74726173682d7631
                    ^ (u64::from(wx as u32) << 32)
                    ^ u64::from(wy as u32),
            );
            for (at, outside, bin, solid) in sites {
                if !solid
                    || (outside && at.2 != 0)
                    || self.water_tile(at)
                    || self.vehicle_intersects_square(at)
                {
                    continue;
                }
                self.trash_square(&mut encounter, at, outside, bin, index, &mut rng)?;
            }
        }
        encounter.commit(self, marker)
    }

    fn trash_square(
        &mut self,
        out: &mut Encounter,
        at: At,
        outside: bool,
        bin: Option<i16>,
        index: u32,
        rng: &mut Rng,
    ) -> io::Result<()> {
        let (poor, rich, university) = self.vermin_neighborhood(at);
        let (chance, max) = odds(index, poor, rich);
        let mut used = HashSet::new();
        if rng.below(if at.2 < 0 { chance / 2 } else { chance }) >= index {
            if outside && rng.below(600) < index && self.vermin_free(at) {
                let kind = if rng.below(2) == 0 {
                    "raccoonboar"
                } else {
                    "raccoonsow"
                };
                let idle = self.trash_idle(at, at, rng, &mut used);
                out.animal(self, at, kind, "grey", rng, idle)?;
            }
            return Ok(());
        }
        let mice = !outside && rng.below(3) == 0;
        let count = 1 + rng.below(max - 1);
        let breed = if self.vermin_lab(at, university) && rng.below(3) != 0 {
            "white"
        } else if mice {
            "deer"
        } else {
            "grey"
        };
        if self.vermin_free(at) {
            let kind = rodent_kind(mice, rng.below(2) == 0);
            let idle = self.trash_idle(at, at, rng, &mut used);
            out.animal(self, at, kind, breed, rng, idle)?;
        }
        // Stock only randomizes the center animal's sex. Adjacent draws
        // keep the base kind, and failed draws are not replaced.
        for _ in 0..count {
            let dest = adjacent(at, rng);
            if !used.contains(&dest) && self.vermin_free(dest) {
                let idle = self.trash_idle(at, dest, rng, &mut used);
                out.animal(self, dest, rodent_kind(mice, false), breed, rng, idle)?;
            }
        }
        let dung = if mice {
            "Base.Dung_Mouse"
        } else {
            "Base.Dung_Rat"
        };
        for _ in 0..rng.below(max) {
            let dest = adjacent(at, rng);
            if self.vermin_free(dest) {
                out.dung(self, dest, None, dung, rng);
            }
        }
        if let Some(slot) = bin {
            for _ in 0..rng.below(max) {
                out.dung(self, at, Some(slot), dung, rng);
            }
        }
        Ok(())
    }

    fn trash_idle(&self, origin: At, at: At, rng: &mut Rng, used: &mut HashSet<At>) -> Idle {
        let to = adjacent(origin, rng);
        if rng.below(3) == 0 {
            return Idle::ready_to_wander(self.world_age);
        }
        let mut idle = Idle::default();
        if !used.contains(&to)
            && self.vermin_free(to)
            && self.zombie_sight_checker(at)(to)
            && self.animal_topology_obstacle(at, to).is_none()
        {
            idle.destination = Some((to.0, to.1));
        } else if at != origin {
            used.insert(at);
        }
        idle
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::game::animals::AnimalRules;
    use nec_game::{fixtures::store_with_failure_injection, GameData};
    use std::path::Path;

    #[test]
    fn first_load_roll_and_all_records_retry_together_and_never_reroll() {
        let media = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
        let data = GameData::load(&media, "Muldraugh, KY").unwrap();
        let (store, fail) = store_with_failure_injection(Box::new(nec_persist::MemoryStore::new()));
        // Use the ordinary Muldraugh bin. Pick an input seed which exercises
        // both floor and bin without hardcoding the simulation's outcome.
        let (x, y) = (10612, 9472);
        let (wx, wy) = (x / 8, y / 8);
        let mut chunk = data.world.chunk(wx, wy).unwrap();
        chunk
            .squares
            .retain(|sq| sq.z == 0 && i32::from(sq.x) == x % 8 && i32::from(sq.y) == y % 8);
        let sq = &chunk.squares[0];
        assert!(
            data.world
                .tiles()
                .containers_of(sq.sprites[1])
                .unwrap()
                .is_trash_can
        );
        let id = ContainerId::ObjectContainer {
            x,
            y,
            z: 0,
            index: 1,
            container_index: 0,
        };
        let marker = format!("story:trash-vermin:{wx}:{wy}");
        let mut game = Game::new(data.inventory(store, 523));
        game.set_world(data.world.clone());
        game.load_animals(Some(&media), "Muldraugh, KY", AnimalRules::default())
            .unwrap();
        let mut options = data.population.sandbox.clone();
        options.maximum_rat_index = 50;
        options.days_until_maximum_rat_index = 0;
        game.set_sandbox(options.clone());
        let mut chosen = None;
        for seed in 0..1000 {
            let mut out = Encounter::default();
            game.trash_square(&mut out, (x, y, 0), false, Some(1), 50, &mut Rng::new(seed))
                .unwrap();
            if out.animals.len() > 1
                && out.items.iter().any(|e| e.container == id)
                && out
                    .items
                    .iter()
                    .any(|e| matches!(e.container, ContainerId::Floor { .. }))
            {
                chosen = Some(seed);
                break;
            }
        }
        let seed = chosen.expect("bin and floor positive control");
        let stage = |game: &mut Game| {
            let mut out = Encounter::default();
            game.trash_square(&mut out, (x, y, 0), false, Some(1), 50, &mut Rng::new(seed))
                .unwrap();
            out
        };
        let out = stage(&mut game);
        let count = out.animals.len();
        let floors: Vec<_> = out
            .items
            .iter()
            .filter_map(|e| {
                matches!(e.container, ContainerId::Floor { .. }).then_some(e.container.clone())
            })
            .collect();
        fail();
        assert!(out.commit(&mut game, marker.clone()).is_err());
        assert_eq!(game.animals.next, 0);
        assert!(game.animals.records.is_empty());
        assert!(game.inventory.store().meta(&marker).is_none());
        assert!(game.inventory.items_in(&id).unwrap().is_empty());
        for floor in &floors {
            assert!(game.inventory.items_in(floor).unwrap().is_empty());
        }
        let out = stage(&mut game);
        out.commit(&mut game, marker.clone()).unwrap();
        assert_eq!(game.animals.next as usize, count);
        let ids = game.inventory.items_in(&id).unwrap();
        assert!(!ids.is_empty());
        assert!(!game.inventory.is_explored(&id).unwrap());
        for floor in &floors {
            assert!(!game.inventory.items_in(floor).unwrap().is_empty());
        }
        assert!(game
            .inventory
            .open_container(&id)
            .unwrap()
            .starts_with(&ids));
        let opened = game.inventory.items_in(&id).unwrap();
        let mut cold = Game::new(game.inventory);
        cold.set_world(data.world.clone());
        cold.load_animals(Some(&media), "Muldraugh, KY", AnimalRules::default())
            .unwrap();
        cold.set_sandbox(options.clone());
        cold.prepare_trash_vermin(wx, wy, &chunk).unwrap();
        assert_eq!(cold.animals.records.len(), count);
        assert_eq!(cold.animals.next as usize, count);
        assert_eq!(cold.inventory.items_in(&id).unwrap(), opened);
        assert!(cold.inventory.store().meta(&marker).is_some());
        // A disabled first visit still consumes the opportunity.
        let mut disabled =
            Game::new(data.inventory(Box::new(nec_persist::MemoryStore::new()), 523));
        disabled.set_world(data.world.clone());
        disabled
            .load_animals(Some(&media), "Muldraugh, KY", AnimalRules::default())
            .unwrap();
        options.maximum_rat_index = 0;
        disabled.set_sandbox(options.clone());
        disabled.prepare_trash_vermin(wx, wy, &chunk).unwrap();
        assert!(disabled.inventory.store().meta(&marker).is_some());
        options.maximum_rat_index = 50;
        disabled.set_sandbox(options);
        disabled.prepare_trash_vermin(wx, wy, &chunk).unwrap();
        assert!(disabled.animals.records.is_empty());
    }

    #[test]
    fn trash_first_load_filters_floor_only_and_uses_installed_species() {
        let media = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
        let data = GameData::load(&media, "Muldraugh, KY").unwrap();
        let mut game = Game::new(data.inventory(Box::new(nec_persist::MemoryStore::new()), 425));
        game.set_world(data.world.clone());
        game.load_animals(Some(&media), "Muldraugh, KY", AnimalRules::default())
            .unwrap();
        let mut options = data.population.sandbox.clone();
        options.remove_story_loot = true;
        options.loot_item_removal_list = "Dung_Rat, Base.Dung_Mouse".into();
        game.set_sandbox(options);
        let mut species = HashSet::new();
        let mut nested = HashSet::new();
        for outside in [false, true] {
            for seed in 0..400 {
                let mut out = Encounter::default();
                game.trash_square(
                    &mut out,
                    (10636, 9468, 0),
                    outside,
                    Some(1),
                    50,
                    &mut Rng::new(seed),
                )
                .unwrap();
                for (change, _) in out.animals {
                    assert!(!change.record.genome.is_empty(), "{}", change.record.kind);
                    let kind = change.record.kind;
                    assert!(!outside || !kind.starts_with("mouse"));
                    assert!(outside || !kind.starts_with("raccoon"));
                    species.insert(kind);
                }
                for e in out.items {
                    assert!(matches!(e.container, ContainerId::ObjectContainer { .. }));
                    nested.insert(e.insert.unwrap().registry_id());
                }
            }
        }
        for kind in [
            "mouse",
            "mousefemale",
            "rat",
            "ratfemale",
            "raccoonboar",
            "raccoonsow",
        ] {
            assert!(species.contains(kind), "{kind} {species:?}");
        }
        for kind in ["Base.Dung_Rat", "Base.Dung_Mouse"] {
            assert!(nested.contains(&game.inventory.catalog().lookup(kind).unwrap()));
        }
    }
}
