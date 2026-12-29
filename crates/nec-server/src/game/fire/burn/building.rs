//! IsoGridSquare.Burn(false) for generated houses, before chunk publication.
//! The story has no active flame and never starts secondary fires.
use super::*;
use nec_game::loot::Rng;
use nec_world::WorldMap;

fn protected(tiles: &TileTable, sprite: i32) -> bool {
    tiles.is_water_tile(sprite)
        || tiles
            .fire_properties(sprite)
            .is_some_and(|p| p.burnt || p.requirement >= IMMUNE_REQUIREMENT)
}

fn removed(tiles: &TileTable, sprite: i32) -> bool {
    let fire = tiles.fire_properties(sprite);
    if protected(tiles, sprite) || fire.is_some_and(|p| p.burnt_sprite.is_some()) {
        return false;
    }
    matches!(
        tiles.class_of(sprite),
        Some(ObjectClass::Door(_) | ObjectClass::Window(_) | ObjectClass::Curtain { .. })
    ) || fire.is_some_and(|p| {
        p.signal
            || (p.attached
                && !p.rubble
                && p.wall_burnt.is_none()
                && !p.interior_floor
                && tiles.containers_of(sprite).is_none())
    })
}

pub(super) fn burnt_tile(tiles: &TileTable, sprite: i32, rng: &mut Rng) -> Option<i32> {
    if protected(tiles, sprite) || removed(tiles, sprite) {
        return None;
    }
    let fire = tiles.fire_properties(sprite);
    if let Some(name) = fire.and_then(|p| p.burnt_sprite.as_deref()) {
        return tiles.sprite_id(name);
    }
    if matches!(tiles.class_of(sprite), Some(ObjectClass::Tree(_))) {
        return tiles.sprite_id(&format!("fencing_burnt_01_{}", 16 + rng.below(4)));
    }
    let (sheet, index) = tiles.sheet_of(sprite)?;
    if sheet.starts_with("walls_exterior_roofs_") {
        return tiles.sprite_id(&format!("walls_burnt_roofs_01_{index}"));
    }
    if let Some(wall) = fire.and_then(|p| p.wall_burnt) {
        return tiles.sprite_id(&format!(
            "walls_burnt_01_{}",
            u32::from(wall) + 4 * rng.below(2)
        ));
    }
    if fire.is_some_and(|p| p.interior_floor) {
        return tiles.sprite_id("floors_burnt_01_0");
    }
    if tiles.containers_of(sprite).is_some() || fire.is_some_and(|p| p.rubble) {
        return tiles.sprite_id(RUBBLE);
    }
    if sheet.starts_with("roofs_") && !sheet.starts_with("roofs_accents") {
        return tiles.sprite_id(&format!("roofs_burnt_01_{index}"));
    }
    if let Some(fence) = fire.and_then(|p| p.fence_burnt) {
        return tiles.sprite_id(&format!("fencing_burnt_01_{fence}"));
    }
    if tiles
        .moveable_by_id(sprite)
        .is_some_and(|t| t.grid.is_some())
    {
        return tiles.sprite_id(RUBBLE);
    }
    None
}

impl Game {
    pub(in crate::game) fn burn_building_story(
        &mut self,
        world: &WorldMap,
        (a, b, c, d): (i32, i32, i32, i32),
        chance: u32,
        rng: &mut Rng,
        mut records: Vec<StoreWrite>,
    ) -> io::Result<()> {
        let mut sites = Vec::new();
        for cx in (a - 1).div_euclid(8)..=(c + 1).div_euclid(8) {
            for cy in (b - 1).div_euclid(8)..=(d + 1).div_euclid(8) {
                let Some(chunk) = world.chunk(cx, cy) else {
                    continue;
                };
                for sq in &chunk.squares {
                    let x = cx * 8 + i32::from(sq.x);
                    let y = cy * 8 + i32::from(sq.y);
                    if (a - 1..=c + 1).contains(&x)
                        && (b - 1..=d + 1).contains(&y)
                        && (-32..31).contains(&sq.z)
                    {
                        sites.push((x, y, sq.z));
                    }
                }
            }
        }
        sites.sort_unstable();
        let mut dynamic = Vec::new();
        let mut destroyed = HashSet::new();
        let mut changes = Vec::new();
        let mut removals = Vec::new();
        world.with_square_reads(|| -> io::Result<()> {
            for at in sites {
                if rng.below(100) >= chance
                    || !self.fire_policy_allows(at.0, at.1)
                    || self.fires.burnt.contains_key(&at)
                {
                    continue;
                }
                let Some(site) = self.site(at) else { continue };
                for (i, &sprite) in site.sprites.iter().enumerate().rev() {
                    if removed(world.tiles(), sprite) {
                        let removal = self
                            .stage_authored_removal(
                                at,
                                i as i16,
                                site.legacy_object_index(i),
                                sprite,
                                &site.sprites,
                            )
                            .map_err(|e| io::Error::other(format!("burnt fixture: {e:?}")))?;
                        records.extend(removal.writes);
                        removals.push((at, i as i16, removal.object, removal.laundry));
                    }
                }
                let mut rows = self.objects_on_site(at);
                let had_rows = !rows.is_empty();
                let mut change = self
                    .stage_burn(at, &mut rows, None, Some(rng), &mut records, &mut destroyed)
                    .map_err(io::Error::other)?;
                change.fuel_power = 0;
                changes.push(change);
                if had_rows {
                    dynamic.push((at, rows))
                }
            }
            Ok(())
        })?;
        self.commit_burn_topology(dynamic, &destroyed, records)
            .map_err(io::Error::other)?;
        // Burn records use authored indices. Publish replacements before shifting
        // live slots, then remove objects in descending order within each square.
        for change in changes {
            // New viewers receive the final layout in the chunk. A delta
            // against its old indices is valid only on a retained baseline.
            self.publish_burn(change, Self::announce_streamed_floor_item);
        }
        for (at, index, object, laundry) in removals {
            self.finish_authored_removal(object, laundry);
            self.announce_streamed_floor_item(
                at,
                PacketType::RemoveItemFromSquare,
                nec_proto::inventory::encode_remove_item_from_square(at.0, at.1, at.2 as i8, index),
            );
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::game::{special_buildings::Story, stashes::visit};
    use nec_game::fixtures::store_with_failure_injection;
    use nec_persist::SqliteStore;

    fn snapshot(game: &Game) -> BTreeMap<At, (Vec<i32>, BTreeMap<usize, i32>)> {
        game.fires
            .burnt
            .iter()
            .map(|(&at, sq)| {
                let site = game.site(at).unwrap();
                assert!(sq.sprites.keys().all(|i| *i < site.sprites.len()));
                (at, (site.sprites, sq.sprites.clone()))
            })
            .collect()
    }
    #[test]
    fn disabled_fire_still_retires_eligible_house_but_oversize_is_untouched() {
        let media = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
        let data = nec_game::GameData::load(&media, "Muldraugh, KY").unwrap();
        let world = &data.world;
        let mut game =
            Game::new(data.inventory(Box::new(nec_persist::MemoryStore::new()), 52649515));
        game.set_world(world.clone());
        game.set_zombie_seed(52649515);
        game.sandbox.survivor_house_chance = 7;
        game.sandbox.maximum_looted = 0;
        game.positions.insert(1, (7898., 11453., 0.));
        game.setup_m7_options("NoFire=true", None, None).unwrap();
        let id = world.building_id_at(7918, 11453, 0).unwrap();
        let bounds = world.building_bounds(id).unwrap();
        let mut rooms = world.building_rooms(id);
        rooms.retain(|(_, room)| !room.name.eq_ignore_ascii_case("emptyoutside"));
        rooms.resize(21, rooms[0].clone());
        game.prepare_special_building(world, id, &rooms, bounds, "oversize")
            .unwrap();
        assert!(game.inventory.store().meta(&visit(id)).is_none());
        rooms.pop();
        game.prepare_special_building(world, id, &rooms, bounds, "at-limit")
            .unwrap();
        assert_eq!(game.inventory.store().meta(&visit(id)).unwrap(), [1]);
        assert!(game.fires.burnt.is_empty());
    }

    #[test]
    fn burnt_house_preserves_object_indices_and_reopens_without_flames() {
        let media = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
        let save = std::env::temp_dir().join(format!(
            "necrod-burnthouse-{}-{}.db",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let open = || {
            let data = nec_game::GameData::load(&media, "Muldraugh, KY").unwrap();
            let (store, fail) =
                store_with_failure_injection(Box::new(SqliteStore::open(&save).unwrap()));
            let mut game = Game::new(data.inventory(store, 52649515));
            game.set_world(data.world.clone());
            game.set_zombie_seed(52649515);
            game.sandbox.survivor_house_chance = 7;
            game.sandbox.maximum_looted = 0;
            game.load_topology(None).unwrap();
            game.load_fires("FireSpread=false").unwrap();
            game.positions.insert(1, (7898., 11453., 0.));
            (game, fail, data.world)
        };
        let (mut game, fail, world) = open();
        let at = (7918, 11453, 0);
        let id = world.building_id_at(at.0, at.1, at.2).unwrap();
        assert_eq!(game.house_roll(id).0, Story::Burnt);
        let rooms = world.building_rooms(id);
        let bounds = world.building_bounds(id).unwrap();
        let marker = format!("story:trashed:{}:{}:{}", id.cell.0, id.cell.1, id.index);
        let originals = |g: &Game| {
            let mut n = 0;
            for x in bounds.0 - 1..=bounds.2 + 1 {
                for y in bounds.1 - 1..=bounds.3 + 1 {
                    if let Some(s) = g.site((x, y, 0)) {
                        n += s
                            .sprites
                            .iter()
                            .filter(|&&tile| {
                                matches!(
                                    world.tiles().class_of(tile),
                                    Some(ObjectClass::Door(_) | ObjectClass::Window(_))
                                )
                            })
                            .count();
                    }
                }
            }
            n
        };
        let n = originals(&game);
        game.positions.insert(2, (7898., 11453., 0.));
        // Both peers saw the original chunk. Only peer 1 re-requested it.
        game.animal_chunk(1, at.0 / 8, at.1 / 8);
        game.animal_chunk(2, at.0 / 8, at.1 / 8);
        game.begin_chunk_baseline(1, at.0 / 8, at.1 / 8);
        game.outbox.clear();
        fail();
        assert!(game
            .prepare_special_building(&world, id, &rooms, bounds, &marker)
            .is_err());
        assert_eq!(n, originals(&game));
        assert!(game.fires.burnt.is_empty());
        assert!(game.inventory.store().meta(&marker).is_none());
        game.prepare_trashed_building(id, at).unwrap();
        assert!(game.fires.flames.is_empty());
        assert_eq!(game.inventory.store().meta(&visit(id)).unwrap(), [1]);
        assert_eq!(
            game.inventory
                .store()
                .get(&Game::building_alarm_key(id))
                .unwrap(),
            [1]
        );
        assert!(originals(&game) < n);
        let updates: Vec<_> = game
            .outbox
            .iter()
            .filter(|p| {
                matches!(
                    p.kind,
                    PacketType::ObjectChange | PacketType::RemoveItemFromSquare
                )
            })
            .collect();
        assert!(updates.iter().any(|p| p.kind == PacketType::ObjectChange));
        assert!(updates
            .iter()
            .all(|p| matches!(p.target, Target::Player(2))));
        game.animal_chunk(1, at.0 / 8, at.1 / 8);
        game.outbox.clear();
        game.announce_streamed_floor_item(at, PacketType::ObjectChange, Vec::new());
        assert_eq!(game.outbox.len(), 2);
        let state = snapshot(&game);
        assert!(state.len() > 100);
        drop(game);
        let (mut fresh, _, _) = open();
        assert_eq!(snapshot(&fresh), state);
        fresh.prepare_trashed_building(id, at).unwrap();
        assert_eq!(snapshot(&fresh), state);
        drop(fresh);
        std::fs::remove_file(save).unwrap();
    }
}
