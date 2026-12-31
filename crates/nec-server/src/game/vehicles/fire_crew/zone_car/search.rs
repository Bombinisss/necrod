//! BaseVehicle.addKeyToSquare scans each column in a separately chosen direction.
use super::*;
use nec_proto::inventory::ContainerId;
use std::collections::BTreeMap;

mod rings;

fn accepts_key(kind: &str) -> bool {
    matches!(
        kind,
        "counter"
            | "officedrawers"
            | "shelves"
            | "desk"
            | "filingcabinet"
            | "locker"
            | "metal_shelves"
            | "tent"
            | "shelter"
            | "sidetable"
            | "plankstash"
            | "wardrobe"
            | "dresser"
    )
}

fn contains_key(items: &[ItemRecord], key: i16) -> bool {
    items.iter().any(|i| {
        i.registry_id() == key
            || i.bag()
                .is_some_and(|b| contains_key(&b.contents.items, key))
    })
}

// Stock uses case-sensitive substring tests, including distinct Pickup and PickUp spellings.
fn compatible(name: &str, model: &str, skin: i32, types: &[String], rng: &mut Rng) -> bool {
    let outfit = |patterns: &[&str]| patterns.iter().any(|p| name.contains(p));
    let car = |patterns: &[&str]| patterns.iter().any(|p| model.contains(p));
    if name.is_empty()
        || model.contains("Burnt")
        || matches!(model, "Trailer" | "TrailerAdvert")
        || outfit(&["Inmate", "Backpacker", "Stripper", "Naked"])
        || matches!(
            name,
            "Bathrobe" | "Bedroom" | "Hobbo" | "HockeyPyscho" | "HospitalPatient" | "Swimmer"
        )
    {
        return false;
    }
    if name.contains("Survivalist") {
        return true;
    }
    // VehicleScript.hasZombieType uses Java reference identity in 42.23.0.
    // Named residents clone a separately parsed XML outfit. No such name
    // shares a script string, and a configured list disables model fallback.
    if !types.is_empty() {
        return false;
    }
    for special in ["Fire", "Police", "Spiffo"] {
        if name.contains(special) || model.contains(special) {
            return name.contains(special) && model.contains(special);
        }
    }
    if model.contains("Ranger") || model.contains("Lights") && skin == 0 {
        return name.contains("Ranger");
    }
    if model.contains("Lights") && skin == 1
        || model.contains("VanSpecial") && skin == 0
        || model.contains("Fossoil")
    {
        return outfit(&[
            "ConstructionWorker",
            "Fossoil",
            "Foreman",
            "Mechanic",
            "MetalWorker",
        ]);
    }
    if name.contains("Postal") {
        return model.contains("Mail") || model.contains("VanSpecial") && skin == 2;
    }
    if model.contains("Mccoy") || model.contains("VanSpecial") && skin == 1 {
        return outfit(&["Foreman", "Mccoy"]);
    }
    if model.contains("Taxi") {
        return name.contains("Generic");
    }
    if outfit(&["Cook", "Security", "Waiter"]) {
        return car(&["Normal", "Small"]);
    }
    if outfit(&["Farmer", "Fisherman", "Hunter"]) {
        return car(&["Pickup", "OffRoad", "SUV"]);
    }
    if name.contains("Teacher") {
        return car(&["Normal", "Small", "StationWagon", "SUV"]);
    }
    if outfit(&["Young", "Student"]) && (!model.contains("Small") || rng.below(2) != 0) {
        return false;
    }
    if car(&["Luxury", "Modern", "SUV"]) {
        return outfit(&[
            "Classy",
            "Doctor",
            "Dress",
            "Generic",
            "Golfer",
            "OfficeWorker",
            "Foreman",
            "Priest",
            "Thug",
            "Trader",
            "FitnessInstructor",
        ]);
    }
    if model.contains("Sports") {
        return outfit(&[
            "Classy",
            "Doctor",
            "Dress",
            "Generic",
            "Golfer",
            "OfficeWorker",
            "Trader",
            "Bandit",
            "Biker",
            "Redneck",
            "Veteran",
            "Thug",
            "Foreman",
        ]);
    }
    if car(&["Small", "StationWagon"])
        && outfit(&["Foreman", "Classy", "Doctor", "Golfer", "Trader", "Biker"])
    {
        return false;
    }
    if car(&["Pickup", "Van"]) && outfit(&["Classy", "Doctor", "Golfer", "Trader"]) {
        return false;
    }
    if outfit(&["ConstructionWorker", "Fossoil"]) {
        return car(&["Pickup", "Offroad"]);
    }
    if model.contains("OffRoad") {
        return outfit(&[
            "Classy", "Doctor", "Generic", "Golfer", "Foreman", "Trader", "Biker", "Redneck",
        ]);
    }
    if outfit(&["Redneck", "Thug", "Veteran"]) {
        return car(&["Normal", "Pickup", "Offroad", "Small"]);
    }
    !name.contains("Biker") || car(&["Normal", "Pickup", "Offroad"])
}

impl Game {
    pub(super) fn find_key_spot(
        &mut self,
        scene: &Outdoor,
        vehicle: &Saved,
        staged: usize,
        crashed: bool,
        rng: &mut Rng,
    ) -> io::Result<Option<Location>> {
        let (cx, cy) = (
            vehicle.position[0].floor() as i32,
            vehicle.position[1].floor() as i32,
        );
        let content = self.vehicles.content.clone();
        let types = content
            .scripts
            .get(&vehicle.script)
            .map_or(&[][..], |script| script.zombie_types.as_slice());
        let mut occupants = BTreeMap::<_, Vec<_>>::new();
        let mut add = |id: i16, x: f32, y: f32, z: i8, outfit: i32| {
            let pos = (x.floor() as i32, y.floor() as i32);
            if z == scene.level && (pos.0 - cx).abs() <= 10 && (pos.1 - cy).abs() <= 10 && outfit != 0 {
                occupants.entry(pos).or_default().push((id, outfit));
            }
        };
        for (z, floor) in self.zombies.living() {
            if self.zombies.ordinary_identity(z.id).is_some() {
                if let Some(packet) = self.zombies.packet(z.id) {
                    add(z.id, z.x, z.y, floor, packet.outfit_id);
                }
            }
        }
        for p in scene.packets.iter().take(staged) {
            add(p.id, p.x, p.y, p.z.unwrap_or(0), p.outfit_id);
        }
        for group in occupants.values_mut() {
            group.sort_unstable();
        }
        let key = self
            .inventory
            .catalog()
            .lookup("Base.CarKey")
            .ok_or_else(|| io::Error::other("missing vehicle key"))?;
        let mut checked = std::collections::HashSet::new();
        let world = self.map.clone();
        let search = || {
            for _ in 0..3 {
                let dx = if rng.below(2) == 0 { 1 } else { -1 };
                for ix in -10..10 {
                    let x = cx + ix * dx;
                    let dy = if rng.below(100) < 50 { 1 } else { -1 };
                    for iy in -10..10 {
                        let y = cy + iy * dy;
                        if !crashed
                            && checked.insert((x, y))
                            && !scene.clean_squares.contains(&(x, y, i32::from(scene.level)))
                        {
                            if let Some(index) = self.key_storage(scene, x, y, key)? {
                                return Ok(Some(Location::Storage(x, y, index)));
                            }
                        }
                        if let Some(group) = occupants.get(&(x, y)) {
                            for &(id, outfit) in group {
                                let (_, i, _) = nec_game::outfit_table::unpack(outfit);
                                if let Some(name) = self.live_population.table.name_at(i as usize) {
                                    if compatible(
                                        name,
                                        &vehicle.script,
                                        vehicle.skin as i32,
                                        types,
                                        rng,
                                    ) {
                                        return Ok(Some(Location::Carrier(id)));
                                    }
                                }
                            }
                        }
                    }
                }
            }
            Ok(None)
        };
        match world {
            Some(w) => w.with_square_reads(search),
            None => Ok(None),
        }
    }

    fn key_storage(
        &mut self,
        scene: &Outdoor,
        x: i32,
        y: i32,
        key: i16,
    ) -> io::Result<Option<i16>> {
        let Some(world) = &self.map else {
            return Ok(None);
        };
        let Some(sq) = world.square(x, y, i32::from(scene.level)) else {
            return Ok(None);
        };
        if sq
            .room
            .as_deref()
            .is_some_and(|name| self.inventory.is_shop_room(name))
        {
            return Ok(None);
        }
        // Moved furniture is already explored in ISMoveableSpriteProps.
        // Generated stashes and camp props can be unopened.
        let authored = sq
            .sprites
            .iter()
            .enumerate()
            .filter_map(|(index, &sprite)| {
                world
                    .tiles()
                    .containers_of(sprite)
                    .and_then(|c| c.primary.as_deref())
                    .is_some_and(accepts_key)
                    .then_some(index as i16)
            });
        let generated =
            self.object_rows((x, y, i32::from(scene.level)))
                .iter()
                .enumerate()
                .filter_map(|(local, row)| match &row.form {
                    crate::game::topology::Form::StashStorage { kind } if accepts_key(kind) => {
                        Some(sq.dynamic_index(local) as i16)
                    }
                    crate::game::topology::Form::Furniture { storage: Some((kind, _)) }
                        if row.name == "Trash" && accepts_key(kind) =>
                    {
                        Some(sq.dynamic_index(local) as i16)
                    }
                    _ => None,
                });
        let candidates: Vec<_> = authored.chain(generated).collect();
        for index in candidates {
            // Earlier vehicles in this scene have not committed their items yet.
            if scene.edits.iter().any(|edit| {
                edit.container == storage_id(x, y, scene.level, index)
                    && edit
                        .insert
                        .as_ref()
                        .is_some_and(|item| contains_key(std::slice::from_ref(item), key))
            }) {
                continue;
            }
            let records = match self.inventory.object_containers(x, y, i32::from(scene.level), index) {
                Ok(list) => list,
                Err(nec_game::inventory::Reject::NoSuchContainer(_)) => continue,
                Err(e) => return Err(io::Error::other(format!("zone key storage: {e:?}"))),
            };
            if records.first().is_some_and(|data| {
                !data.explored && accepts_key(&data.kind) && !contains_key(&data.items, key)
            }) {
                return Ok(Some(index));
            }
        }
        Ok(None)
    }
}

pub(super) fn storage_id(x: i32, y: i32, z: i8, index: i16) -> ContainerId {
    ContainerId::ObjectContainer {
        x,
        y,
        z,
        index,
        container_index: 0,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn zone_key_match_filters() {
        let mut rng = Rng::new(213);
        for (outfit, model, expected) in [
            ("OfficeWorker", "Base.Van", true),
            ("Survivalist04", "Base.OffRoad", true),
            ("Backpacker", "Base.VanSeats", false),
            ("Evacuee", "Base.Van", true),
            ("Farmer", "Base.PickUpTruck", false),
            ("Farmer", "Base.OffRoad", true),
            ("Hunter", "Base.SUV", true),
            ("Police", "Base.Van", false),
            ("Inmate", "Base.CarNormal", false),
            ("Teacher", "Base.CarStationWagon", true),
            ("Teacher", "Base.Van", false),
        ] {
            assert_eq!(
                compatible(outfit, model, 0, &[], &mut rng),
                expected,
                "{outfit} {model}"
            );
        }
        let list = ["Postal".to_owned()];
        for (name, allowed) in [
            ("OfficeWorker", false),
            ("Postal", false),
            ("PostalWorker", false),
            ("Survivalist04", true),
            ("Backpacker", false),
        ] {
            assert_eq!(
                compatible(name, "Base.VanMail", 0, &list, &mut rng),
                allowed
            );
        }
        for name in [
            "Bathrobe",
            "Bedroom",
            "Hobbo",
            "HockeyPyscho",
            "HospitalPatient",
            "Swimmer",
            "Inmate02",
            "Naked",
            "Stripper",
            "Backpacker",
        ] {
            assert!(!compatible(
                name,
                "Base.Van",
                0,
                &[name.to_owned()],
                &mut rng
            ));
        }
        assert!(accepts_key("shelter") && accepts_key("metal_shelves"));
        assert!(!accepts_key("fridge") && !accepts_key("crate"));
    }

    #[test]
    fn zone_key_storage_and_existing_carrier() {
        let media = nec_game::find_media_dir().unwrap();
        let data = nec_game::GameData::load(&media, "Muldraugh, KY").unwrap();
        let content = Arc::new(VehicleContent::load(&media, "Muldraugh, KY"));
        let (store, fail) = nec_game::fixtures::store_with_failure_injection(Box::new(
            nec_persist::MemoryStore::new(),
        ));
        let mut game = Game::new(data.inventory(store, 3837));
        game.set_world(data.world.clone());
        game.set_outfits(data.outfit_items.clone(), data.population.table.clone());
        game.live_population = Arc::new(data.population.clone());
        game.set_sandbox(
            data.population
                .sandbox
                .clone()
                .overridden_by("KeyLootNew = 0,"),
        );
        let rules = VehicleRules::default().overlay("VehicleEasyUse = false,");
        game.set_vehicle_content(content.clone(), rules).unwrap();
        let mut rng = Rng::new(394);
        let mut actors = Outdoor::default();
        let id = actors
            .actor(&game, (10974, 10242, 0), "OfficeWorker", 0, &mut rng)
            .unwrap();
        actors
            .publish(&mut game, "story:zone:test:prior", vec![])
            .unwrap();
        let stage = |game: &mut Game, x, y| {
            for seed in 1..=64 {
                let mut writes = vec![];
                let mut plan = Outdoor::default();
                let car = game
                    .stage_outdoor_car(
                        "Base.Van",
                        "zone",
                        Some((x, y, true)),
                        format!("story:zone:test:{x}:car"),
                        &mut Rng::new(seed),
                        &mut writes,
                        Some((Kind::HunterCamp, &mut plan)),
                    )
                    .unwrap()
                    .unwrap();
                if !plan.carrier_keys.is_empty() || !plan.edits.is_empty() {
                    return (car, plan, writes);
                }
            }
            panic!("no nearby key destination at {x},{y}")
        };
        let (car, plan, writes) = stage(&mut game, 10979, 10245);
        assert_eq!(*plan.carrier_keys.keys().next().unwrap(), id);
        assert!(game.story_keys.is_empty());
        fail();
        assert!(plan
            .publish(&mut game, "story:zone:test:failed", writes)
            .is_err());
        assert!(
            game.story_keys.is_empty()
                && game
                    .inventory
                    .store()
                    .meta("story:zone:test:failed")
                    .is_none()
        );
        let (retry, plan, writes) = stage(&mut game, 10979, 10245);
        assert_eq!(car.key_id, retry.key_id);
        plan.publish(&mut game, "story:zone:test:carrier", writes)
            .unwrap();
        game.publish_story_vehicle(Some(retry));
        let (second, plan, writes) = stage(&mut game, 10979, 10236);
        assert_ne!(second.key_id, car.key_id);
        assert!(plan.carrier_keys.contains_key(&id));
        plan.publish(&mut game, "story:zone:test:second", writes)
            .unwrap();
        let expected = [car.key_id, second.key_id];
        game.publish_story_vehicle(Some(second));
        let gift = game.story_keys[&id].clone();
        assert_eq!(gift.len(), 2);
        for (item, expected_id) in gift.iter().zip(expected) {
            let bag = item.bag();
            let k = bag.as_ref().map_or(item, |b| &b.contents.items[0]);
            assert_eq!(k.key().unwrap().key_id, expected_id);
        }
        let (stored, plan, writes) = stage(&mut game, 10744, 9410);
        let container = plan.edits[0].container.clone();
        let key = plan.edits[0].insert.clone().unwrap();
        assert_eq!(key.key().unwrap().key_id, stored.key_id);
        assert!(!game.inventory.is_explored(&container).unwrap());
        plan.publish(&mut game, "story:zone:test:storage", writes)
            .unwrap();
        game.publish_story_vehicle(Some(stored.clone()));
        let reg = game.inventory.catalog().lookup("Base.CarKey").unwrap();
        let ContainerId::ObjectContainer { x, y, index, .. } = container else {
            panic!("expected map storage")
        };
        assert_ne!(
            game.key_storage(&Outdoor::default(), x, y, reg).unwrap(),
            Some(index)
        );
        let mut restored = Game::new(game.inventory);
        restored.set_outfits(data.outfit_items.clone(), data.population.table.clone());
        restored.live_population = Arc::new(data.population.clone());
        restored.set_world(data.world.clone());
        restored.set_vehicle_content(content, rules).unwrap();
        restored.load_ordinary_zombies().unwrap();
        assert_eq!(restored.story_keys.len(), 1);
        let (&actor, record) = restored.story_keys.iter().next().unwrap();
        assert_eq!(record, &gift);
        let pkt = restored.zombies.packet(actor).unwrap();
        let pos = (pkt.x, pkt.y, pkt.z.unwrap_or(0));
        let corpse = restored.inventory.next_corpse_id().unwrap();
        restored.zombie_died(actor, pos, 1, 0.);
        let (_, body, _) = restored
            .inventory
            .corpse_at(
                pos.0 as i32,
                pos.1 as i32,
                0,
                (corpse, nec_proto::lifecycle::DEAD_BODY_TYPE),
            )
            .unwrap();
        for item in gift {
            assert_eq!(body.items.iter().filter(|i| **i == item).count(), 1);
        }
        assert!(!restored.inventory.is_explored(&container).unwrap());
        let before = restored.inventory.items_in(&container).unwrap();
        assert_eq!(before, [key.clone()]);
        let loot = restored.inventory.open_container(&container).unwrap();
        assert_eq!(loot.iter().filter(|i| **i == key).count(), 1);
        assert!(
            loot.len() > 1,
            "normal first-open loot absent at {container:?}"
        );
        assert_eq!(loot, restored.inventory.open_container(&container).unwrap());
        assert!(restored.inventory.is_explored(&container).unwrap());
        let ring = restored.story_vehicle_key(reg, 1234, Some("Base.KeyRing"), None);
        assert!(contains_key(&ring, reg));
        assert!(restored
            .find_key_spot(&Outdoor::default(), &stored, 0, true, &mut rng)
            .unwrap()
            .is_none());
        let next = restored
            .find_key_spot(&Outdoor::default(), &stored, 0, false, &mut rng)
            .unwrap();
        let Some(Location::Storage(x, y, index)) = next else {
            panic!("expected a second eligible container")
        };
        let mut setup = Outdoor::default();
        setup.storage_record(storage_id(x, y, 0, index), ring[0].clone());
        setup
            .publish(&mut restored, "story:zone:test:ring", vec![])
            .unwrap();
        assert!(!restored
            .inventory
            .is_explored(&storage_id(x, y, 0, index))
            .unwrap());
        assert_ne!(
            restored
                .key_storage(&Outdoor::default(), x, y, reg)
                .unwrap(),
            Some(index)
        );
        let next = restored
            .find_key_spot(&Outdoor::default(), &stored, 0, false, &mut rng)
            .unwrap();
        let Some(Location::Storage(x, y, index)) = next else {
            panic!("expected fresh storage")
        };
        let loc = storage_id(x, y, 0, index);
        restored.inventory.open_container(&loc).unwrap();
        assert!(restored.inventory.is_explored(&loc).unwrap());
        assert_ne!(
            restored
                .key_storage(&Outdoor::default(), x, y, reg)
                .unwrap(),
            Some(index)
        );
    }

    #[test]
    fn zone_key_dynamic_storage_and_shop() {
        let media = nec_game::find_media_dir().unwrap();
        let data = nec_game::GameData::load(&media, "Muldraugh, KY").unwrap();
        let mut game = Game::new(data.inventory(Box::new(nec_persist::MemoryStore::new()), 19));
        game.set_world(data.world.clone());
        let reg = game.inventory.catalog().lookup("Base.CarKey").unwrap();
        let mut scene = Outdoor::default();
        let (x, y, room) = (10735..10755)
            .find_map(|x| {
                (9400..9420).find_map(|y| {
                    let square = data.world.square(x, y, 0)?;
                    let room = square.room.as_ref()?;
                    (game.key_storage(&scene, x, y, reg).unwrap().is_none()
                        && !game.inventory.is_shop_room(room)
                        && !room.is_empty())
                    .then(|| (x, y, room.clone()))
                })
            })
            .unwrap();
        let at = (x, y, 0);
        let mut placed = crate::game::stashes::StashFurniture::default();
        game.stage_storage_fixture(at, 1, "plankstash", true, &mut placed)
            .unwrap();
        let index = placed.fixtures[0].site.3;
        let mut moved = placed.squares[&at][0].clone();
        moved.id += 1;
        moved.form = crate::game::topology::Form::Furniture {
            storage: Some(("desk".into(), 25)),
        };
        placed.squares.get_mut(&at).unwrap().push(moved);
        let container = storage_id(x, y, 0, index);
        game.commit_topology_records(
            placed.squares.into_iter().collect(),
            &[],
            vec![],
            None,
            |inv, records, _| {
                inv.commit_household_storage(
                    &[],
                    None,
                    &placed.fixtures,
                    vec![],
                    records,
                    &Default::default(),
                    &mut |_, _| Ok(None),
                )
            },
        )
        .unwrap();
        assert_eq!(game.key_storage(&scene, x, y, reg).unwrap(), Some(index));
        let table = format!("local distributionTable = {{ {room} = {{ isShop = true }} }}");
        game.inventory
            .set_loot_tables(nec_game::loot::LootTables::parse(&table, ""));
        assert!(game.inventory.is_shop_room(&room));
        assert_eq!(game.key_storage(&scene, x, y, reg).unwrap(), None);
        game.inventory
            .set_loot_tables(nec_game::loot::LootTables::parse(
                "local distributionTable = {}",
                "",
            ));
        assert_eq!(game.key_storage(&scene, x, y, reg).unwrap(), Some(index));
        let ring = game
            .story_vehicle_key(reg, 12345, Some("Base.KeyRing"), None)
            .remove(0);
        scene.storage_record(container.clone(), ring.clone());
        assert_eq!(game.key_storage(&scene, x, y, reg).unwrap(), None);
        scene
            .publish(&mut game, "story:zone:test:dynamic", vec![])
            .unwrap();
        assert!(!game.inventory.is_explored(&container).unwrap());
        assert_eq!(
            game.key_storage(&Outdoor::default(), x, y, reg).unwrap(),
            None
        );
        let items = game.inventory.open_container(&container).unwrap();
        assert_eq!(items.iter().filter(|item| **item == ring).count(), 1);
        assert_eq!(game.inventory.open_container(&container).unwrap(), items);
    }
}
