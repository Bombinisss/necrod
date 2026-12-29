//! RBPoliceSiege and RBGunstoreSiege share the room and floor-item passes.
use super::*;
use crate::game::{special_buildings::Story, stashes::boards::Changes};
use nec_world::Room;

const BAGS: [&str; 5] = [
    "Base.Bag_WeaponBag",
    "Base.Bag_SurvivorBag",
    "Base.Bag_FoodCanned",
    "Base.Bag_MedicalBag",
    "Base.Bag_ProtectiveCaseBulkyAmmo",
];
const CARS: [&str; 9] = [
    "Base.OffRoad",
    "Base.PickUpVan",
    "Base.PickUpVanLightsFire",
    "Base.PickUpTruck",
    "Base.PickUpTruckLightsRanger",
    "Base.StepVan",
    "Base.SUV",
    "Base.Van",
    "Base.VanSeats",
];

fn select_room<'a>(rooms: &[&'a Room], rng: &mut Rng) -> &'a Room {
    let mut room = rooms[rng.below(rooms.len() as u32) as usize];
    for _ in 0..21 {
        if room
            .rectangles
            .iter()
            .map(|&(_, _, w, h)| w * h)
            .sum::<i32>()
            >= 6
        {
            break;
        }
        room = rooms[rng.below(rooms.len() as u32) as usize];
    }
    room
}

impl Game {
    pub(in crate::game) fn barricaded_story(
        &mut self,
        world: &WorldMap,
        id: BuildingId,
        all: &[(usize, Room)],
        bounds: (i32, i32, i32, i32),
        marker: &str,
        story: Story,
        rng: &mut Rng,
    ) -> io::Result<()> {
        let police = story == Story::PoliceSiege;
        let rooms: Vec<_> = all
            .iter()
            .map(|(_, room)| room)
            .filter(|r| !r.name.eq_ignore_ascii_case("emptyoutside"))
            .collect();
        let mut writes = vec![
            StoreWrite::put(Key::Meta(marker.to_owned()), vec![0]),
            StoreWrite::put(Self::building_alarm_key(id), vec![1]),
        ];
        let mut boards = Changes::default();
        let squares =
            world.with_square_reads(|| boards.siege(self, world, bounds, police, &mut writes))?;
        let free: Vec<_> = world.with_square_reads(|| {
            rooms
                .iter()
                .flat_map(|r| actor_sites(self, world, r).1)
                .collect()
        });
        let mut offsets = HashMap::new();
        let mut edits = Vec::new();
        for (i, name) in BAGS.into_iter().enumerate() {
            if free.is_empty()
                || (i > 0 && rng.below(2) != 0)
                || !self.inventory.story_item_allowed(&self.sandbox, name)
            {
                continue;
            }
            let (x, y, z) = free[rng.below(free.len() as u32) as usize];
            let item = self
                .inventory
                .prefilled_story_bag(name, [x as f32, y as f32, z as f32])
                .map_err(|e| io::Error::other(format!("story bag {name}: {e:?}")))?;
            let mut offset = || 0.2 + rng.below(600) as f32 / 1000.;
            offsets.insert(item.id(), (offset(), offset(), 0.));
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
        let car = if police || rng.below(2) == 0 {
            let site = self.fire_vehicle_site(world, id)?;
            // The two X-axis exits in spawnCarOnNearestNav omit the distribution override.
            let (scene, model) = if police {
                (
                    "station",
                    ["Base.CarLightsPolice", "Base.PickUpVanLightsPolice"][rng.below(2) as usize],
                )
            } else {
                let cy = (bounds.1 + bounds.3 + 1) / 2;
                let scene = if site.is_some_and(|(_, y, _)| y != cy) {
                    "store-supplies"
                } else {
                    "store"
                };
                (scene, CARS[rng.below(9) as usize])
            };
            self.story_vehicle(model, scene, site, id, rng, &mut writes)?
        } else {
            None
        };
        let mut packets = Vec::new();
        let mut cursor = self.next_zombie_id;
        let mut ids = HashSet::new();
        if self.sandbox.zombies.stock_options().0 != 6 {
            let (name, count) = if police {
                ("Police", 1 + rng.below(4))
            } else {
                (
                    ["Hunter", "Survivalist03", "Veteran"][rng.below(3) as usize],
                    1,
                )
            };
            for _ in 0..count {
                let room = select_room(&rooms, rng);
                let sites = world.with_square_reads(|| actor_sites(self, world, room).0);
                let Some(&(x, y, z)) = sites.get(rng.below(sites.len() as u32) as usize) else {
                    break;
                };
                let online = self
                    .allocate_population_id(&mut cursor, &mut ids)
                    .ok_or_else(|| io::Error::other("no building actor slot"))?;
                let mut packet = self.live_population.zombie_at(
                    &self.sandbox,
                    online,
                    (x, y),
                    Some(&room.name),
                    rng,
                );
                packet.x = x as f32 + (2 + rng.below(6)) as f32 / 10.;
                packet.y = y as f32 + (2 + rng.below(6)) as f32 / 10.;
                packet.z = (z != 0).then_some(z as i8);
                packet.dir_angle_rads = rng.below(8) as f32 * std::f32::consts::FRAC_PI_4;
                packet.outfit_id = self
                    .live_population
                    .table
                    .id(
                        name,
                        police && rng.below(2) == 0,
                        nec_game::outfit_table::pick_variant(rng),
                    )
                    .unwrap_or(0);
                packets.push(packet);
            }
        }
        if let Some(saved) = car.as_ref().filter(|_| !packets.is_empty()) {
            self.give_story_key(saved, packets[rng.below(packets.len() as u32) as usize].id)?;
        }
        for packet in &packets {
            self.assign_key_before_exploration(packet, Some(id));
        }
        self.commit_population_with(packets, writes, |game, writes| {
            game.commit_topology_records(squares, &edits, writes, None, |inventory, records, _| {
                inventory.commit_story_batch(&edits, records, &offsets)
            })
        })
        .map_err(io::Error::other)?;
        self.next_zombie_id = cursor;
        boards.publish(self);
        self.publish_story_vehicle(car);
        self.publish_story_edits(&edits, &offsets);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use nec_game::population::{ZombieCount, ZombiePopulation};
    #[test]
    fn police_room_limit_and_recovery_with_eligible_room_list() {
        let media = nec_game::find_media_dir().unwrap();
        let data = nec_game::GameData::load(&media, "Muldraugh, KY").unwrap();
        let content = Arc::new(VehicleContent::load(&media, "Muldraugh, KY"));
        let (store, fail) = nec_game::fixtures::store_with_failure_injection(Box::new(
            nec_persist::MemoryStore::new(),
        ));
        let mut game = Game::new(data.inventory(store, 52652363));
        let world = data.world.clone();
        game.set_outfits(data.outfit_items.clone(), data.population.table.clone());
        game.live_population = Arc::new(data.population.clone());
        game.set_world(world.clone());
        game.set_vehicle_content(content.clone(), VehicleRules::default())
            .unwrap();
        game.load_foraging(Some(&media), "Muldraugh, KY", "", 52652363)
            .unwrap();
        game.set_zombie_seed(52652363);
        game.sandbox.survivor_house_chance = 7;
        game.sandbox.maximum_looted = 0;
        game.sandbox.zombies = ZombiePopulation::Stock {
            selection: ZombieCount::Normal,
            multiplier: 0.,
        };
        game.load_topology(None).unwrap();
        game.load_fires("FireSpread=false").unwrap();
        use crate::game::topology::Form;
        let at = (11821, 6800, 1);
        game.positions.insert(1, (11801., 6800., 0.));
        let id = world.building_id_at(at.0, at.1, at.2).unwrap();
        let bounds = world.building_bounds(id).unwrap();
        let mut rooms = world.building_rooms(id);
        rooms.retain(|(_, room)| room.name != "emptyoutside");
        assert_eq!(rooms.len(), 35);
        assert_eq!(game.house_roll(id).0, Story::PoliceSiege);
        rooms.sort_by_key(|(_, room)| room.name != "policestorage");
        for size in [35, 31] {
            game.prepare_special_building(&world, id, &rooms[..size], bounds, "large")
                .unwrap();
            assert!(game
                .inventory
                .store()
                .get(&Game::building_alarm_key(id))
                .is_none());
            assert!(game.zombies.is_empty());
        }
        let marker = format!("story:trashed:{}:{}:{}", id.cell.0, id.cell.1, id.index);
        nec_game::building_keys::lock_id(game.inventory.store_mut(), id, 52652363).unwrap();
        fail();
        assert!(game
            .prepare_special_building(&world, id, &rooms[..30], bounds, &marker)
            .is_err());
        assert!(game.inventory.store().meta(&marker).is_none());
        assert!(
            game.vehicles.live.is_empty() && game.story_keys.is_empty() && game.zombies.is_empty()
        );
        game.prepare_special_building(&world, id, &rooms[..30], bounds, &marker)
            .unwrap();
        let count = game.zombies.len();
        assert!((1..=4).contains(&count));
        assert_eq!(game.story_keys.len(), game.vehicles.live.len());
        let mut floors = Vec::new();
        let mut bags = 0;
        for x in bounds.0 / 8..=bounds.2 / 8 {
            for y in bounds.1 / 8..=bounds.3 / 8 {
                let floor = game.inventory.floor_items_in_chunk(x, y);
                for (_, items) in &floor {
                    for it in items {
                        assert!(it.ignore_remove_sandbox && it.record.bag().is_some());
                        bags += 1;
                    }
                }
                floors.push((x, y, floor));
            }
        }
        assert!((1..=5).contains(&bags));
        let mut objects = Vec::new();
        let mut broken = 0;
        let mut metal = 0;
        let mut wood = 0;
        for x in bounds.0 - 1..=bounds.2 + 1 {
            for y in bounds.1 - 1..=bounds.3 + 1 {
                let at = (x, y, 0);
                let Some(sq) = world.square(x, y, 0) else {
                    continue;
                };
                for (i, &sprite) in sq.sprites.iter().enumerate() {
                    if matches!(
                        world.tiles().class_of(sprite),
                        Some(nec_world::ObjectClass::Window(_))
                    ) && nec_game::object_state::window_sync_of(
                        game.inventory.store(),
                        at,
                        i as i16,
                    )
                    .is_some_and(|s| s.destroyed)
                    {
                        broken += 1;
                    }
                }
                for obj in game.objects_on_site(at) {
                    if let Form::Barricade {
                        metal_health,
                        planks,
                        ..
                    } = obj.form
                    {
                        if metal_health > 0 {
                            assert_eq!(metal_health, 5000);
                            metal += 1;
                        } else {
                            assert!((1..=3).contains(&planks.iter().filter(|&&n| n > 0).count()));
                            wood += 1;
                        }
                        objects.push((at, obj.id));
                    }
                }
            }
        }
        assert!(
            broken > 0 && metal > 0 && wood > 0,
            "{broken} {metal} {wood}"
        );
        let mut cold = Game::new(game.inventory);
        cold.set_world(world.clone());
        cold.load_topology(None).unwrap();
        cold.set_vehicle_content(content, VehicleRules::default())
            .unwrap();
        assert_eq!(cold.load_ordinary_zombies().unwrap(), count);
        cold.prepare_trashed_building(id, at).unwrap();
        assert_eq!(cold.zombies.len(), count);
        for (at, id) in objects {
            assert!(cold.objects_on_site(at).iter().any(|o| o.id == id));
        }
        for (x, y, floor) in floors {
            assert_eq!(floor, cold.inventory.floor_items_in_chunk(x, y));
        }
    }
}
