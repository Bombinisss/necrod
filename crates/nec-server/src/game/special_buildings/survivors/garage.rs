//! RDSResourceGarage, IsoRoom.spawnRandomWorkstation and IsoGridSquare.spawnRandomRuralWorkstation.
use super::*;
use crate::game::{
    stashes::StashFurniture,
    topology::{Form, Object},
};
use nec_proto::map_object::{BarbecueSave, FireplaceSave, ObjectBody};

#[derive(Debug, Clone, Copy)]
struct Spot {
    at: Site,
    walls: [bool; 5], // north, west, corner, south, east
    objects: usize,
}

impl Spot {
    fn against_wall(self) -> bool {
        let [n, w, nw, s, e] = self.walls;
        (self.objects < 3 && (n || w || nw)) || (self.objects < 2 && (s || e))
    }

    fn good(self) -> bool {
        self.objects <= 1 || self.objects == 2 && self.walls[..3].contains(&true)
    }

    fn sprite(self, tool: u32, rng: &mut Rng) -> (String, Option<&'static str>) {
        let [n, w, nw, s, e] = self.walls;
        let edge = if nw {
            rng.below(2)
        } else if n {
            0
        } else if w {
            1
        } else if s {
            2
        } else if e {
            3
        } else {
            rng.below(4)
        };
        match tool {
            0 => (format!("appliances_refrigeration_01_{}", 48 + edge), None),
            1 => {
                // Stock duplicates the sheet suffix for single-wall lights.
                let sheet = if nw || !(n || w || s || e) {
                    "lighting_outdoor_01"
                } else {
                    "lighting_outdoor_01_01"
                };
                let offset = if nw || n || w {
                    edge
                } else if s {
                    3
                } else if e {
                    2
                } else {
                    edge
                };
                (format!("{sheet}_{}", 48 + offset), None)
            }
            2 => ("crafted_02_52".into(), None),
            3 => (
                format!(
                    "crafted_01_{}",
                    72 + if n {
                        0
                    } else if w {
                        1
                    } else {
                        rng.below(2)
                    }
                ),
                Some("Hand_Press"),
            ),
            4 => (format!("crafted_01_{}", 120 + edge), Some("Grindstone")),
            5 => (
                format!(
                    "crafted_04_{}",
                    36 + if nw {
                        edge
                    } else if n {
                        1
                    } else if w {
                        0
                    } else {
                        edge
                    }
                ),
                Some("Spinning_Wheel"),
            ),
            6 => (format!("crafted_04_{}", 72 + edge), Some("Loom")),
            _ => unreachable!(),
        }
    }
}

impl Game {
    fn garage_spot(&self, world: &WorldMap, room: &Room, rng: &mut Rng) -> Option<Spot> {
        let mut left = i32::MAX;
        let mut top = i32::MAX;
        let mut right = i32::MIN;
        let mut bottom = i32::MIN;
        for &(x, y, w, h) in &room.rectangles {
            left = left.min(x);
            top = top.min(y);
            right = right.max(x + w);
            bottom = bottom.max(y + h);
        }
        if left >= right || top >= bottom {
            return None;
        }
        let tiles = world.tiles();
        let edges = |at: Site| {
            let mut flags = [false; 5];
            let mut count = 0;
            if let Some(sq) = world.square(at.0, at.1, at.2) {
                for sprite in sq
                    .sprites
                    .into_iter()
                    .enumerate()
                    .map(|(i, s)| self.fires.burnt_sprite(at, i).unwrap_or(s))
                    .chain(self.object_rows(at).iter().map(|o| o.sprite))
                {
                    for (dst, flag) in flags.iter_mut().zip(tiles.story_edges(sprite)) {
                        *dst |= flag;
                    }
                    count += 1;
                }
            }
            (flags, count)
        };
        let free = actor_sites(self, world, room).1;
        if free.is_empty() {
            return None;
        }
        for wall in [true, false] {
            for _ in 0..100 {
                let x = left + rng.below((right - left) as u32) as i32;
                let y = top + rng.below((bottom - top) as u32) as i32;
                let at = (x, y, room.level);
                if !free.contains(&at) {
                    continue;
                }
                let ([n, w, nw, dn, dw], objects) = edges(at);
                let south = edges((x, y + 1, room.level)).0;
                let east = edges((x + 1, y, room.level)).0;
                if dn || dw || south[3] || east[4] {
                    continue;
                }
                let spot = Spot {
                    at,
                    walls: [n, w, nw, south[0], east[1]],
                    objects,
                };
                if if wall {
                    spot.against_wall()
                } else {
                    spot.good()
                        && world.square(x, y, room.level).is_some_and(|sq| {
                            sq.sprites.iter().any(|&s| tiles.is_floor(s))
                                && !sq.sprites.iter().any(|&s| tiles.is_stair(s))
                        })
                } {
                    return Some(spot);
                }
            }
        }
        None
    }

    pub(in crate::game) fn stage_resource_garage(
        &self,
        world: &WorldMap,
        rooms: &[(usize, Room)],
        placed: &mut StashFurniture,
        rng: &mut Rng,
    ) -> io::Result<Vec<(Site, i32)>> {
        let room = ["garagestorage", "shed", "garage", "farmstorage"]
            .into_iter()
            .find_map(|name| {
                rooms
                    .iter()
                    .map(|(_, r)| r)
                    .find(|r| r.name.eq_ignore_ascii_case(name))
            });
        let Some(spot) =
            room.and_then(|r| world.with_square_reads(|| self.garage_spot(world, r, rng)))
        else {
            return Ok(vec![]);
        };
        if !self.rural_square(spot.at.0, spot.at.1) {
            return Ok(vec![]);
        }
        self.place_garage_tool(world, spot, rng.below(7), placed, rng)
    }

    fn place_garage_tool(
        &self,
        world: &WorldMap,
        spot: Spot,
        tool: u32,
        placed: &mut StashFurniture,
        rng: &mut Rng,
    ) -> io::Result<Vec<(Site, i32)>> {
        let (name, bench) = spot.sprite(tool, rng);
        let sprite = match world.tiles().sprite_id(&name) {
            Some(sprite) => sprite,
            // IsoGridSquare.addFloodLights uses a duplicated suffix on single
            // walls. Stock still appends a plain object with no sprite.
            None if name.starts_with("lighting_outdoor_01_01_") => -1,
            None => return Err(io::Error::other(format!("missing garage sprite {name}"))),
        };
        let at = spot.at;
        let mut id = self
            .next_object_id()
            .and_then(|id| id.checked_add(placed.fixtures.len() as i32))
            .ok_or_else(|| io::Error::other("garage ID overflow"))?;
        let rows = placed
            .squares
            .entry(at)
            .or_insert_with(|| self.objects_on_site(at));
        let mut added = vec![];
        let mut push = |name: &str, form: Form| -> io::Result<()> {
            rows.push(Object {
                id,
                name: name.into(),
                sprite,
                health: 500,
                max_health: 500,
                form,
            });
            added.push((at, id));
            id = id
                .checked_add(1)
                .ok_or_else(|| io::Error::other("garage ID overflow"))?;
            Ok(())
        };
        if let Some(key) = bench {
            let spec = self
                .topology
                .recipes
                .get(key)
                .and_then(|v| v.bench.as_ref())
                .or_else(|| self.topology.story_loom.as_ref().filter(|_| key == "Loom"))
                .ok_or_else(|| io::Error::other(format!("missing garage bench {key}")))?;
            let (blocks_placement, can_pass_through) = world.tiles().construction_collision(sprite);
            push(
                key,
                Form::CraftBench {
                    north: false,
                    skin: spec.skin.clone(),
                    style: spec.style.clone(),
                    recipe_query: spec.recipe_query.clone(),
                    footprint: None,
                    thumpable: spec.thumpable,
                    blocks_placement,
                    can_pass_through,
                },
            )?;
        } else {
            if tool == 2 {
                // Stock adds both an IsoBarbecue and a plain tile at the same spot.
                let save = BarbecueSave {
                    fire: FireplaceSave {
                        fuel_minutes: 0,
                        lit: false,
                        last_update: -1.,
                        minutes_since_extinguished: -1,
                    },
                    has_tank: false,
                    propane_sprites: None,
                };
                let ObjectBody::Custom {
                    class,
                    special,
                    header,
                    body,
                } = save.body()
                else {
                    unreachable!()
                };
                push(
                    "Barbecue",
                    Form::Fixture {
                        class,
                        special,
                        header,
                        body,
                    },
                )?;
            }
            let storage = world.tiles().containers_of(sprite).and_then(|s| {
                if s.freezer && s.primary.is_none() {
                    Some(("freezer".to_owned(), s.freezer_capacity.unwrap_or(15)))
                } else {
                    Some((s.primary.clone()?, s.primary_capacity.unwrap_or(50)))
                }
            });
            push(
                if sprite == -1 { "IsoObject" } else { &name },
                Form::Furniture { storage },
            )?;
            let row = rows.last().unwrap();
            if let Some((kind, capacity)) = row.container() {
                let sq = self
                    .site(at)
                    .ok_or_else(|| io::Error::other("missing garage square"))?;
                let index = sq.dynamic_index(rows.len() - 1) as i16;
                placed.fixtures.push(nec_game::inventory::StashFixture {
                    durable: row.id,
                    site: (at.0, at.1, at.2, index),
                    kind,
                    capacity,
                    fill_on_open: false,
                });
            }
        }
        Ok(added)
    }

    pub(in crate::game) fn publish_garage(&mut self, added: Vec<(Site, i32)>) {
        for (at, id) in added {
            if !self.has_streamed_recipient(at) {
                continue;
            }
            let Some(sq) = self.site(at) else { continue };
            let contents = self.inventory.built_contents(id);
            let Some((i, row)) = self
                .object_rows(at)
                .iter()
                .enumerate()
                .find(|(_, r)| r.id == id)
            else {
                continue;
            };
            let payload =
                row.body(contents.as_ref())
                    .to_remote(row.sprite, at, sq.dynamic_index(i) as i32);
            self.announce_streamed_floor_item(at, nec_proto::PacketType::AddItemToMap, payload);
        }
    }
}

#[cfg(test)]
#[test]
fn garage_tools_on_stock_map_and_restore() {
    let media = nec_game::find_media_dir().unwrap();
    let data = nec_game::GameData::load(&media, "Muldraugh, KY").unwrap();
    let world = &data.world;
    let mut game = Game::new(data.inventory(Box::new(nec_persist::MemoryStore::new()), 17));
    game.set_world(world.clone());
    game.load_topology(Some(&media)).unwrap();
    game.set_spawn_buildings(&data);
    game.sandbox.zombies = nec_game::population::ZombiePopulation::Stock {
        selection: nec_game::population::ZombieCount::Normal,
        multiplier: 0.,
    };
    game.sandbox.maximum_rat_index = 0;
    game.sandbox.survivor_house_chance = 2;
    game.set_zombie_seed(52665372);
    game.positions.insert(1, (512., 9702., 0.));
    let id = world.building_id_at(519, 9702, 0).unwrap();
    let rooms = world.building_rooms(id);
    let garage = rooms.iter().find(|(_, r)| r.name == "garage").unwrap();
    let mut rng = Rng::new(1);
    let spot = world
        .with_square_reads(|| game.garage_spot(world, &garage.1, &mut rng))
        .unwrap();
    assert!(spot.against_wall());
    for tool in 0..7 {
        let mut placed = StashFurniture::default();
        let corner = Spot {
            walls: [false, false, true, false, false],
            ..spot
        };
        let added = game
            .place_garage_tool(world, corner, tool, &mut placed, &mut rng)
            .unwrap();
        assert_eq!(added.len(), if tool == 2 { 2 } else { 1 });
        let row = &placed.squares[&spot.at][0];
        if tool == 0 {
            assert_eq!(row.container(), Some(("freezer".into(), 30)));
            assert_eq!(placed.fixtures.len(), 1);
            let fixture = &placed.fixtures[0];
            assert_eq!(fixture.durable, row.id);
            assert_eq!(fixture.kind, "freezer");
            assert_eq!(fixture.capacity, 30);
            assert!(!fixture.fill_on_open);
        }
        if tool >= 3 {
            assert!(matches!(row.form, Form::CraftBench { .. }));
        }
        let _ = row.body(None);
    }
    for edge in [0, 1, 3, 4] {
        let mut placed = StashFurniture::default();
        let mut wall = spot;
        wall.walls = [false; 5];
        wall.walls[edge] = true;
        let added = game
            .place_garage_tool(world, wall, 1, &mut placed, &mut rng)
            .unwrap();
        assert_eq!(added.len(), 1);
        let row = &placed.squares[&spot.at][0];
        assert_eq!(row.sprite, -1);
        assert!(matches!(row.body(None), ObjectBody::Plain));
        assert!(placed.fixtures.is_empty());
    }
    // Two natural Resource Garage draws in the same world, with and without storage.
    game.set_zombie_seed(52683327);
    for (x, y) in [(1775, 14688), (4065, 9462)] {
        let building = world.building_id_at(x, y, 0).unwrap();
        let marker = format!(
            "story:trashed:{}:{}:{}",
            building.cell.0, building.cell.1, building.index
        );
        game.prepare_special_building(
            world,
            building,
            &world.building_rooms(building),
            world.building_bounds(building).unwrap(),
            &marker,
        )
        .unwrap();
    }
    let light = (1781, 14692, 0);
    let cold = (4068, 9462, 0);
    assert_eq!(game.object_rows(light).len(), 1);
    assert_eq!(game.object_rows(light)[0].sprite, -1);
    let fridge = game.object_rows(cold)[0].id;
    let key = nec_persist::Key::Meta(format!("m8:built-container:{fridge}"));
    let saved = game.inventory.store().get(&key).unwrap();
    let contents = nec_proto::item::ItemContainerData::decode(&saved).unwrap();
    assert_eq!(contents.kind, "freezer");
    assert_eq!(contents.capacity, 30);
    assert!(contents.explored);
    game.set_zombie_seed(52665372);
    let marker = "story:trashed:2:37:11";
    assert!(game.basic_house(world, id).unwrap());
    game.prepare_special_building(
        world,
        id,
        &rooms,
        world.building_bounds(id).unwrap(),
        marker,
    )
    .unwrap();
    let collect = |game: &Game| {
        let mut out = vec![];
        for x in 519..527 {
            for y in 9702..9707 {
                for o in game.object_rows((x, y, 0)) {
                    out.push((x, y, o.id, o.name.clone(), o.sprite));
                }
            }
        }
        out
    };
    let before = collect(&game);
    assert!(!before.is_empty());
    let mut restored = Game::new(game.inventory);
    restored.set_world(world.clone());
    restored.load_topology(Some(&media)).unwrap();
    restored
        .prepare_trashed_building(id, (519, 9702, 0))
        .unwrap();
    assert_eq!(before, collect(&restored));
    assert_eq!(restored.object_rows(light)[0].sprite, -1);
    assert_eq!(restored.object_rows(cold)[0].id, fridge);
    assert_eq!(
        restored.inventory.built_contents(fridge).unwrap().encode(),
        saved
    );
}
