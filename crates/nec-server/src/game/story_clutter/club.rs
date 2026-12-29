//! RBStripclub runs once per building, independently of the survivor-house lottery.
use super::{building::adjacent, io, ContainerId, Game, HashMap, ItemEdit, Key, Rng, StoreWrite};
use crate::game::{
    building_keys::room_visit,
    stashes::{encounters::actor_sites, visit},
};
use nec_world::{BuildingId, Room, WorldMap};
use std::collections::HashSet;

type At = (i32, i32, i32);
struct Surface {
    at: At,
    height: Option<f32>,
}

fn surfaces(world: &WorldMap, (a, b, c, d): (i32, i32, i32, i32)) -> Vec<Surface> {
    let tiles = world.tiles();
    let tables = [16, 17, 18].map(|i| tiles.sprite_id(&format!("furniture_tables_high_01_{i}")));
    let stage = tiles.sprite_id("location_restaurant_pizzawhirled_01_16");
    let mut found = Vec::new();
    for wx in (a - 1).div_euclid(8)..=(c + 1).div_euclid(8) {
        for wy in (b - 1).div_euclid(8)..=(d + 1).div_euclid(8) {
            let Some(chunk) = world.chunk(wx, wy) else {
                continue;
            };
            for sq in &chunk.squares {
                let x = wx * 8 + i32::from(sq.x);
                let y = wy * 8 + i32::from(sq.y);
                if !(a - 1..=c + 1).contains(&x)
                    || !(b - 1..=d + 1).contains(&y)
                    || !(-32..31).contains(&sq.z)
                {
                    continue;
                }
                for &s in &sq.sprites {
                    let at = (x, y, sq.z);
                    if stage == Some(s) {
                        found.push(Surface { at, height: None })
                    } else if tables.contains(&Some(s)) && adjacent(world, &chunk, sq, x, y) {
                        let h = |key| {
                            tiles
                                .moveable_by_id(s)
                                .and_then(|m| m.get(key))
                                .and_then(|v| v.parse::<u8>().ok())
                                .unwrap_or_default() as f32
                        };
                        found.push(Surface {
                            at,
                            height: Some((h("Surface") + h("ItemHeight")) / 96.),
                        });
                    }
                }
            }
        }
    }
    found.sort_by_key(|s| s.at);
    found
}

fn clothing(male: bool, used: &mut [bool; 6], rng: &mut Rng) -> Option<&'static str> {
    // Stock draws 1..=6. Only cases 1..=5 are recorded, so the last
    // unhandled draw can repeat. Sampling the remaining slots avoids retries.
    let mut n = rng.below(used.iter().filter(|v| !**v).count() as u32);
    for (i, taken) in used.iter_mut().enumerate() {
        if *taken {
            continue;
        }
        if n != 0 {
            n -= 1;
            continue;
        }
        if i == 5 {
            return None;
        }
        *taken = true;
        return match i {
            0 => Some(if male {
                "Trousers"
            } else {
                "TightsFishnet_Ground"
            }),
            1 => Some("Vest_DefaultTEXTURE_TINT"),
            2 => Some(if male {
                "Jacket_Fireman"
            } else {
                "BunnySuitBlack"
            }),
            3 => Some(if male { "Hat_Cowboy" } else { "Garter" }),
            4 if !male => Some("StockingsBlack"),
            _ => None,
        };
    }
    None
}

fn crowd(male: bool, rng: &mut Rng) -> Vec<(Option<&'static str>, bool)> {
    let mut actors = vec![(Some("WaiterStripper"), !male); 2 + rng.below(2) as usize];
    let groups = if male {
        ["PoliceStripper", "FiremanStripper", "CowboyStripper"]
    } else {
        ["StripperNaked", "StripperBlack", "StripperWhite"]
    };
    for group in groups {
        let count = if male { 1 } else { 2 + rng.below(3) };
        actors.extend((0..count).map(|_| (Some(group), !male)));
    }
    actors.extend((0..9 + rng.below(6)).map(|_| (None, male)));
    actors
}

impl Game {
    pub(in crate::game) fn prepare_club(
        &mut self,
        world: &WorldMap,
        id: BuildingId,
        rooms: &[(usize, Room)],
        bounds: (i32, i32, i32, i32),
    ) -> io::Result<()> {
        let Some((_, room)) = rooms.iter().find(|(_, r)| r.name == "stripclub") else {
            return Ok(());
        };
        let marker = format!("story:club:{}:{}:{}", id.cell.0, id.cell.1, id.index);
        if self.inventory.store().try_meta(&marker)?.is_some() || !self.story_fully_loaded(rooms) {
            return Ok(());
        }
        let inner: Vec<_> = rooms
            .iter()
            .filter(|(_, r)| !r.name.eq_ignore_ascii_case("emptyoutside"))
            .collect();
        if inner.len() > 500
            || self.loaded_before_join(rooms)
            || inner.iter().any(|(i, _)| {
                self.inventory
                    .store()
                    .meta(&room_visit(id.cell, *i))
                    .is_some()
            })
        {
            return self.inventory.store_mut().set_meta(&marker, &[2]);
        }
        let mut writes = vec![
            StoreWrite::put(Key::Meta(marker), vec![1]),
            StoreWrite::put(Key::Meta(visit(id)), vec![1]),
            StoreWrite::put(Self::building_alarm_key(id), vec![1]),
        ];
        for (index, _) in inner {
            writes.push(StoreWrite::put(
                Key::Meta(room_visit(id.cell, *index)),
                vec![1],
            ));
        }
        let mut rng = self.aperture_rng((bounds.0, bounds.1, 0), 0x6a61);
        let male = rng.below(20) == 0;
        let mut used = [false; 6];
        let mut edits = Vec::new();
        let mut offsets = HashMap::new();
        for Surface {
            at: (x, y, z),
            height,
        } in world.with_square_reads(|| surfaces(world, bounds))
        {
            let mut add = |name: &str, rng: &mut Rng| {
                if !self.inventory.story_item_allowed(&self.sandbox, name) {
                    return;
                }
                let Some(reg) = self.inventory.catalog().lookup(name) else {
                    return;
                };
                let uid = self.inventory.allocate_container_id();
                let Some(item) = self.inventory.build_table_item(reg, uid) else {
                    return;
                };
                let (base, range) = if height.is_none() {
                    (0., 500)
                } else if matches!(name, "Lighter" | "CigaretteSingle") {
                    (0.3, 600)
                } else {
                    (0.5, 500)
                };
                let mut pos = || base + rng.below(range) as f32 / 1000.;
                offsets.insert(uid, (pos(), pos(), height.unwrap_or(0.)));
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
            };
            if height.is_some() {
                for _ in 0..=rng.below(3) {
                    add("Money", &mut rng)
                }
                if rng.below(3) == 0 {
                    add("CigaretteSingle", &mut rng);
                    if rng.below(2) == 0 {
                        add("Lighter", &mut rng)
                    }
                }
                if let Some(drink) = [
                    "Whiskey",
                    "Champagne",
                    "Champagne",
                    "BeerImported",
                    "BeerBottle",
                ]
                .get(rng.below(7) as usize)
                {
                    add(drink, &mut rng)
                }
            } else if rng.below(2) == 0 {
                for _ in 0..=rng.below(3) {
                    add(
                        if rng.below(8) == 0 {
                            "MoneyBundle"
                        } else {
                            "Money"
                        },
                        &mut rng,
                    )
                }
                for _ in 0..=rng.below(3) {
                    if let Some(name) = clothing(male, &mut used, &mut rng) {
                        add(name, &mut rng)
                    }
                }
            }
        }
        let mut cursor = self.next_zombie_id;
        let mut ids = HashSet::new();
        let mut packets = Vec::new();
        if self.sandbox.zombies.stock_options().0 != 6 {
            let (sites, _) = world.with_square_reads(|| actor_sites(self, world, room));
            if !sites.is_empty() {
                for (outfit, female) in crowd(male, &mut rng) {
                    let (x, y, z) = sites[rng.below(sites.len() as u32) as usize];
                    let online = self
                        .allocate_population_id(&mut cursor, &mut ids)
                        .ok_or_else(|| io::Error::other("no venue actor slot"))?;
                    let mut packet = self.live_population.zombie_at(
                        &self.sandbox,
                        online,
                        (x, y),
                        Some(&room.name),
                        &mut rng,
                    );
                    packet.x = x as f32 + (2 + rng.below(6)) as f32 / 10.;
                    packet.y = y as f32 + (2 + rng.below(6)) as f32 / 10.;
                    packet.z = (z != 0).then_some(z as i8);
                    packet.dir_angle_rads = rng.below(8) as f32 * std::f32::consts::FRAC_PI_4;
                    if let Some(outfit) = outfit {
                        // PersistentOutfits returns zero for a missing name (StripperWhite in 42.22.2).
                        packet.outfit_id = self
                            .live_population
                            .table
                            .id(
                                outfit,
                                female,
                                nec_game::outfit_table::pick_variant(&mut rng),
                            )
                            .unwrap_or(0);
                    }
                    packets.push(packet);
                }
            }
        }
        for packet in &packets {
            self.assign_key_before_exploration(packet, Some(id));
        }
        self.commit_population_with(packets, writes, |game, writes| {
            game.inventory
                .commit_story_batch(&edits, writes, &offsets)
                .map_err(|_| "club story save failed")
        })
        .map_err(io::Error::other)?;
        self.next_zombie_id = cursor;
        self.publish_story_edits(&edits, &offsets);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use nec_game::population::{ZombieCount, ZombiePopulation};

    #[test]
    fn club_clothing_slots_and_both_rosters_follow_the_stock_ranges() {
        for male in [false, true] {
            let mut types = HashSet::new();
            for seed in 1..=128 {
                let mut rng = Rng::new(seed);
                let actors = crowd(male, &mut rng);
                let count = |name| actors.iter().filter(|(o, _)| *o == name).count();
                assert!((2..=3).contains(&count(Some("WaiterStripper"))));
                assert!((9..=14).contains(&count(None)));
                for (name, female) in &actors {
                    assert_eq!(*female, if name.is_none() { male } else { !male });
                }
                if male {
                    for name in ["PoliceStripper", "FiremanStripper", "CowboyStripper"] {
                        assert_eq!(count(Some(name)), 1);
                    }
                } else {
                    for name in ["StripperNaked", "StripperBlack", "StripperWhite"] {
                        assert!((2..=4).contains(&count(Some(name))));
                    }
                }
                let mut used = [false; 6];
                let mut seen = HashSet::new();
                for _ in 0..50 {
                    if let Some(item) = clothing(male, &mut used, &mut rng) {
                        assert!(seen.insert(item));
                        types.insert(item);
                    }
                }
                assert!(!used[5]);
            }
            assert_eq!(types.len(), if male { 4 } else { 5 });
        }
    }

    #[test]
    fn installed_clubs_commit_population_exploration_and_table_loot_once() {
        let media = nec_game::find_media_dir().unwrap();
        let data = nec_game::GameData::load(&media, "Muldraugh, KY").unwrap();
        let world = &data.world;
        let (store, fail) = nec_game::fixtures::store_with_failure_injection(Box::new(
            nec_persist::MemoryStore::new(),
        ));
        let mut game = Game::new(data.inventory(store, 17));
        game.set_world(world.clone());
        game.set_zombie_seed(52649515);
        game.set_outfits(data.outfit_items.clone(), data.population.table.clone());
        game.live_population = std::sync::Arc::new(data.population.clone());
        game.sandbox.zombies = ZombiePopulation::Stock {
            selection: ZombieCount::Normal,
            multiplier: 0.,
        };
        assert_eq!(game.live_population.table.index("StripperWhite"), None);
        let mut floors = HashMap::new();
        for (x, y, z, expected) in [
            (12318, 1260, 0, 2),
            (12685, 6398, 0, 23),
            (8415, 12033, -1, 0),
        ] {
            let id = world.building_id_at(x, y, z).unwrap();
            let bounds = world.building_bounds(id).unwrap();
            let rooms = world.building_rooms(id);
            game.positions.insert(1, (x as f32, y as f32, z as f32));
            assert!(game.story_fully_loaded(&rooms));
            let sites = surfaces(world, bounds);
            assert_eq!(sites.len(), expected);
            if expected == 2 {
                nec_game::building_keys::lock_id(game.inventory.store_mut(), id, 52649515).unwrap();
                fail();
                assert!(game.prepare_club(world, id, &rooms, bounds).is_err());
                assert_eq!(game.zombies.len(), 0);
                assert!(game.inventory.store().meta(&visit(id)).is_none());
            }
            let before = game.zombies.len();
            game.prepare_club(world, id, &rooms, bounds).unwrap();
            let after = game.zombies.len();
            assert!(
                (14..=29).contains(&(after - before)),
                "{x} {}",
                after - before
            );
            assert!(game
                .inventory
                .store()
                .get(&Game::building_alarm_key(id))
                .is_some());
            assert_eq!(game.inventory.store().meta(&visit(id)).unwrap(), vec![1]);
            for (i, r) in &rooms {
                if !r.name.eq_ignore_ascii_case("emptyoutside") {
                    assert!(game
                        .inventory
                        .store()
                        .meta(&room_visit(id.cell, *i))
                        .is_some());
                }
            }
            game.prepare_club(world, id, &rooms, bounds).unwrap();
            assert_eq!(game.zombies.len(), after);
            for site in sites {
                let (a, b, c) = site.at;
                let floor = game.inventory.floor_items_in_chunk(a / 8, b / 8);
                let (_, items) = floor
                    .iter()
                    .find(|(pos, _)| *pos == ((a % 8) as u8, (b % 8) as u8, c))
                    .unwrap();
                let mut money = 0;
                for item in items {
                    let info = game
                        .inventory
                        .catalog()
                        .info(item.record.registry_id())
                        .unwrap();
                    let (u, v, h) = item.offset;
                    assert!(h > 0. && Some(h) == site.height);
                    match info.full_type.as_str() {
                        "Base.Money" => {
                            money += 1;
                            assert!((0.5..1.).contains(&u) && (0.5..1.).contains(&v))
                        }
                        "Base.CigaretteSingle" | "Base.Lighter" => {
                            assert!((0.3..0.9).contains(&u) && (0.3..0.9).contains(&v))
                        }
                        "Base.Whiskey" | "Base.Champagne" | "Base.BeerImported"
                        | "Base.BeerBottle" => {}
                        name => panic!("unexpected {name}"),
                    }
                }
                assert!((1..=3).contains(&money));
                floors.insert((a / 8, b / 8), floor);
            }
        }
        let count = game.zombies.len();
        let mut cold = Game::new(game.inventory);
        cold.set_world(world.clone());
        assert_eq!(cold.load_ordinary_zombies().unwrap(), count);
        for ((x, y), floor) in floors {
            assert_eq!(floor, cold.inventory.floor_items_in_chunk(x, y));
        }
    }
}
