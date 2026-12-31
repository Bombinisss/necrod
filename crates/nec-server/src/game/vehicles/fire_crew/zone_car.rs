//! Zone and road vehicles run BaseVehicle.addToWorld before RandomizedWorldBase
//! sets previouslyMoved. The later addKeyToWorld calls are therefore inert,
//! whereas explicit glove-box rolls still work when no key has been issued.
use super::*;
use crate::game::{outdoor::Outdoor, zone_stories::Kind};

mod search;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Location {
    None,
    Ignition,
    Glove,
    Nearby,
    Carrier(i16),
    Storage(i32, i32, i16),
}

fn roll_location(
    kind: impl Into<Option<Kind>>,
    burnt: bool,
    easy: bool,
    rate: f32,
    unlocked: bool,
    key_chance: u32,
    rng: &mut Rng,
    search: impl FnOnce(&mut Rng) -> io::Result<Option<Location>>,
) -> io::Result<(Location, bool)> {
    if burnt {
        return Ok((Location::None, false));
    }
    let chance = rate * 25.;
    let mut location = if easy {
        Location::Glove
    } else if rng.below(100) > key_chance {
        Location::None
    } else if unlocked && (rng.below(100) as f32) < chance {
        Location::Ignition
    } else if unlocked && (rng.below(100) as f32) < chance {
        Location::Glove
    } else if let Some(spot) = search(rng)? {
        spot
    } else if (rng.below(100) as f32) < chance {
        Location::Nearby
    } else {
        Location::None
    };
    let mut hotwired = false;
    let glove = match kind.into() {
        Some(Kind::HillbillyHoedown) => true,
        Some(Kind::SadCamp) => rng.below(2) == 0,
        Some(Kind::SurvivalistCamp) => match rng.below(3) {
            0 => {
                hotwired = true;
                false
            }
            1 => true,
            _ => false,
        },
        _ => false,
    };
    if glove && location == Location::None {
        location = Location::Glove;
    }
    Ok((location, hotwired))
}

// The roll that decides to use a ring is separate from the roll for its style.
pub(in crate::game::vehicles) fn glove_ring(script: &Script, rate: f32, rng: &mut Rng) -> Option<String> {
    zone_ring(script, Location::Glove, rate, rng).map(str::to_owned)
}

fn zone_ring<'a>(
    script: &'a Script,
    location: Location,
    rate: f32,
    rng: &mut Rng,
) -> Option<&'a str> {
    let chance = rate * 25.;
    let styles = &script.special_key_rings;
    let special = chance.max(script.special_key_ring_chance as f32);
    let uses_ring = match location {
        Location::Carrier(_) => {
            (!styles.is_empty() && special > 0. && (rng.below(100) as f32) < special)
                || rng.below(2) != 0
        }
        Location::Glove | Location::Nearby | Location::Storage(..) => {
            (rng.below(100) as f32) < chance
        }
        Location::None | Location::Ignition => false,
    };
    if !uses_ring {
        return None;
    }
    if !styles.is_empty() && (rng.below(100) as f32) < special {
        Some(&styles[rng.below(styles.len() as u32) as usize])
    } else {
        Some("Base.KeyRing")
    }
}

// BaseVehicle creates parts before trying to place the key. Vehicles.lua
// uses inclusive 0..99 draws here, unlike the good-car roll.
fn roll_lock(setting: u8, draw: u32) -> bool {
    draw < [0, 0, 16, 31, 51, 66, 81][setting as usize]
}

pub(in crate::game::vehicles) fn create_locks(saved: &mut Saved, script: &Script, rules: VehicleRules, rng: &mut Rng) -> bool {
    use nec_game::vehicle_content::DoorCreation::*;
    let good = rng.below(100) < [0, 0, 10, 30, 50][rules.recent_survivors as usize];
    let driver_present = script
        .parts
        .iter()
        .any(|part| part.name == "DoorFrontLeft" && part.door);
    let mut driver = false;
    for part in &script.parts {
        let Some(create) = part.door_creation.filter(|_| part.door) else {
            continue;
        };
        let Some(state) = saved.parts.get_mut(&part.name) else {
            continue;
        };
        state.door_open = false;
        state.lock_broken = false;
        if rules.easy || create == UnlockedTrunk {
            state.door_locked = false;
        } else if good {
            state.door_locked = rules.locked_car != 1;
        } else {
            state.door_locked = match create {
                Side if part.name != "DoorFrontLeft" && driver_present => driver,
                _ => roll_lock(rules.locked_car, rng.below(100)),
            };
            if create == Side && !state.door_locked {
                saved.alarms = false;
            }
            state.lock_broken = 1 + rng.below(99) < 5;
        }
        if part.name == "DoorFrontLeft" {
            driver = state.door_locked;
        }
    }
    good
}

// These story callbacks run after addVehicle has tried to place its key.
// A driver-only unlock must not make an otherwise locked car eligible for ignition.
fn apply_camp_unlock(saved: &mut Saved, script: &Script, kind: Kind) {
    use Kind::*;
    if !matches!(
        kind,
        VanCamp | HunterCamp | SurvivalistCamp | SadCamp | RockerParty
    ) {
        return;
    }
    if let Some(state) = script
        .passengers
        .first()
        .and_then(|seat| script.passenger_access.get(seat))
        .and_then(|access| access.door.as_ref())
        .and_then(|door| saved.parts.get_mut(door))
    {
        state.door_locked = false;
    }
}

impl Game {
    fn zone_house_key(&mut self, pos: [f32; 3], rng: &mut Rng) -> io::Result<Option<ItemRecord>> {
        if rng.below(100) as f32 >= self.sandbox.loot_rates.key() * 25. {
            return Ok(None);
        }
        let Some(world) = &self.map else {
            return Ok(None);
        };
        let Some(building) = world.nearest_building(pos[0], pos[1]) else {
            return Ok(None);
        };
        self.camp_house_key(building)
    }

    fn camp_house_key(&mut self, building: BuildingId) -> io::Result<Option<ItemRecord>> {
        let Some(world) = &self.map else {
            return Ok(None);
        };
        let rooms = world.building_rooms(building);
        let names: Vec<_> = rooms.iter().map(|(_, room)| room.name.as_str()).collect();
        let name = self
            .loaded_room_with_free_square(world, &rooms)
            .and_then(|room| self.key_names.for_room(&names, room));
        let lock = nec_game::building_keys::lock_id(
            self.inventory.store_mut(),
            building,
            self.zombie_seed,
        )?;
        Ok(self
            .inventory
            .mint_building_key(lock, false, name.as_deref()))
    }

    pub(in crate::game::vehicles) fn story_vehicle_key(
        &mut self,
        registry: i16,
        key_id: i32,
        ring: Option<&str>,
        house: Option<ItemRecord>,
    ) -> Vec<ItemRecord> {
        let key = ItemRecord::fresh_key(
            registry,
            self.inventory.allocate_container_id(),
            nec_proto::tails::KeyTail {
                key_id,
                number_of_key: 0,
            },
        );
        self.wrap_keys(key, ring, house)
    }

    // RDSBanditRaid calls trySpawnVehicleKeyOnZombie. Unlike the two
    // police stories it can attach a ring and a nearby building key.
    pub(super) fn raid_carrier_key(
        &mut self,
        saved: &Saved,
        actor: i16,
        rng: &mut Rng,
    ) -> io::Result<()> {
        let script = self.vehicles.content.scripts.get(&saved.script)
            .ok_or_else(|| io::Error::other("missing raid vehicle script"))?;
        let ring = zone_ring(script, Location::Carrier(actor), self.sandbox.loot_rates.key(), rng)
            .map(str::to_owned);
        let Some(name) = ring else {
            return self.give_story_key(saved, actor);
        };
        let house = self.zone_house_key(saved.position, rng)?;
        let key = self.create_vehicle_key(saved)?;
        let mut keys = self.wrap_keys(key, Some(&name), house);
        self.story_keys.entry(actor).or_default().push(keys.remove(0));
        Ok(())
    }

    fn wrap_keys(
        &mut self,
        key: ItemRecord,
        ring: Option<&str>,
        house: Option<ItemRecord>,
    ) -> Vec<ItemRecord> {
        if let Some(name) = ring {
            if let Some(reg) = self.inventory.catalog().lookup(name) {
                let id = self.inventory.allocate_container_id();
                if let Some(item) = self.inventory.build_item(reg, id) {
                    if let Some(mut bag) = item.bag() {
                        bag.container_id = self.inventory.allocate_container_id();
                        bag.contents.explored = true;
                        bag.contents.items.push(key.clone());
                        bag.contents.items.extend(house.iter().cloned());
                        if let Some(updated) = item.with_bag(&bag) {
                            return vec![updated];
                        }
                    }
                }
            }
        }
        let mut items = vec![key];
        items.extend(house);
        items
    }

    pub(super) fn zone_car_cargo(
        &mut self,
        saved: &mut Saved,
        script: &Script,
        kind: Kind,
        outdoor: &mut Outdoor,
        rng: &mut Rng,
        writes: &mut Vec<StoreWrite>,
    ) -> io::Result<()> {
        let distribution = match kind {
            Kind::SurvivalistCamp => Some("Survivalist"),
            Kind::HunterCamp => Some("Hunter"),
            Kind::SadCamp => Some("Evacuee"),
            _ => None,
        };
        let staged = if matches!(
            kind,
            Kind::VanCamp | Kind::SurvivalistCamp | Kind::RockerParty | Kind::HillbillyHoedown
        ) {
            outdoor.packets.len()
        } else {
            0
        };
        self.scene_car_cargo(
            saved, script, Some(kind), distribution, false, staged, 70, outdoor, rng, writes,
        )
    }

    pub(in crate::game::vehicles) fn scene_car_cargo(
        &mut self,
        saved: &mut Saved,
        script: &Script,
        kind: Option<Kind>,
        distribution: Option<&str>,
        crashed: bool,
        staged: usize,
        key_chance: u32,
        outdoor: &mut Outdoor,
        rng: &mut Rng,
        writes: &mut Vec<StoreWrite>,
    ) -> io::Result<()> {
        let rate = self.sandbox.loot_rates.key();
        let unlocked = script.parts.iter().any(|part| {
            part.door
                && (part.name.contains("Left") || part.name.contains("Right"))
                && saved
                    .parts
                    .get(&part.name)
                    .is_some_and(|p| !p.door_locked || p.door_open)
        });
        let (location, hotwired) = roll_location(
            kind,
            script.never_spawn_key || saved.script.contains("Burnt"),
            self.vehicles.rules.easy,
            rate,
            unlocked && !saved.script.contains("Smashed"),
            key_chance,
            rng,
            |r| self.find_key_spot(outdoor, saved, staged, crashed || saved.script.contains("Smashed"), r),
        )?;
        if let Some(kind) = kind {
            apply_camp_unlock(saved, script, kind);
        }
        saved.hotwired = hotwired;
        let ring = zone_ring(script, location, rate, rng);
        let mut glove = vec![];
        let mut carrier = None;
        if location != Location::None {
            // putKeyToContainer uses the car square's actual building, never the nearest one.
            let building = if matches!(location, Location::Storage(..)) {
                self.map.as_ref().and_then(|w| {
                    w.building_id_at(saved.position[0] as i32, saved.position[1] as i32, i32::from(outdoor.level))
                })
            } else {
                None
            };
            let house = if matches!(location, Location::Storage(..)) {
                match building {
                    Some(b) if ring.is_some() && rng.below(10) != 0 => self.camp_house_key(b)?,
                    _ => None,
                }
            } else if ring.is_some() || location == Location::Glove {
                self.zone_house_key(saved.position, rng)?
            } else {
                None
            };
            let key = self.create_vehicle_key(saved)?;
            let mut items = self.wrap_keys(key, ring, house);
            let key = items.remove(0);
            if location == Location::Glove {
                glove.push(key);
                glove.extend(items);
            } else if let Location::Storage(x, y, index) = location {
                outdoor.storage_record(search::storage_id(x, y, outdoor.level, index), key);
                saved.key_spawned = true;
                if let Some(b) = building.filter(|_| (rng.below(100) as f32) < rate * 25.) {
                    if let Some(extra) = self.camp_house_key(b)? {
                        let style = zone_ring(script, Location::Glove, rate, rng);
                        glove = self.wrap_keys(extra, style, None);
                    }
                }
            } else if let Location::Carrier(id) = location {
                carrier = Some((id, key));
                saved.key_spawned = true;
            } else if location == Location::Ignition {
                saved.ignition = Some(key.into_bytes());
                saved.key_spawned = true;
            } else if let Some(map) = &self.map {
                for _ in 0..100 {
                    let x = saved.position[0] as i32 - 10 + rng.below(20) as i32;
                    let y = saved.position[1] as i32 - 10 + rng.below(20) as i32;
                    let Some(sq) = map.square(x, y, i32::from(outdoor.level)) else {
                        continue;
                    };
                    let tiles = map.tiles();
                    if tiles.is_walkable_floor(&sq.sprites)
                        && tiles.movement_tree(&sq.sprites).is_none()
                        && !sq.sprites.iter().any(|&id| tiles.is_solid_trans(id))
                    {
                        outdoor.floor_record([x as f32, y as f32], key);
                        saved.key_spawned = true;
                        break;
                    }
                }
            }
        }
        self.vehicle_cargo_for_scene(saved, script, rng, glove, distribution, writes)
            .map_err(|e| io::Error::other(format!("zone vehicle cargo {e:?}")))?;
        if let Some((id, key)) = carrier {
            outdoor.carrier_keys.entry(id).or_default().push(key);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn key_roll(kind: Kind, burnt: bool, easy: bool, rate: f32, rng: &mut Rng) -> (Location, bool) {
        roll_location(kind, burnt, easy, rate, true, 70, rng, |_| Ok(None)).unwrap()
    }

    #[test]
    fn parking_key_distribution_without_available_carriers() {
        for (gate,rate,unlocked) in [(70,0.4,true),(70,0.4,false),(20,0.4,true),(70,0.,true),(70,4.,true)] {
            let mut rng=Rng::new(826);
            let mut bins=[0i32;4];
            for _ in 0..100_000 {
                let (loc,_) = roll_location(None,false,false,rate,unlocked,gate,&mut rng,|_|Ok(None)).unwrap();
                bins[match loc { Location::Ignition=>0,Location::Glove=>1,Location::Nearby=>2,Location::None=>3,_=>unreachable!() }]+=1;
            }
            // BaseVehicle.trySpawnKey uses <= for the type gate. Later
            // keyLootNew draws use <, independently, until one succeeds.
            let eligible=(gate+1) as f32 * 1000.;
            let p=rate*0.25;
            let inside=if unlocked {p} else {0.};
            let ignition=eligible*inside;
            let glove=(eligible-ignition)*inside;
            let floor=(eligible-ignition-glove)*p;
            eprintln!("key n=100000 gate={gate} rate={rate} unlocked={unlocked} ignition glove ground none {bins:?}");
            for (n,target) in bins.into_iter().zip([ignition,glove,floor,100000.-ignition-glove-floor]){
                assert!((n as f32-target).abs()<=5.*(target*(1.-target/100000.)).sqrt()+1.);
            }
        }
    }
    #[test]
    fn zone_key_lock_distributions() {
        for (i, count) in [0, 16, 31, 51, 66, 81].into_iter().enumerate() {
            let rule = VehicleRules::default().overlay(&format!("LockedCar = {},", i + 1));
            assert_eq!(
                (0..100).filter(|&v| roll_lock(rule.locked_car, v)).count(),
                count
            );
        }
        let mut rng = Rng::new(97);
        for _ in 0..100 {
            let (loc, _) =
                roll_location(Kind::HunterCamp, false, false, 4., false, 70, &mut rng, |_| {
                    Ok(None)
                })
                .unwrap();
            assert!(matches!(loc, Location::Nearby | Location::None));
        }
    }

    #[test]
    fn story_parts_match_age_location_and_wear() {
        let media = nec_game::find_media_dir().unwrap();
        let data = nec_game::GameData::load(&media, "Muldraugh, KY").unwrap();
        let mut game = Game::new(data.inventory(Box::new(nec_persist::MemoryStore::new()), 523));
        game.set_world(data.world.clone());
        game.world_age = 2.;
        game.sandbox.time_since_apocalypse = 3;
        let content = Arc::new(VehicleContent::load(&media, "Muldraugh, KY"));
        let rules = VehicleRules::default().overlay("RecentlySurvivorVehicles = 1,");
        game.set_vehicle_content(content, rules).unwrap();
        let mut empty = 0;
        for seed in 0..128 {
            let city = seed % 2 == 0;
            let site = if city { (13252, 3084, true) } else { (9871, 6656, true) };
            let car = game.stage_outdoor_car(
                "Base.PickUpTruck_Camo", "zone", Some(site), format!("test:{seed}"),
                &mut Rng::new(seed), &mut vec![], Some((Kind::HunterCamp, &mut Outdoor::default())),
            ).unwrap().unwrap();
            assert_eq!(car.script, if city { "Base.PickUpTruck" } else { "Base.PickUpTruck_Camo" });
            assert!((95..=100).contains(&car.engine_quality));
            for state in car.parts.values().filter(|s| s.item.is_some()) {
                assert_eq!(installed_item(state).unwrap().condition(), Some(state.condition as u8));
            }
            let item = installed_item(&car.parts["Battery"]).unwrap();
            let delta = game.inventory.catalog().info(item.registry_id()).unwrap().script.use_delta.unwrap();
            let amount = item.base_fields().unwrap().uses.unwrap_or(1) as f32 * delta;
            assert!((0.529..=0.831).contains(&amount), "{amount}");
            let tank = &car.parts["GasTank"];
            let fuel = tank.fuel.unwrap();
            assert!(fuel >= 0. && fuel <= tank_capacity(&game.inventory, tank));
            empty += usize::from(fuel == 0.);
        }
        assert!((1..128).contains(&empty));
    }

    #[test]
    fn zone_key_saved_cargo() {
        let media = nec_game::find_media_dir().unwrap();
        let data = nec_game::GameData::load(&media, "Muldraugh, KY").unwrap();
        let content = Arc::new(VehicleContent::load(&media, "Muldraugh, KY"));
        let rules = VehicleRules::default().overlay("VehicleEasyUse = true,");
        for (i, (kind, model, dist)) in [
            (Kind::HunterCamp, "Base.PickUpTruck", "Hunter"),
            (Kind::SurvivalistCamp, "Base.PickUpVan", "Survivalist"),
            (Kind::SadCamp, "Base.CarStationWagon", "Evacuee"),
        ]
        .into_iter()
        .enumerate()
        {
            let mut game =
                Game::new(data.inventory(Box::new(nec_persist::MemoryStore::new()), 523));
            game.set_world(data.world.clone());
            game.set_sandbox(
                data.population
                    .sandbox
                    .clone()
                    .overridden_by("KeyLootNew = 0,"),
            );
            game.set_vehicle_content(content.clone(), rules).unwrap();
            let key = format!("story:zone:test:vehicle-{i}");
            let mut scene = Outdoor::default();
            let mut writes = vec![];
            let staged = game.stage_outdoor_car(
                model, "zone", Some((3318, 6648, true)), format!("{key}:car"),
                &mut Rng::new(73), &mut writes, Some((kind, &mut scene)),
            ).unwrap();
            scene.publish(&mut game, &key, writes).unwrap();
            game.publish_story_vehicle(staged);
            let saved = &game.vehicles.live[&1].saved;
            assert!(
                game.vehicles
                    .cargo
                    .specific_room(model, saved.skin, dist)
                    .is_some(),
                "{model} {dist}"
            );
            assert!(saved.moved && !saved.alarms && saved.ignition.is_none());
            let script = &content.scripts[model];
            let mut probe = saved.clone();
            let doors: Vec<_> = script
                .parts
                .iter()
                .filter(|p| p.door_creation == Some(nec_game::vehicle_content::DoorCreation::Side))
                .collect();
            assert!(doors.len() >= 2, "{model}");
            let trunk = script
                .parts
                .iter()
                .find(|p| p.door_creation == Some(nec_game::vehicle_content::DoorCreation::Trunk));
            assert_eq!(trunk.is_none(), model == "Base.PickUpTruck");
            let standard =
                VehicleRules::default().overlay("RecentlySurvivorVehicles = 1,\nLockedCar = 4,");
            let mut pairs = std::collections::HashSet::new();
            let mut broken = false;
            for seed in 1..=128 {
                create_locks(&mut probe, script, standard, &mut Rng::new(seed));
                let driver = probe.parts["DoorFrontLeft"].door_locked;
                assert!(doors
                    .iter()
                    .all(|p| probe.parts[&p.name].door_locked == driver));
                pairs.insert((driver, trunk.map(|t| probe.parts[&t.name].door_locked)));
                broken |= doors.iter().any(|p| probe.parts[&p.name].lock_broken);
            }
            assert!(
                broken && pairs.len() == if trunk.is_some() { 4 } else { 2 },
                "{model} {pairs:?}"
            );
            let recent = VehicleRules::default().overlay("RecentlySurvivorVehicles = 4,");
            let seed = (1..100).find(|s| Rng::new(*s).below(100) < 50).unwrap();
            for setting in 1..=6 {
                create_locks(
                    &mut probe,
                    script,
                    VehicleRules {
                        locked_car: setting,
                        ..recent
                    },
                    &mut Rng::new(seed),
                );
                for part in doors.iter().copied().chain(trunk) {
                    let state = &probe.parts[&part.name];
                    assert_eq!(state.door_locked, setting != 1);
                    assert!(!state.lock_broken && !state.door_open);
                }
            }
            for scene in [
                Kind::VanCamp,
                Kind::HunterCamp,
                Kind::SurvivalistCamp,
                Kind::SadCamp,
                Kind::RockerParty,
                Kind::HillbillyHoedown,
                Kind::SexyTime,
            ] {
                create_locks(&mut probe, script, recent, &mut Rng::new(seed));
                apply_camp_unlock(&mut probe, script, scene);
                assert_eq!(
                    probe.parts["DoorFrontLeft"].door_locked,
                    matches!(scene, Kind::HillbillyHoedown | Kind::SexyTime),
                    "{model} {scene:?}"
                );
                assert!(probe.parts["DoorFrontRight"].door_locked);
            }
            create_locks(&mut probe, script, rules, &mut Rng::new(77));
            assert!(probe
                .parts
                .values()
                .all(|s| !s.door_locked && !s.lock_broken && !s.door_open));
            let id = saved.key_id;
            let name = "m8:vehicle-container:1:GloveBox";
            let bytes = game.inventory.store().meta(name).unwrap();
            let glove = ItemContainerData::decode(&bytes).unwrap();
            assert_eq!(
                glove
                    .items
                    .iter()
                    .filter_map(|i| i.key())
                    .map(|k| k.key_id)
                    .collect::<Vec<_>>(),
                [id]
            );
            game.set_vehicle_content(content.clone(), rules).unwrap();
            assert_eq!(game.inventory.store().meta(name).unwrap(), bytes);
            if kind == Kind::HunterCamp {
                game.vehicles.rules.easy = false;
                game.set_sandbox(
                    data.population
                        .sandbox
                        .clone()
                        .overridden_by("KeyLootNew = 1,"),
                );
                for expected in [
                    Location::None,
                    Location::Glove,
                    Location::Ignition,
                    Location::Nearby,
                ] {
                    let seed = (0..1000)
                        .find(|seed| {
                            roll_location(kind, false, false, 1., true, 70, &mut Rng::new(*seed), |r| {
                                game.find_key_spot(
                                    &Outdoor::default(),
                                    &game.vehicles.live[&1].saved.clone(),
                                    0, false,
                                    r,
                                )
                            })
                            .unwrap()
                            .0 == expected
                        })
                        .unwrap();
                    let mut car = game.vehicles.live[&1].saved.clone();
                    let mut scene = Outdoor::default();
                    let mut writes = vec![];
                    game.zone_car_cargo(
                        &mut car,
                        &content.scripts[model],
                        kind,
                        &mut scene,
                        &mut Rng::new(seed),
                        &mut writes,
                    )
                    .unwrap();
                    let matches_key = |i: &ItemRecord| {
                        i.key().is_some_and(|k| k.key_id == id)
                            || i.bag().is_some_and(|b| {
                                b.contents
                                    .items
                                    .iter()
                                    .any(|nested| nested.key().is_some_and(|k| k.key_id == id))
                            })
                    };
                    let glove_count = writes
                        .iter()
                        .filter(|w| w.key == Key::Meta(name.to_string()))
                        .map(|w| {
                            ItemContainerData::decode(w.value.as_deref().unwrap())
                                .unwrap()
                                .items
                                .into_iter()
                                .filter(matches_key)
                                .count()
                        })
                        .sum::<usize>();
                    assert_eq!(glove_count, usize::from(expected == Location::Glove));
                    assert_eq!(
                        car.ignition
                            .and_then(|bytes| ItemRecord::from_bytes(bytes).ok())
                            .as_ref()
                            .is_some_and(matches_key),
                        expected == Location::Ignition
                    );
                    assert_eq!(
                        scene
                            .edits
                            .iter()
                            .filter_map(|e| e.insert.as_ref())
                            .any(matches_key),
                        expected == Location::Nearby
                    );
                    if expected == Location::Nearby {
                        scene
                            .publish(&mut game, "story:zone:test:key-floor", writes)
                            .unwrap();
                    }
                }
            }
            let reg = game.inventory.catalog().lookup("Base.CarKey").unwrap();
            let ring = game
                .story_vehicle_key(reg, id, Some("Base.KeyRing"), None)
                .remove(0);
            assert_eq!(
                ring.bag().unwrap().contents.items[0].key().unwrap().key_id,
                id
            );
        }
    }

    #[test]
    fn zone_key_carrier_and_nearest_building() {
        let media = nec_game::find_media_dir().unwrap();
        let data = nec_game::GameData::load(&media, "Muldraugh, KY").unwrap();
        let content = Arc::new(VehicleContent::load(&media, "Muldraugh, KY"));
        let mut game = Game::new(data.inventory(Box::new(nec_persist::MemoryStore::new()), 523));
        game.set_world(data.world.clone());
        game.set_outfits(data.outfit_items.clone(), data.population.table.clone());
        game.live_population = Arc::new(data.population.clone());
        game.set_sandbox(
            data.population
                .sandbox
                .clone()
                .overridden_by("KeyLootNew = 0,"),
        );
        game.set_vehicle_content(
            content,
            VehicleRules::default().overlay("VehicleEasyUse = false,"),
        )
        .unwrap();
        let mut rng = Rng::new(54);
        let script = &game.vehicles.content.scripts["Base.PickUpTruck_Camo"];
        assert_eq!(script.special_key_ring_chance, 60);
        assert_eq!(script.special_key_rings.len(), 7);
        let mut styles = std::collections::HashSet::new();
        let mut draws = Rng::new(73);
        for _ in 0..256 {
            assert!(zone_ring(script, Location::Ignition, 4., &mut draws).is_none());
            assert!(zone_ring(script, Location::Glove, 0., &mut draws).is_none());
            let name = zone_ring(script, Location::Nearby, 4., &mut draws).unwrap();
            assert!(game.inventory.catalog().lookup(name).is_some());
            styles.insert(name.to_owned());
        }
        assert_eq!(styles.len(), 7);
        for name in styles {
            let reg = game.inventory.catalog().lookup("Base.CarKey").unwrap();
            let item = game.story_vehicle_key(reg, 88, Some(&name), None).remove(0);
            assert_eq!(
                item.registry_id(),
                game.inventory.catalog().lookup(&name).unwrap()
            );
            assert_eq!(
                item.bag().unwrap().contents.items[0].key().unwrap().key_id,
                88
            );
        }
        let mut scene = Outdoor::default();
        scene
            .actor(&game, (10990, 10241, 0), "OfficeWorker", 0, &mut rng)
            .unwrap();
        let actor = scene
            .actor(&game, (10974, 10241, 0), "OfficeWorker", 0, &mut rng)
            .unwrap();
        let mut car = None;
        for seed in 1..=16 {
            let mut writes = vec![];
            let saved = game
                .stage_outdoor_car(
                    "Base.Van",
                    "zone",
                    Some((10979, 10245, true)),
                    "story:zone:test:van:car".into(),
                    &mut Rng::new(seed),
                    &mut writes,
                    Some((Kind::VanCamp, &mut scene)),
                )
                .unwrap()
                .unwrap();
            if !scene.carrier_keys.is_empty() {
                car = Some((saved, writes));
                break;
            }
        }
        let (saved, writes) = car.unwrap();
        assert_eq!(scene.carrier_keys.len(), 1);
        assert!(game
            .find_key_spot(&scene, &saved, 0, false, &mut rng)
            .unwrap()
            .is_none());
        let matches = |i: &ItemRecord| i.key().is_some_and(|k| k.key_id == saved.key_id);
        let key = &scene.carrier_keys[&actor][0];
        assert!(
            matches(key)
                || key
                    .bag()
                    .is_some_and(|b| b.contents.items.iter().any(matches))
        );
        assert!(scene.edits.is_empty() && saved.ignition.is_none());
        scene
            .publish(&mut game, "story:zone:test:van", writes)
            .unwrap();
        assert!(game
            .zone_house_key(saved.position, &mut rng)
            .unwrap()
            .is_none());
        game.set_sandbox(
            data.population
                .sandbox
                .clone()
                .overridden_by("KeyLootNew = 4,"),
        );
        let pos = [12311., 2017., 0.];
        let building = data.world.nearest_building(pos[0], pos[1]).unwrap();
        let house = game.zone_house_key(pos, &mut rng).unwrap().unwrap();
        let lock = nec_game::building_keys::lock_id(
            game.inventory.store_mut(),
            building,
            game.zombie_seed,
        )
        .unwrap();
        assert_eq!(house.key().unwrap().key_id, lock);
        let reg = game.inventory.catalog().lookup("Base.CarKey").unwrap();
        for ring in [false, true] {
            let mut keys = game.story_vehicle_key(
                reg,
                saved.key_id,
                ring.then_some("Base.KeyRing"),
                Some(house.clone()),
            );
            if ring {
                keys = keys[0].bag().unwrap().contents.items;
            }
            assert_eq!(keys.len(), 2);
            assert!(matches(&keys[0]));
            assert_eq!(keys[1], house);
        }
    }

    #[test]
    fn zone_key_branches() {
        use Kind::*;
        let mut rng = Rng::new(731);
        let mut seen = [false; 4];
        let mut survival = [false; 3];
        for _ in 0..512 {
            assert_eq!(
                key_roll(HunterCamp, true, true, 4., &mut rng),
                (Location::None, false)
            );
            assert_eq!(
                key_roll(HunterCamp, false, true, 0., &mut rng),
                (Location::Glove, false)
            );
            assert_eq!(
                key_roll(HillbillyHoedown, false, false, 0., &mut rng),
                (Location::Glove, false)
            );
            assert_eq!(
                key_roll(HunterCamp, false, false, 0., &mut rng),
                (Location::None, false)
            );
            let (loc, wire) = key_roll(SurvivalistCamp, false, false, 0., &mut rng);
            survival[if wire {
                0
            } else if loc == Location::Glove {
                1
            } else {
                2
            }] = true;
            let loc = key_roll(VanCamp, false, false, 1., &mut rng).0;
            seen[match loc {
                Location::None => 0,
                Location::Glove => 1,
                Location::Ignition => 2,
                Location::Nearby => 3,
                Location::Carrier(_) | Location::Storage(..) => unreachable!(),
            }] = true;
        }
        assert_eq!(seen, [true; 4]);
        assert_eq!(survival, [true; 3]);
    }
}
