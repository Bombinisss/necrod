//! Named always-on building stories share the stash opening and population transaction.
use super::{boards, encounters, room_visit, Game, StashFurniture};
use crate::game::topology::{barricades::aperture_sides, Form, Object};
use nec_game::{inventory::ItemEdit, loot::Rng};
use nec_persist::{Key, StoreWrite};
use nec_proto::{inventory::ContainerId, item::ItemRecord};
use nec_world::{BuildingId, ObjectClass, Room, WorldMap};
use std::{
    collections::{HashMap, HashSet},
    io,
};

const STORIES: [(&str, &str); 6] = [
    ("nolansoffice", "Nolan"),
    ("jackiejayestudio", "Jackie_Jaye"),
    ("joanstudio", "Joan"),
    ("mayorwestpointoffice", "Mayor_West_point"),
    ("barcountertwiggy", "Sir_Twiggy"),
    ("woodcraftset", "Woodcut"),
];

fn choose_room<'a>(rooms: &[(usize, &'a Room)], rng: &mut Rng) -> &'a Room {
    // BuildingDef.getRandomRoom(6): initial draw and up to 21 retries.
    for attempt in 0..22 {
        let room = rooms[rng.below(rooms.len() as u32) as usize].1;
        if attempt == 21
            || room
                .rectangles
                .iter()
                .map(|&(_, _, w, h)| w * h)
                .sum::<i32>()
                >= 6
        {
            return room;
        }
    }
    unreachable!()
}

fn curtains(
    game: &Game,
    world: &WorldMap,
    id: BuildingId,
    changes: &mut boards::Changes,
    placed: &mut StashFurniture,
    writes: &mut Vec<StoreWrite>,
) -> io::Result<()> {
    let (a, b, c, d) = world
        .building_bounds(id)
        .ok_or_else(|| io::Error::other("missing studio"))?;
    for wx in (a - 1).div_euclid(8)..=(c + 1).div_euclid(8) {
        for wy in (b - 1).div_euclid(8)..=(d + 1).div_euclid(8) {
            let Some(chunk) = world.chunk(wx, wy) else {
                continue;
            };
            for sq in chunk.squares {
                let x = wx * 8 + i32::from(sq.x);
                let y = wy * 8 + i32::from(sq.y);
                if !(a - 1..=c + 1).contains(&x)
                    || !(b - 1..=d + 1).contains(&y)
                    || !(-32..31).contains(&sq.z)
                {
                    continue;
                }
                for sprite in sq.sprites {
                    let Some(ObjectClass::Window(t)) = world.tiles().class_of(sprite) else {
                        continue;
                    };
                    let sides = aperture_sides((x, y, sq.z), t.north);
                    let (u, v, z) = sides[1].0;
                    let outside = sq.room.is_none();
                    if world
                        .square(u, v, z)
                        .is_some_and(|s| s.room.is_none() != outside)
                    {
                        changes.sheet(
                            game,
                            world,
                            placed,
                            sides[usize::from(outside)].0,
                            t.north,
                            outside,
                            writes,
                        )?;
                    }
                }
            }
        }
    }
    Ok(())
}

impl Game {
    pub(in crate::game) fn named_room(name: Option<&str>) -> bool {
        name.is_some_and(|name| STORIES.iter().any(|(room, _)| name == *room))
    }

    pub(in crate::game) fn named_marker(id: BuildingId) -> String {
        format!("story:named:{}:{}:{}", id.cell.0, id.cell.1, id.index)
    }

    pub(in crate::game) fn named_prop(&mut self, name: &str) -> io::Result<ItemRecord> {
        let reg = self
            .inventory
            .catalog()
            .lookup(name)
            .ok_or_else(|| io::Error::other(format!("unknown prop {name}")))?;
        let item = self.inventory.allocate_container_id();
        self.inventory
            .build_item(reg, item)
            .ok_or_else(|| io::Error::other(format!("cannot build {name}")))
    }

    pub(in crate::game) fn prepare_named_stories(
        &mut self,
        world: &WorldMap,
        id: BuildingId,
        rooms: &[(usize, Room)],
    ) -> io::Result<()> {
        if !rooms
            .iter()
            .any(|(_, r)| STORIES.iter().any(|(room, _)| r.name == *room))
        {
            return Ok(());
        }
        let marker = Self::named_marker(id);
        if self.inventory.store().try_meta(&marker)?.is_some() || !self.story_fully_loaded(rooms) {
            return Ok(());
        }
        let inside: Vec<_> = rooms
            .iter()
            .filter(|(_, r)| !r.name.eq_ignore_ascii_case("emptyoutside"))
            .map(|(i, r)| (*i, r))
            .collect();
        if inside.len() > 500
            || self.loaded_before_join(rooms)
            || inside.iter().any(|(i, _)| {
                self.inventory
                    .store()
                    .meta(&room_visit(id.cell, *i))
                    .is_some()
            })
        {
            return self.inventory.store_mut().set_meta(&marker, &[2]);
        }
        let mut writes = vec![StoreWrite::put(Key::Meta(marker), vec![1])];
        let mut changes = boards::Changes::default();
        let mut placed = StashFurniture::default();
        let mut edits = Vec::new();
        let mut offsets = HashMap::new();
        let mut cursor = self.next_zombie_id;
        let mut ids = HashSet::new();
        let mut actors = Vec::new();
        for (room_name, outfit) in STORIES {
            let Some(&(_, room)) = inside.iter().find(|(_, r)| r.name == room_name) else {
                continue;
            };
            let studio = outfit == "Jackie_Jaye";
            if studio {
                world.with_square_reads(|| {
                    curtains(self, world, id, &mut changes, &mut placed, &mut writes)
                })?;
            }
            if self.sandbox.zombies.stock_options().0 == 6 {
                continue;
            }
            let Some(&(a, b, _, _)) = room.rectangles.first() else {
                continue;
            };
            let mut rng = self.aperture_rng((a, b, room.level), 0x6a60);
            let room = if matches!(outfit, "Nolan" | "Mayor_West_point") {
                choose_room(&inside, &mut rng)
            } else {
                room
            };
            let (sites, free) =
                world.with_square_reads(|| encounters::actor_sites(self, world, room));
            if sites.is_empty() {
                continue;
            }
            let (x, y, z) = sites[rng.below(sites.len() as u32) as usize];
            let online = self
                .allocate_population_id(&mut cursor, &mut ids)
                .ok_or_else(|| io::Error::other("no named character slot"))?;
            let mut packet =
                self.live_population
                    .zombie_at(&self.sandbox, online, (x, y), None, &mut rng);
            packet.z = (z != 0).then_some(z as i8);
            packet.x = x as f32 + (2 + rng.below(6)) as f32 / 10.;
            packet.y = y as f32 + (2 + rng.below(6)) as f32 / 10.;
            packet.skin_texture_index = 1;
            packet.dir_angle_rads = rng.below(8) as f32 * std::f32::consts::FRAC_PI_4;
            packet.outfit_id = self
                .live_population
                .table
                .id(
                    outfit,
                    studio || outfit == "Joan",
                    nec_game::outfit_table::pick_variant(&mut rng),
                )
                .ok_or_else(|| io::Error::other(format!("missing outfit {outfit}")))?;
            if studio {
                // RoomDef.getFreeSquare uses isFree(false) rather than the actor path check.
                let (x, y, z) = free[rng.below(free.len() as u32) as usize];
                for name in ["Base.Microphone", "Base.Notepad", "Base.Pen"] {
                    if !self.inventory.story_item_allowed(&self.sandbox, name) {
                        continue;
                    }
                    let item = self.named_prop(name)?;
                    offsets.insert(
                        item.id(),
                        (
                            0.2 + rng.below(600) as f32 / 1000.,
                            0.2 + rng.below(600) as f32 / 1000.,
                            0.,
                        ),
                    );
                    edits.push(ItemEdit {
                        container: ContainerId::Floor {
                            x,
                            y,
                            z: z as i8,
                            squares: Vec::new(),
                        },
                        remove: None,
                        insert: Some(item),
                    });
                }
                let base = rng.below(20) * 4;
                for i in 0..2 {
                    let at = (12481 + i, 3910, 0);
                    let sprite = world
                        .tiles()
                        .sprite_id(&format!("camping_02_{}", base + i as u32))
                        .ok_or_else(|| io::Error::other("missing sleeping bag sprite"))?;
                    let uid = changes.allocate(self, &placed)?;
                    placed
                        .squares
                        .entry(at)
                        .or_insert_with(|| self.objects_on_site(at))
                        .push(Object {
                            id: uid,
                            name: "Sleeping Bag".into(),
                            sprite,
                            health: 100,
                            max_health: 100,
                            form: Form::Furniture { storage: None },
                        });
                    changes.added.push((at, uid));
                }
            }
            let drop = match outfit {
                "Woodcut" => Some(self.named_prop("Base.Hammer")?),
                "Sir_Twiggy" => self
                    .named_prop("Base.OfficialDocument")?
                    .with_display_name(&self.clutter.twiggy_license),
                "Jackie_Jaye" | "Joan" => {
                    let name = if studio {
                        "Jackie Jaye"
                    } else {
                        "Joan Hartford"
                    };
                    self.named_prop("Base.PressID")?
                        .with_display_name(&format!("{}: {name}", self.clutter.press_badge))
                }
                _ => None,
            };
            actors.push((packet, drop));
        }
        let mut packets = Vec::new();
        for (actor, drop) in actors {
            self.assign_key_before_exploration(&actor, Some(id));
            if let Some(item) = drop {
                self.story_keys.entry(actor.id).or_default().push(item);
            }
            packets.push(actor);
        }
        let updates = self
            .commit_population_with(packets, writes, |game, writes| {
                if placed.squares.is_empty() && edits.is_empty() {
                    game.inventory
                        .store_mut()
                        .commit(&writes)
                        .map_err(|_| "named story save failed")?;
                    return Ok(Vec::new());
                }
                game.commit_topology_records(
                    placed.squares.into_iter().collect(),
                    &[],
                    writes,
                    None,
                    |inventory, records, _| {
                        inventory.commit_stash_storage(&[], &[], &[], edits, records, &offsets, &mut |_, _| Ok(None))
                    },
                )
            })
            .map_err(io::Error::other)?;
        self.next_zombie_id = cursor;
        changes.publish(self);
        self.publish_story_edits(&updates, &offsets);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use nec_game::population::{ZombieCount, ZombiePopulation};

    #[test]
    fn studio_exploration_and_disabled_population_are_separate_decisions() {
        let media = nec_game::find_media_dir().unwrap();
        let data = nec_game::GameData::load(&media, "Muldraugh, KY").unwrap();
        let world = &data.world;
        let id = world.building_id_at(12482, 3912, 0).unwrap();
        let rooms = world.building_rooms(id);
        let chunk = world.chunk(12481 / 8, 3919 / 8).unwrap();
        let marker = Game::named_marker(id);
        for visited in [false, true] {
            let mut game = Game::new(data.inventory(Box::new(nec_persist::MemoryStore::new()), 17));
            game.set_world(world.clone());
            game.clutter = crate::game::story_clutter::Clutter::load(&media).unwrap();
            game.sandbox.zombies = ZombiePopulation::Stock {
                selection: ZombieCount::None,
                multiplier: 1.,
            };
            game.prepare_table_items(12481 / 8, 3919 / 8, &chunk)
                .unwrap();
            assert!(game
                .inventory
                .store()
                .meta("story:named-tables:1560:489")
                .is_none());
            if visited {
                let (index, _) = rooms
                    .iter()
                    .find(|(_, r)| r.name == "jackiejayestudio")
                    .unwrap();
                game.inventory
                    .store_mut()
                    .set_meta(&room_visit(id.cell, *index), &[1])
                    .unwrap();
            }
            game.positions.insert(1, (12482., 3912., 0.));
            game.prepare_named_stories(world, id, &rooms).unwrap();
            assert_eq!(
                game.inventory.store().meta(&marker).unwrap(),
                vec![if visited { 2 } else { 1 }]
            );
            assert_eq!(game.zombies.len(), 0);
            assert!(game.object_rows((12482, 3910, 0)).is_empty());
            game.prepare_table_items(12481 / 8, 3919 / 8, &chunk)
                .unwrap();
            let mut cold = Game::new(game.inventory);
            cold.set_world(world.clone());
            cold.load_topology(Some(&media)).unwrap();
            let mut count = 0;
            let (a, b, c, d) = world.building_bounds(id).unwrap();
            for x in a - 1..=c + 1 {
                for y in b - 1..=d + 1 {
                    count += cold
                        .object_rows((x, y, 0))
                        .iter()
                        .filter(|o| matches!(o.form, Form::Sheet { open: false, .. }))
                        .count();
                }
            }
            assert_eq!(count, if visited { 0 } else { 10 });
        }
    }

    #[test]
    fn six_named_actors_keep_outfit_and_story_inventory_through_restore_and_death() {
        let media = nec_game::find_media_dir().unwrap();
        let data = nec_game::GameData::load(&media, "Muldraugh, KY").unwrap();
        let (store, fail) = nec_game::fixtures::store_with_failure_injection(Box::new(
            nec_persist::MemoryStore::new(),
        ));
        let mut game = Game::new(data.inventory(store, 17));
        let world = data.world.clone();
        game.set_world(world.clone());
        game.clutter = crate::game::story_clutter::Clutter::load(&media).unwrap();
        game.set_outfits(data.outfit_items.clone(), data.population.table.clone());
        game.live_population = std::sync::Arc::new(data.population.clone());
        game.sandbox.zombies = ZombiePopulation::Stock {
            selection: ZombieCount::Normal,
            multiplier: 0.,
        };
        for (x, y, z, idx) in [
            (12482, 3912, 0, 83),
            (11690, 8385, 0, 245),
            (11953, 6882, 1, 239),
            (12061, 6791, 0, 256),
            (12648, 1900, 1, 264),
            (12632, 1884, 1, 84),
        ] {
            let id = world.building_id_at(x, y, z).unwrap();
            let rooms = world.building_rooms(id);
            if idx == 83 {
                game.prepare_named_stories(&world, id, &rooms).unwrap();
                assert!(game.story_keys.is_empty());
                assert_eq!(game.zombies.len(), 0);
            }
            game.positions.insert(1, (x as f32, y as f32, z as f32));
            if idx == 83 {
                nec_game::building_keys::lock_id(game.inventory.store_mut(), id, 17).unwrap();
                fail();
                assert!(game.prepare_named_stories(&world, id, &rooms).is_err());
                assert_eq!(game.zombies.len(), 0);
                assert!(game.story_keys.is_empty());
                assert!(game.object_rows((12482, 3910, 0)).is_empty());
            }
            assert!(game.story_fully_loaded(&rooms), "{idx}");
            game.prepare_named_stories(&world, id, &rooms).unwrap();
            game.prepare_named_stories(&world, id, &rooms).unwrap();
            assert!(
                game.zombie_appearances
                    .values()
                    .any(|(outfit, _)| nec_game::outfit_table::unpack(*outfit).1 == idx),
                "{idx}: {:?}",
                game.zombie_appearances
                    .values()
                    .map(|(o, _)| nec_game::outfit_table::unpack(*o))
                    .collect::<Vec<_>>()
            );
        }
        assert_eq!(game.zombies.len(), 6);
        assert_eq!(game.story_keys.len(), 4);
        let mut cold = Game::new(game.inventory);
        cold.set_world(world.clone());
        cold.load_topology(Some(&media)).unwrap();
        assert_eq!(cold.load_ordinary_zombies().unwrap(), 6);
        for x in [12481, 12482] {
            assert_eq!(
                cold.object_rows((x, 3910, 0))
                    .iter()
                    .filter(|o| o.name == "Sleeping Bag")
                    .count(),
                1
            );
        }
        for (actor, items) in cold.story_keys.clone() {
            let item = items[0].clone();
            let packet = cold.zombies.packet(actor).unwrap();
            let (female, idx, _) = nec_game::outfit_table::unpack(packet.outfit_id);
            assert_eq!(female, matches!(idx, 83 | 84));
            assert_eq!(packet.skin_texture_index, 1);
            match idx {
                83 => assert_eq!(item.saved_display_name(), Some("Press Badge: Jackie Jaye")),
                84 => assert_eq!(
                    item.saved_display_name(),
                    Some("Press Badge: Joan Hartford")
                ),
                256 => assert_eq!(item.saved_display_name(), Some("Liquor License: Twiggy's")),
                264 => assert_eq!(
                    Some(item.registry_id()),
                    cold.inventory.catalog().lookup("Base.Hammer")
                ),
                _ => panic!("unexpected story item"),
            }
            let pos = (packet.x, packet.y, packet.z.unwrap_or(0));
            let corpse = cold.inventory.next_corpse_id().unwrap();
            cold.zombie_died(actor, pos, 1, 0.);
            let (_, contents, _) = cold
                .inventory
                .corpse_at(
                    pos.0 as i32,
                    pos.1 as i32,
                    i32::from(pos.2),
                    (corpse, nec_proto::lifecycle::DEAD_BODY_TYPE),
                )
                .unwrap();
            assert_eq!(contents.items.iter().filter(|v| **v == item).count(), 1);
        }
        assert!(cold.story_keys.is_empty());
    }
}
