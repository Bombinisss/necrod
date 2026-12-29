//! RandomizedBuildingBase chooses once, then validates only the selected entry.
pub(in crate::game) mod survivors;
use super::{building_keys::room_visit, stashes::visit, Game};
use nec_game::{inventory::ItemEdit, loot::Rng};
use nec_persist::{Key, StoreWrite};
use nec_proto::inventory::ContainerId;
use nec_world::{BuildingId, Room, WorldMap};
use std::io;

#[derive(Debug, PartialEq, Eq, Clone, Copy)]
pub(super) enum Story {
    Disabled,
    Basic,
    Safehouse,
    Burnt,
    Other,
    Looted,
    Fireman,
    Corpses,
    Shop,
    StoreSiege,
    PoliceSiege,
    Bank,
    Trashed,
}

// Stable registration order in place of Java HashMap iteration. Keep all
// weights, including entries whose building-specific pass is still pending.
const WEIGHTS: [(Story, u32); 10] = [
    (Story::Safehouse, 10),
    (Story::Burnt, 3),
    (Story::Other, 1),
    (Story::Looted, 10),
    (Story::Fireman, 2),
    (Story::Corpses, 3),
    (Story::Shop, 2),
    (Story::StoreSiege, 10),
    (Story::PoliceSiege, 5),
    (Story::Bank, 10),
];
fn pick(mut roll: u32) -> Story {
    for (story, weight) in WEIGHTS {
        if roll < weight {
            return story;
        }
        roll -= weight;
    }
    Story::Trashed
}

impl Game {
    pub(super) fn house_roll(&mut self, id: BuildingId) -> (Story, Rng) {
        let mut rng = Rng::new(
            self.zombie_seed
                ^ 0x72626261736963
                ^ (id.cell.0 as u64).rotate_left(17)
                ^ (id.cell.1 as u64).rotate_left(42)
                ^ (id.index as u64).wrapping_mul(0x9e37_79b9_7f4a_7c15),
        );
        let option = self.sandbox.survivor_house_chance;
        if option == 1 {
            return (Story::Disabled, rng);
        }
        if option != 7 && rng.below(100) > [0, 0, 5, 10, 15, 20, 30][option as usize] {
            return (Story::Basic, rng);
        }
        let extra = *self
            .trashed_story_weight
            .get_or_insert_with(|| self.sandbox.looted_chance(self.world_age, false));
        let total = WEIGHTS.iter().map(|(_, n)| n).sum::<u32>() + extra;
        (pick(rng.below(total)), rng)
    }

    pub(super) fn prepare_special_building(
        &mut self,
        world: &WorldMap,
        id: BuildingId,
        rooms: &[(usize, Room)],
        bounds: (i32, i32, i32, i32),
        marker: &str,
    ) -> io::Result<()> {
        let (story, mut rng) = self.house_roll(id);
        if story == Story::Basic {
            if !self.loaded_before_join(rooms)
                && !self.is_stash_building(world, bounds)?
                && self.basic_house(world, id)?
            {
                return self.basic_floor_story(world, id, rooms, bounds, marker, &mut rng);
            }
            return self.inventory.store_mut().set_meta(marker, &[0]);
        }
        if story == Story::Shop {
            // ChunkLoaded validates an always-do entry again when the weighted
            // draw chooses it. Both passes share the same persistent scene.
            self.shop_pass(world, id, rooms, bounds, 0x6a63)?;
            return self.inventory.store_mut().set_meta(marker, &[0]);
        }
        let interior = || {
            rooms
                .iter()
                .filter(|(_, r)| !r.name.eq_ignore_ascii_case("emptyoutside"))
        };
        let has = |name| interior().any(|(_, r)| r.name == name);
        let residential = !matches!(story, Story::Bank | Story::StoreSiege | Story::PoliceSiege);
        let limit = match story {
            Story::StoreSiege if has("gunstore") => 20,
            Story::PoliceSiege if has("policestorage") => 30,
            Story::Bank if has("bank") => 500,
            Story::Other => 10,
            Story::Safehouse if !has("empty") && !has("derelict") => 20,
            Story::Burnt | Story::Corpses | Story::Fireman => 20,
            Story::Looted if self.sandbox.looted_chance(self.world_age, false) > 0 => {
                usize::from(self.sandbox.maximum_looted_building_rooms)
            }
            _ => return self.inventory.store_mut().set_meta(marker, &[0]),
        };
        if interior().count() > limit
            || (residential
                && (!has("bedroom") || !has("bathroom") || !(has("kitchen") || has("livingroom"))))
            || self.loaded_before_join(rooms)
            || self.is_registered_spawn_building(id)
            || (residential
                && self.positions.values().any(|&(x, y, z)| {
                    world.building_id_at(x.floor() as i32, y.floor() as i32, z.floor() as i32)
                        == Some(id)
                }))
            || (residential && self.is_stash_building(world, bounds)?)
            || interior().any(|(i, _)| {
                self.inventory
                    .store()
                    .meta(&room_visit(id.cell, *i))
                    .is_some()
            })
        {
            return self.inventory.store_mut().set_meta(marker, &[0]);
        }
        if matches!(story, Story::StoreSiege | Story::PoliceSiege) {
            return self.barricaded_story(world, id, rooms, bounds, marker, story, &mut rng);
        }
        if story == Story::Bank {
            let room = interior().find(|(_, r)| r.name == "bank").unwrap();
            return self.bank_story(world, id, &room.1, marker, &mut rng);
        }
        let decision = if story == Story::Fireman {
            self.fire_crew_decision(world, id, rng.next_u64())?
        } else if story == Story::Corpses {
            self.burnt_body_decision(rng.next_u64())?
        } else {
            vec![0]
        };
        let mut records = vec![StoreWrite::put(Self::building_alarm_key(id), vec![1])];
        if story != Story::Safehouse {
            records.push(StoreWrite::put(
                Key::Meta(marker.to_owned()),
                decision.clone(),
            ));
        }
        for (i, _) in interior() {
            records.push(StoreWrite::put(Key::Meta(room_visit(id.cell, *i)), vec![1]));
        }
        if story == Story::Looted {
            return self.loot_house(world, rooms, bounds, records, &mut rng);
        }
        records.push(StoreWrite::put(Key::Meta(visit(id)), vec![1]));
        if story == Story::Safehouse {
            return self.random_safehouse(world, id, rooms, bounds, marker, records, &mut rng);
        }
        if matches!(story, Story::Burnt | Story::Corpses | Story::Fireman) {
            let chance = match story {
                Story::Fireman => 70,
                Story::Burnt => 90,
                _ => 60,
            };
            self.burn_building_story(world, bounds, chance, &mut rng, records)?;
            return self.finish_story_bodies(id, marker, &decision);
        }
        let (a, b, c, d) = bounds;
        let mut sites = Vec::new();
        // RBOther includes other floors and the one-square perimeter.
        for cx in (a - 1).div_euclid(8)..=(c + 1).div_euclid(8) {
            for cy in (b - 1).div_euclid(8)..=(d + 1).div_euclid(8) {
                let Some(chunk) = world.chunk(cx, cy) else {
                    continue;
                };
                for sq in &chunk.squares {
                    let x = cx * 8 + i32::from(sq.x);
                    let y = cy * 8 + i32::from(sq.y);
                    if !(a - 1..=c + 1).contains(&x)
                        || !(b - 1..=d + 1).contains(&y)
                        || !(-32..31).contains(&sq.z)
                    {
                        continue;
                    }
                    for (i, &sprite) in sq.sprites.iter().enumerate() {
                        if world
                            .tiles()
                            .containers_of(sprite)
                            .is_some_and(|s| s.primary.is_some() || s.freezer)
                        {
                            sites.push((x, y, sq.z, i as i16));
                        }
                    }
                }
            }
        }
        sites.sort_unstable();
        let last = self.last_story_cell(rooms);
        let earlier: Vec<_> = sites
            .iter()
            .copied()
            .filter(|&(x, y, _, _)| Some((x.div_euclid(64), y.div_euclid(64))) != last)
            .collect();
        let err = |e| io::Error::other(format!("RBOther storage: {e:?}"));
        self.inventory.explore_map_storage(&earlier).map_err(err)?;
        let paper = self
            .inventory
            .catalog()
            .lookup("Base.ToiletPaper")
            .ok_or_else(|| io::Error::other("missing Base.ToiletPaper"))?;
        let mut edits = Vec::new();
        for (x, y, z, index) in sites {
            let Some(data) = self
                .inventory
                .object_containers(x, y, z, index)
                .map_err(err)?
                .into_iter()
                .next()
            else {
                continue;
            };
            let container = ContainerId::ObjectContainer {
                x,
                y,
                z: z as i8,
                index,
                container_index: 0,
            };
            edits.extend(data.items.into_iter().map(|item| ItemEdit {
                container: container.clone(),
                remove: Some(item.id()),
                insert: None,
            }));
            for _ in 0..10 + rng.below(20) {
                let uid = self.inventory.allocate_container_id();
                let item = self
                    .inventory
                    .build_item(paper, uid)
                    .ok_or_else(|| io::Error::other("invalid Base.ToiletPaper"))?;
                edits.push(ItemEdit {
                    container: container.clone(),
                    remove: None,
                    insert: Some(item),
                });
            }
        }
        let applied = self
            .inventory
            .commit_story_storage(&edits, records)
            .map_err(err)?;
        self.publish_story_edits(&applied, &Default::default());
        self.publish_stash_storage(&applied);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_registered_weight_owns_its_draws() {
        assert_eq!(WEIGHTS.iter().map(|(_, n)| n).sum::<u32>(), 56);
        for (kind, weight) in WEIGHTS {
            assert_eq!(
                (0..86).filter(|&x| pick(x) == kind).count(),
                weight as usize
            );
        }
        assert_eq!(pick(13), Story::Other);
        assert_eq!((0..86).filter(|&x| pick(x) == Story::Trashed).count(), 30);
    }

    #[test]
    fn other_skips_occupied_oversize_and_incomplete_houses() {
        let media = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
        let data = nec_game::GameData::load(&media, "Muldraugh, KY").unwrap();
        let world = &data.world;
        let mut game = Game::new(data.inventory(Box::new(nec_persist::MemoryStore::new()), 82));
        game.set_world(world.clone());
        game.set_zombie_seed(52649515);
        game.sandbox.maximum_looted = 0;
        game.sandbox.survivor_house_chance = 7;
        let id = world.building_id_at(8194, 11547, 0).unwrap();
        let bounds = world.building_bounds(id).unwrap();
        let rooms = world.building_rooms(id);
        assert_eq!(game.house_roll(id).0, Story::Other);
        game.positions.insert(1, (8194., 11547., 0.));
        game.prepare_special_building(world, id, &rooms, bounds, "occupied")
            .unwrap();
        assert!(game.inventory.store().meta(&visit(id)).is_none());
        game.positions.insert(1, (8174., 11547., 0.));
        let mut oversized = rooms.clone();
        let kitchen = rooms.iter().find(|(_, r)| r.name == "kitchen").unwrap();
        oversized.extend(std::iter::repeat_n(kitchen.clone(), 11));
        game.prepare_special_building(world, id, &oversized, bounds, "oversize")
            .unwrap();
        assert!(game.inventory.store().meta(&visit(id)).is_none());
        let incomplete: Vec<_> = rooms
            .into_iter()
            .filter(|(_, r)| r.name != "bathroom")
            .collect();
        game.prepare_special_building(world, id, &incomplete, bounds, "missing")
            .unwrap();
        assert!(game.inventory.store().meta(&visit(id)).is_none());
        for key in ["occupied", "oversize", "missing"] {
            assert_eq!(game.inventory.store().meta(key).unwrap(), [0]);
        }
    }

    #[test]
    fn other_replaces_only_primary_and_persists_once() {
        let media = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
        let data = nec_game::GameData::load(&media, "Muldraugh, KY").unwrap();
        let (store, fail) = nec_game::fixtures::store_with_failure_injection(Box::new(
            nec_persist::MemoryStore::new(),
        ));
        let mut game = Game::new(data.inventory(store, 82));
        game.set_world(data.world.clone());
        game.set_spawn_buildings(&data);
        game.set_zombie_seed(52649515);
        game.sandbox.maximum_looted = 0;
        game.sandbox.survivor_house_chance = 1;
        let at = (8194, 11547, 0);
        let world = &data.world;
        let id = world.building_id_at(at.0, at.1, at.2).unwrap();
        assert_eq!(game.house_roll(id).0, Story::Disabled);
        game.sandbox.survivor_house_chance = 7;
        assert_eq!(game.house_roll(id).0, Story::Other);
        let rooms = world.building_rooms(id);
        let bounds = world.building_bounds(id).unwrap();
        game.positions.insert(1, (8174., 11547., 0.));
        let site = (8195, 11547, 0, 2);
        game.inventory.explore_map_storage(&[site]).unwrap();
        let read = |g: &mut Game| {
            g.inventory
                .object_containers(site.0, site.1, site.2, site.3)
                .unwrap()
        };
        game.animal_chunk(1, site.0 / 8, site.1 / 8);
        game.outbox.clear();
        let container = ContainerId::ObjectContainer {
            x: site.0,
            y: site.1,
            z: 0,
            index: site.3,
            container_index: 0,
        };
        let uid = game.inventory.allocate_container_id();
        let registry = game.inventory.catalog().lookup("Base.Apple").unwrap();
        let insert = game.inventory.build_item(registry, uid);
        assert!(insert.is_some());
        game.inventory
            .commit_story_storage(
                &[ItemEdit {
                    container: container.clone(),
                    remove: None,
                    insert,
                }],
                vec![],
            )
            .unwrap();
        let original = read(&mut game);
        assert_eq!(original.len(), 2);
        let marker = format!("story:trashed:{}:{}:{}", id.cell.0, id.cell.1, id.index);
        fail();
        assert!(game
            .prepare_special_building(world, id, &rooms, bounds, &marker)
            .is_err());
        assert!(game.inventory.store().meta(&marker).is_none());
        assert_eq!(read(&mut game)[0].encode(), original[0].encode());
        game.prepare_trashed_building(id, at).unwrap();
        let paper = game.inventory.catalog().lookup("Base.ToiletPaper").unwrap();
        let after = read(&mut game);
        assert!((10..30).contains(&after[0].items.len()));
        assert!(after[0].items.iter().all(|i| i.registry_id() == paper));
        assert_eq!(
            after[0]
                .items
                .iter()
                .map(|i| i.id())
                .collect::<std::collections::HashSet<_>>()
                .len(),
            after[0].items.len()
        );
        assert_eq!(original[1].encode(), after[1].encode());
        let ids = original[0].items.iter().map(|i| i.id()).collect::<Vec<_>>();
        let removal = nec_proto::inventory::encode_remove_items(&container, &ids);
        let addition = nec_proto::inventory::encode_add_items(&container, &after[0].items);
        let before = game
            .outbox
            .iter()
            .position(|p| {
                p.kind == nec_proto::PacketType::RemoveInventoryItemFromContainer
                    && p.payload == removal
            })
            .unwrap();
        let next = game
            .outbox
            .iter()
            .position(|p| {
                p.kind == nec_proto::PacketType::AddInventoryItemToContainer
                    && p.payload == addition
            })
            .unwrap();
        assert!(before < next);
        game.outbox.clear();
        assert_eq!(game.inventory.store().meta(&visit(id)).unwrap(), [1]);
        game.prepare_trashed_building(id, at).unwrap();
        assert_eq!(after[0].encode(), read(&mut game)[0].encode());
        assert!(game.outbox.is_empty());
        let (wx, wy) = (8197 / 8, 11555 / 8);
        let chunk = world.chunk(wx, wy).unwrap();
        let mut dynamic = game.dynamic_chunk_objects(wx, wy, &chunk);
        game.prepare_storage(1, wx, wy, &chunk, &mut dynamic)
            .unwrap();
        let (_, _, body) = dynamic
            .iter()
            .find(|(pos, _, _)| pos.x == 5 && pos.y == 3 && pos.z == 1 && pos.index == 1)
            .expect("dresser snapshot");
        assert_eq!(body.class_id(), nec_proto::map_object::CLASS_LIGHT_SWITCH);
        assert!(game.inventory.object_containers(8197, 11555, 1, 1).unwrap()[0].explored);
    }
}
