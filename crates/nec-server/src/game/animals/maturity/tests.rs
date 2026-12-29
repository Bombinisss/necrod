use super::*;
use crate::game::animals::{
    animal_chunk_at, populate_species, AnimalRules, Job, Operation, PREFIX, STATE,
};
use crate::game::{Target, VehicleRules};
use nec_game::{fixtures::store_with_failure_injection, inventory::Move, GameData};
use nec_persist::{Key, SqliteStore, StoreWrite};
use nec_proto::{
    animal::AnimalAllele,
    inventory::ContainerId,
    item::ItemRecord,
    services::{put_i16, put_i32, put_utf},
    timed_action::TimedRequest,
    PacketType,
};
use std::path::PathBuf;

fn media() -> PathBuf {
    nec_game::find_media_dir().expect("stock media fixtures")
}

pub(in crate::game::animals) fn request(kind: &str, args: &[(&str, u8, &[u8])]) -> TimedRequest {
    let mut arguments = Vec::new();
    put_i32(&mut arguments, args.len() as i32);
    for (key, tag, value) in args {
        arguments.push(1);
        put_utf(&mut arguments, key);
        arguments.push(*tag);
        arguments.extend_from_slice(value);
    }
    TimedRequest {
        kind: kind.into(),
        name: String::new(),
        object: None,
        equip: None,
        wear_item: None,
        lock: None,
        health: None,
        arguments,
    }
}

pub(in crate::game::animals) fn hutch_argument(game: &Game, at: At) -> Vec<u8> {
    let mut wire = vec![1];
    put_i16(&mut wire, game.hutch_host(at).unwrap().0 as i16);
    put_i32(&mut wire, at.0);
    put_i32(&mut wire, at.1);
    wire.push(at.2 as u8);
    wire
}

pub(in crate::game::animals) fn drop_onto_floor(
    game: &mut Game,
    actor: i16,
    id: i32,
    at: At,
) -> ItemRecord {
    game.sample_carried_food_clock();
    game.inventory
        .apply(
            &[Move {
                source: ContainerId::PlayerInventory { player: actor },
                destination: ContainerId::Floor {
                    x: at.0,
                    y: at.1,
                    z: at.2 as i8,
                    squares: Vec::new(),
                },
                item_id: id,
                offset: Some((0.5, 0.5, 0.0)),
            }],
            &[],
            true,
        )
        .unwrap();
    game.inventory
        .floor_items_at(at)
        .into_iter()
        .find(|wrapper| wrapper.record.id() == id)
        .unwrap()
        .record
}

fn stored_row(data: &[u8], id: i16) -> (Reader<'_>, Reader<'_>) {
    let mut wire = Reader::new(data);
    assert_eq!(
        (
            wire.i32().unwrap(),
            wire.i32().unwrap(),
            wire.i16().unwrap()
        ),
        (0, 1, id)
    );
    let length = wire.i32().unwrap() as usize;
    let body = data.len() - 4 - length;
    let saved = Reader::new(&data[body..body + length]);
    assert_eq!(&data[body + length..], &0_i32.to_be_bytes());
    (Reader::new(&data[wire.consumed()..body]), saved)
}

fn check_saved(
    mut read: Reader<'_>,
    record: &Record,
    species: &Species,
    age: f64,
    carried_snapshot: bool,
) {
    let position = read.take(16).unwrap();
    assert_eq!(position, [0; 16]);
    read.take(16 + nec_proto::player::STAT_COUNT * 4).unwrap();
    assert_eq!(read.utf().unwrap(), record.kind);
    assert_eq!(read.utf().unwrap(), species.breed);
    assert_eq!(read.utf().unwrap(), record.name);
    assert_eq!(read.i32().unwrap(), 0);
    let item = if let Place::Item(item) = record.place {
        item
    } else {
        -1
    };
    assert_eq!(read.i32().unwrap(), item);
    assert_eq!(read.bool().unwrap(), record.is_female(species));
    assert_eq!(read.i32().unwrap(), record.id);
    let has_size_gene = record.genome.iter().any(|row| {
        AnimalGene::read(&mut Reader::new(row)).unwrap().name == "maxsize"
    });
    let added_size_gene = if carried_snapshot && !has_size_gene {
        species.carried_definition.and_then(|definition| definition.size_gene_range)
    } else {
        None
    };
    assert_eq!(read.i32().unwrap(), record.genome.len() as i32 + i32::from(added_size_gene.is_some()));
    for expected in &record.genome {
        assert_eq!(AnimalGene::read(&mut read).unwrap().encode(), *expected);
    }
    if let Some((min, max)) = added_size_gene {
        let gene = AnimalGene::read(&mut read).unwrap();
        assert_eq!(gene.name, "maxsize");
        assert!(gene.alleles.iter().all(|allele| (min..=max).contains(&allele.value)));
    }
    assert_eq!(read.bool().unwrap(), record.tied.is_some());
    if let Some((x, y)) = record.tied {
        assert_eq!((read.i32().unwrap(), read.i32().unwrap()), (x, y));
    }
    assert_eq!(read.i32().unwrap(), record.age_days(age));
    assert_eq!(read.f64().unwrap(), record.age_hours(age));
    read.take(12).unwrap();
    assert_eq!(read.i32().unwrap(), record.mother.unwrap_or(-1));
}

fn check_baseline(
    data: &[u8],
    id: i16,
    record: &Record,
    species: &Species,
    age: f64,
    vehicle: Option<i16>,
) {
    let (mut wire, saved) = stored_row(data, id);
    assert_ne!(wire.i16().unwrap() & 4, 0);
    assert_eq!(wire.u8().unwrap(), 0);
    if let Some(vehicle) = vehicle {
        assert_eq!(
            (wire.u8().unwrap(), wire.u8().unwrap(), wire.i16().unwrap()),
            (35, 2, vehicle)
        );
    } else {
        assert_eq!((wire.u8().unwrap(), wire.u8().unwrap()), (0, 0));
    }
    wire.take(26).unwrap();
    assert_eq!(wire.utf().unwrap(), species.kind);
    assert_eq!(wire.utf().unwrap(), species.breed);
    check_saved(saved, record, species, age, false);
}

fn check_unlink(packet: &crate::game::Outgoing, id: i16) {
    assert_eq!(packet.kind, PacketType::AnimalUpdateReliable);
    assert!(packet.ordered_with_profile);
    let mut read = Reader::new(&packet.payload);
    assert_eq!((read.i32().unwrap(), read.i16().unwrap()), (1, id));
    assert_eq!((read.i32().unwrap(), read.i32().unwrap()), (0, 0));
    read.finish().unwrap();
}

#[test]
fn hutch_exit_unlinks_warm_slots_once_before_inventory_or_world_placement() {
    let media = media();
    let data = GameData::load(&media, "Muldraugh, KY").unwrap();
    let (store, fail) = store_with_failure_injection(Box::new(nec_persist::MemoryStore::new()));
    let mut game = Game::new(data.inventory(store, 41));
    game.set_world(data.world.clone());
    game.load_topology(Some(&media)).unwrap();
    game.load_animals(Some(&media), &data.game_map, AnimalRules::default())
        .unwrap();
    let hutch_at = (10_764, 9_425, 0);
    let floor_at = (10_764, 9_423, 0);
    let chunk = animal_chunk_at(hutch_at.0, hutch_at.1);
    let floor_chunk = animal_chunk_at(floor_at.0, floor_at.1);
    for (actor, name) in [(1, "collector"), (2, "observer"), (3, "unrelated")] {
        game.prepare_character(actor, name, 0, &[], &[], &[])
            .unwrap();
        if actor == 3 {
            game.positions.insert(actor, (10_600.5, 9_400.5, 0.0));
        } else {
            game.positions.insert(actor, (10_764.5, 9_424.5, 0.0));
            game.note_animal_chunk(actor, chunk.0, chunk.1);
            game.note_animal_chunk(actor, floor_chunk.0, floor_chunk.1);
        }
    }
    let sprite = data
        .world
        .tiles()
        .sprite_id("location_farm_accesories_01_50")
        .unwrap();
    game.build_animal_fixture(1, hutch_at, sprite, "ChickenHutch", 100, &[], Vec::new())
        .unwrap();
    let [grabbed, released] = [109_i16, 110];
    for (id, slot) in [(grabbed, 2), (released, 3)] {
        let mut chick = game.newborn_animal(id, "chick".into(), hutch_at, game.world_age);
        chick.place = Place::Hutch(hutch_at);
        chick.hutch_slot = Some(slot);
        chick.mother = Some(88);
        chick.genome = vec![age_gene(1.0, 0.6)];
        game.commit_animal(id, chick, &[], Vec::new()).unwrap();
    }
    game.outbox.clear();
    game.tick_animals(0);
    for actor in [1, 2] {
        assert_eq!(
            game.animals.known[&actor],
            HashSet::from([grabbed, released])
        );
        let warm = game
            .outbox
            .iter()
            .find(|packet| {
                packet.target == Target::Player(actor)
                    && packet.kind == PacketType::AnimalUpdateReliable
            })
            .unwrap();
        assert!(warm.ordered_with_profile);
    }
    assert!(!game.animals.known[&3].contains(&grabbed));
    assert!(!game
        .outbox
        .iter()
        .any(|packet| packet.target == Target::Player(3)));
    game.outbox.clear();

    let hutch = hutch_argument(&game, hutch_at);
    let job = game
        .prepare_animal_action(
            1,
            &request(
                "ISHutchGrabAnimal",
                &[
                    ("character", 8, &[0, 1, 0]),
                    ("index", 0, &2_i32.to_be_bytes()),
                    ("hutch", 7, &hutch),
                ],
            ),
        )
        .unwrap();
    let before = game.animals.records[&grabbed].write().unwrap();
    let owners_bag = ContainerId::PlayerInventory { player: 1 };
    let observers_bag = ContainerId::PlayerInventory { player: 2 };
    fail();
    assert_eq!(
        game.finish_animal_action(1, job.clone()),
        Err("animal action transaction failed")
    );
    assert_eq!(game.animals.records[&grabbed].write().unwrap(), before);
    assert_eq!(game.inventory.store().get(&before.key), before.value);
    assert!(game.animals.known[&1].contains(&grabbed) && game.animals.known[&2].contains(&grabbed));
    assert!(game.inventory.items_in(&owners_bag).unwrap().is_empty());
    assert!(game.outbox.is_empty());

    game.finish_animal_action(1, job.clone()).unwrap();
    let carried = &game.animals.records[&grabbed];
    let Place::Item(item_id) = carried.place else {
        panic!("chick has one carried representation")
    };
    assert_eq!(carried.hutch_slot, None);
    assert_eq!(game.hutch_occupants(hutch_at), 1);
    assert_eq!(game.animals.records.len(), 2);
    let items = game.inventory.items_in(&owners_bag).unwrap();
    assert_eq!((items.len(), items[0].id()), (1, item_id));
    assert!(game.inventory.items_in(&observers_bag).unwrap().is_empty());
    let saved = items[0].tail_offset().unwrap();
    check_saved(
        Reader::new(&items[0].as_bytes()[saved..]),
        carried,
        &game.animals.species["chick"],
        game.world_age,
        true,
    );
    let inventory_position = game
        .outbox
        .iter()
        .position(|packet| {
            packet.target == Target::Player(1)
                && packet.kind == PacketType::AddInventoryItemToContainer
        })
        .unwrap();
    let mut unlink_count = 0;
    for (index, packet) in game.outbox.iter().enumerate() {
        assert_ne!(packet.target, Target::Player(3));
        assert_ne!(packet.kind, PacketType::AnimalOwnership);
        if matches!(
            packet.kind,
            PacketType::Equip | PacketType::AddInventoryItemToContainer
        ) {
            assert!(matches!(packet.target, Target::Player(1 | 2)));
        }
        if packet.kind == PacketType::AnimalUpdateReliable {
            assert!(index < inventory_position);
            assert!(matches!(packet.target, Target::Player(1 | 2)));
            check_unlink(packet, grabbed);
            unlink_count += 1;
        }
    }
    assert_eq!(unlink_count, 2);
    assert!(
        !game.animals.known[&1].contains(&grabbed) && !game.animals.known[&2].contains(&grabbed)
    );
    game.outbox.clear();
    assert_eq!(
        game.finish_animal_action(1, job),
        Err("animal kind or ownership changed during the action")
    );
    game.tick_animals(300);
    assert!(!game.outbox.iter().any(|packet| matches!(
        packet.kind,
        PacketType::AnimalUpdateReliable | PacketType::AnimalOwnership
    )));
    game.outbox.clear();

    let item = drop_onto_floor(&mut game, 1, item_id, floor_at);
    assert!(game.place_dropped_animal(floor_at, &item));
    game.tick_animals(600);
    assert_eq!(game.animals.records[&grabbed].place, Place::Ground);
    assert!(game.inventory.floor_items_at(floor_at).is_empty());
    assert!(game.inventory.items_in(&owners_bag).unwrap().is_empty());
    let baselines: Vec<_> = game
        .outbox
        .iter()
        .filter(|packet| packet.kind == PacketType::AnimalUpdateReliable)
        .collect();
    assert_eq!(baselines.len(), 2);
    for baseline in baselines {
        assert!(baseline.ordered_with_profile);
        check_baseline(
            &baseline.payload,
            grabbed,
            &game.animals.records[&grabbed],
            &game.animals.species["chick"],
            game.world_age,
            None,
        );
    }
    game.outbox.clear();

    // A direct owner change at the same coordinates must unlink the old
    // representation even when both observers still see the new square.
    let mut ground = game.animals.records[&released].clone();
    ground.place = Place::Ground;
    ground.hutch_slot = None;
    game.commit_animal(released, ground, &[], Vec::new())
        .unwrap();
    assert!(game
        .animals
        .known
        .values()
        .all(|ids| !ids.contains(&released)));
    game.tick_animals(900);
    assert_eq!(game.hutch_occupants(hutch_at), 0);
    assert_eq!(game.animals.records[&released].place, Place::Ground);
    assert_eq!(game.animals.records.len(), 2);
    assert_eq!(game.outbox.len(), 4);
    for actor in [1, 2] {
        let packets: Vec<_> = game
            .outbox
            .iter()
            .filter(|packet| packet.target == Target::Player(actor))
            .collect();
        assert_eq!(packets.len(), 2);
        check_unlink(packets[0], released);
        assert!(packets[1].ordered_with_profile);
        check_baseline(
            &packets[1].payload,
            released,
            &game.animals.records[&released],
            &game.animals.species["chick"],
            game.world_age,
            None,
        );
    }
}

fn age_gene(first: f32, second: f32) -> Vec<u8> {
    let name = String::from("agetogrow");
    let allele = |value, dominant| AnimalAllele {
        used: false,
        name: name.clone(),
        value,
        ratio: 0.0,
        dominant,
        disorder: String::new(),
    };
    AnimalGene {
        id: 42,
        name: name.clone(),
        alleles: [allele(first, true), allele(second, false)],
    }
    .encode()
}

#[test]
fn active_allele_survives_reload_independently_of_dominance() {
    let mut animal = Record::newborn(1, "rabdoe".into(), (10, 10, 0), 0.);
    let bytes = age_gene(0.8, 1.2);
    let mut gene = AnimalGene::read(&mut nec_proto::Reader::new(&bytes)).unwrap();
    // A mutation can invert dominance after expression was chosen.
    gene.alleles[0].dominant = false;
    gene.alleles[1].dominant = true;
    for (index, expected) in [(0, 0.8), (1, 1.2)] {
        gene.set_expressed(index);
        let encoded = gene.encode();
        let decoded = AnimalGene::read(&mut nec_proto::Reader::new(&encoded)).unwrap();
        assert_eq!(decoded, gene);
        animal.genome = vec![encoded];
        assert_eq!(super::age_value(&animal), expected);
        for reload in [false, true] {
            assert_eq!(super::super::needs::Needs::read(&animal, reload).unwrap().age_to_grow,
                Some(expected));
        }
    }
}

#[test]
fn legacy_unmarked_ranch_age_uses_dominance_before_reload() {
    let mut dam = Record::newborn(1, "rabdoe".into(), (10, 10, 0), -180. * 24.);
    dam.genome.push(age_gene(0.8, 1.2));
    let age = |restored| super::super::needs::Needs::read(&dam, restored)
        .unwrap().age_to_grow.unwrap();
    // Stock truncates the single-precision product 188.99998.
    assert_eq!(adjusted_days(180, age(false)), Some(188));
    assert_eq!(adjusted_days(180, age(true)), Some(171));
    assert_eq!(dam.age_days(0.), 180);
}

#[test]
fn size_matches_stock_initialization_daily_growth_and_saved_bounds() {
    let species = populate_species(&media());
    let ewe = &species["ewe"];
    assert_eq!(ewe.size_days, Some(360));
    let mut a = Record::newborn(1, "ewe".into(), (10, 10, 0), -5280.);
    a.updated = 0.;
    let mut genes = super::super::needs::Needs::default();
    let mut regular = a.clone();
    regular.clamp_size(ewe, genes);
    let used = 4.0 * regular.trailer_size(ewe);
    assert_eq!(used + regular.trailer_size(ewe), 500.0);
    regular.grow_size(ewe, genes, 221, None);
    assert!(used + regular.trailer_size(ewe) > 500.0);
    genes.max_size = Some(0.95);
    a.clamp_size(ewe, genes);
    assert_eq!(a.size(ewe), 0.95);
    a.grow_size(ewe, genes, 221, None);
    let reloaded = 4.0 * regular.trailer_size(ewe) + a.trailer_size(ewe);
    assert!((reloaded - 495.4125).abs() < 0.0001);
    assert_eq!(a.size(ewe), 0.95079166);
    a.grow_size(ewe, genes, 221, None);
    assert_eq!(a.size(ewe), 0.95079166);
    let mut restored: Record = serde_json::from_slice(&serde_json::to_vec(&a).unwrap()).unwrap();
    restored.clamp_size(ewe, genes);
    assert_eq!(restored.size(ewe), a.size(ewe));
    restored.health = 0.5;
    restored.grow_size(ewe, genes, 222, None);
    assert!((restored.size(ewe) - 0.9511875).abs() < 0.000001);
    restored.health = 1.;
    restored.grow_size(ewe, genes, 900, None);
    assert_eq!(restored.size(ewe), 1.3 * 0.95);
    genes.dwarf = true;
    restored.clamp_size(ewe, genes);
    assert_eq!(restored.size(ewe), 1.3 / 2.2 * 0.95);
    let mut lamb = Record::newborn(2, "lamb".into(), (10, 10, 0), 0.);
    lamb.clamp_size(&species["lamb"], genes);
    assert_eq!(lamb.size(&species["lamb"]), 1. / 1.5 * 0.95);
}

#[test]
fn all_stock_stage_rows_and_loaded_allele_boundaries_are_authored() {
    let media = media();
    let species = populate_species(&media);
    for (child, female, male, days, mother_min, sire_min) in [
        ("chick", "hen", "cockerel", 126, 2, 126),
        ("turkeypoult", "turkeyhen", "gobblers", 126, 126, 126),
        ("cowcalf", "cow", "bull", 180, 360, 300),
        ("lamb", "ewe", "ram", 180, 210, 180),
        ("piglet", "sow", "boar", 140, 210, 210),
        ("fawn", "doe", "buck", 60, 10, 10),
    ] {
        let stage = species[child]
            .stage
            .as_ref()
            .unwrap_or_else(|| panic!("{child}"));
        assert_eq!(
            (stage.days, stage.female.as_str(), stage.male.as_str()),
            (days, female, male)
        );
        assert_eq!(species[female].min_age_for_baby, Some(mother_min));
        assert_eq!(species[male].min_age_for_baby, Some(sire_min));
        assert!(species[female].stage.is_none() && species[male].stage.is_none());
        assert_eq!(species[child].breed, species[female].breed);
        assert_eq!(species[child].breed, species[male].breed);
        assert!(species[child].trailer_base_size < species[male].trailer_base_size);
    }
    let chicken =
        std::fs::read_to_string(media.join("lua/shared/Definitions/animal/ChickenDefinitions.lua"))
            .unwrap();
    for invalid in [
        chicken.replace(".nextStageMale = \"cockerel\";", ""),
        chicken.replace(
            ".nextStageMale = \"cockerel\";",
            ".nextStageMale = \"chick\";",
        ),
        chicken.replace("18 * 7", "3.25"),
        chicken.replace("stages[\"hen\"].ageToGrow", "stages[\"hen\"].nextStage"),
    ] {
        assert!(authored_stage(&invalid, "chicken", "hen", "cockerel", "chick").is_none());
    }

    let born = 2.75;
    let mut chick = Record::newborn(4, "chick".into(), (0, 0, 0), born);
    let due_legacy = born + 126.0 * 24.0;
    assert!(!chick.due_maturity(&species["chick"], due_legacy - 1.0));
    assert!(chick.due_maturity(&species["chick"], due_legacy));
    assert!(chick.is_female(&species["chick"]));
    chick.initial_age_days = 1;
    chick.female = Some(false);
    chick.genome = vec![age_gene(1.0, 0.6)];
    let due = born + 137.0 * 24.0;
    assert!(!chick.due_maturity(&species["chick"], due - 1.0));
    assert!(chick.due_maturity(&species["chick"], due));
    assert_eq!((chick.age_days(due), chick.age_hours(due)), (138, 3_312.0));
    assert!(!chick.can_mate_by_age(&species["chick"], due, false));
    chick.kind = "bull".into();
    chick.promoted = true;
    assert!(!chick.can_mate_by_age(&species["bull"], born + 250.0 * 24.0, false));
    assert!(chick.can_mate_by_age(&species["bull"], born + 400.0 * 24.0, false));
}

#[test]
fn promotion_commits_exact_animal_and_clock_before_warm_and_cold_baselines() {
    let media = media();
    let data = GameData::load(&media, "Muldraugh, KY").unwrap();
    let path = std::env::temp_dir().join(format!("necrod-m8-maturity-{}.db", std::process::id()));
    let open = || {
        let (store, fail) =
            store_with_failure_injection(Box::new(SqliteStore::open(&path).unwrap()));
        let mut game = Game::new(data.inventory(store, 41));
        game.set_world(data.world.clone());
        game.set_zombie_seed(41);
        game.load_topology(Some(&media)).unwrap();
        game.load_animals(Some(&media), &data.game_map, AnimalRules::default())
            .unwrap();
        (game, fail)
    };
    let (mut game, _) = open();
    let at = (10_764, 9_423, 0);
    let chunk = animal_chunk_at(at.0, at.1);
    let id = (1..32)
        .find(|&id| game.newborn_animal(id, "chick".into(), at, 2.75).female == Some(false))
        .unwrap();
    let mut chick = game.newborn_animal(id, "chick".into(), at, 2.75);
    chick.genome = vec![age_gene(1.0, 0.6)];
    chick.name = "Hatched keeper".into();
    chick.mother = Some(29);
    chick.tied = Some((at.0, at.1 + 1));
    chick.health = 0.83;
    let due = chick.born + 137.0 * 24.0;
    game.world_age = due - 1.0;
    chick.updated = game.world_age;
    game.commit_animal(id, chick, &[], Vec::new()).unwrap();
    // An overdue legacy row remains readable before placement can succeed.
    let mut bad = Record::newborn(id + 1, "piglet".into(), (0, 0, 0), due - 180.0 * 24.0);
    bad.updated = game.world_age;
    let mut row = serde_json::to_value(&bad).unwrap();
    for key in ["female", "initial_age_days", "promoted"] {
        row.as_object_mut().unwrap().remove(key);
    }
    let clock = game.world_age_write();
    game.inventory
        .store_mut()
        .commit(&[
            StoreWrite::put(
                Key::Meta(format!("{PREFIX}{}", bad.id)),
                serde_json::to_vec(&row).unwrap(),
            ),
            StoreWrite::put(Key::Meta(STATE.into()), (id + 1).to_be_bytes().to_vec()),
            clock,
        ])
        .unwrap();
    drop(game);

    let (mut game, fail_retry) = open();
    for actor in 1..=3 {
        game.positions
            .insert(actor, (at.0 as f32, at.1 as f32, 0.0));
        if actor < 3 {
            game.note_animal_chunk(actor, chunk.0, chunk.1);
        }
    }
    game.tick_animals(0);
    let original = game.animals.records[&id].write().unwrap();
    let juvenile = &game.animals.records[&id];
    assert_eq!(game.animals.records[&(id + 1)].female, None);
    assert_eq!(juvenile.kind, "chick");
    let initial = game
        .outbox
        .iter()
        .find(|msg| msg.target == Target::Player(1) && msg.kind == PacketType::AnimalUpdateReliable)
        .unwrap();
    check_baseline(
        &initial.payload,
        id,
        juvenile,
        &game.animals.species["chick"],
        game.world_age,
        None,
    );
    let pickup = Job {
        id,
        target: Some(("chick".into(), Place::Ground)),
        operation: Operation::Pickup,
        duration: 600,
    };
    game.outbox.clear();
    game.world_age = due;
    fail_retry();
    game.tick_animals(400);
    assert_eq!(game.animals.records[&id].write().unwrap(), original);
    assert!(!game
        .outbox
        .iter()
        .any(|msg| msg.kind == PacketType::AnimalUpdateReliable));
    let age_key = game.world_age_write().key;
    let read_age = |game: &Game| {
        f64::from_be_bytes(
            game.inventory
                .store()
                .get(&age_key)
                .unwrap()
                .try_into()
                .unwrap(),
        )
    };
    assert_eq!(read_age(&game), due - 1.0);
    drop(game);

    let (mut game, _) = open();
    assert_eq!(game.world_age, due - 1.0);
    for actor in [1, 2] {
        game.positions
            .insert(actor, (at.0 as f32, at.1 as f32, 0.0));
        game.note_animal_chunk(actor, chunk.0, chunk.1);
    }
    game.tick_animals(0);
    game.outbox.clear();
    game.world_age = due;
    game.tick_animals(500);
    let adult = &game.animals.records[&id];
    assert!(adult.promoted && adult.kind == "cockerel");
    assert_eq!(
        (adult.at(), adult.origin, adult.born, adult.health),
        (at, at, 2.75, 0.83)
    );
    assert_eq!(adult.genome, vec![age_gene(1.0, 0.6)]);
    assert_eq!(adult.mother, Some(29));
    assert_eq!(adult.tied, Some((at.0, at.1 + 1)));
    assert_eq!(game.animals.records.len(), 2);
    assert_eq!(game.animals.records[&(id + 1)].kind, "piglet");
    assert_eq!(read_age(&game), due);
    assert_eq!(
        game.inventory.store().meta(STATE).unwrap(),
        (id + 1).to_be_bytes()
    );
    let packets: Vec<_> = game
        .outbox
        .iter()
        .filter(|msg| msg.kind == PacketType::AnimalUpdateReliable)
        .collect();
    assert_eq!(packets.len(), 2);
    for packet in packets {
        check_baseline(
            &packet.payload,
            id,
            adult,
            &game.animals.species["cockerel"],
            due,
            None,
        );
    }
    assert_eq!(
        game.finish_animal_action(1, pickup),
        Err("animal kind or ownership changed during the action")
    );
    drop(game);

    let (mut restored, _) = open();
    assert_eq!(restored.world_age, due);
    assert_eq!(restored.animals.records.len(), 2);
    restored
        .positions
        .insert(7, (at.0 as f32, at.1 as f32, 0.0));
    restored.note_animal_chunk(7, chunk.0, chunk.1);
    restored.tick_animals(0);
    let cold = restored
        .outbox
        .iter()
        .find(|msg| msg.target == Target::Player(7) && msg.kind == PacketType::AnimalUpdateReliable)
        .unwrap();
    check_baseline(
        &cold.payload,
        id,
        &restored.animals.records[&id],
        &restored.animals.species["cockerel"],
        due,
        None,
    );
    drop(restored);
    std::fs::remove_file(path).unwrap();
}

#[test]
fn trailer_growth_keeps_existing_occupants_after_capacity_increases() {
    let media = media();
    let data = GameData::load(&media, "Muldraugh, KY").unwrap();
    let path = std::env::temp_dir().join(format!(
        "necrod-m8-trailer-growth-{}.db",
        std::process::id()
    ));
    let open = || {
        let (store, fail) =
            store_with_failure_injection(Box::new(SqliteStore::open(&path).unwrap()));
        let mut game = Game::new(data.inventory(store, 41));
        game.set_world(data.world.clone());
        game.load_topology(Some(&media)).unwrap();
        game.load_animals(Some(&media), &data.game_map, AnimalRules::default())
            .unwrap();
        (
            game,
            VehicleRules::default().overlay("CarSpawnRate = 1"),
            fail,
        )
    };
    let save_trailer = |durable, position: [f32; 3]| {
        let row = serde_json::json!({
            "durable": durable, "spawn": "", "script": "Base.Trailer_Livestock", "position": position,
            "quaternion": [0.0, 0.0, 0.0, 1.0], "skin": 0, "condition": [100, 100],
            "key_id": 0, "ignition": null, "hotwired": false, "alarms": false,
            "headlights": false, "lightbar": 0, "siren": 0, "parts": {}, "towing": null, "moved": false
        });
        StoreWrite::put(
            Key::Meta(format!("m8:vehicle:{durable}")),
            serde_json::to_vec(&row).unwrap(),
        )
    };
    let (mut game, rules, fail) = open();
    let at = (11_026, 9_426, 0);
    let pos = [11_026.5, 9_426.5, 0.0];
    let chunk = animal_chunk_at(at.0, at.1);
    let durable = 99;
    game.inventory
        .store_mut()
        .commit(&[save_trailer(durable, pos)])
        .unwrap();
    game.set_vehicle_content(data.vehicles.clone(), rules)
        .unwrap();
    for actor in [1, 2] {
        game.prepare_character(actor, &format!("trailer{actor}"), 0, &[], &[], &[])
            .unwrap();
        game.positions.insert(actor, (pos[0], pos[1], pos[2]));
        game.vehicle_chunk(actor, chunk.0, chunk.1);
        game.note_animal_chunk(actor, chunk.0, chunk.1);
    }
    game.positions.insert(3, (10_600.5, 9_400.5, 0.0));
    game.tick_vehicles();
    let runtime = game.vehicle_for_animal(1, durable).unwrap();
    assert_eq!(game.vehicle_for_animal(2, durable), Some(runtime));
    let born = 4.0;
    let due = born + 180.0 * 24.0;
    game.world_age = due - 1.0;
    for id in 1..=2 {
        let mut calf = Record::newborn(id, "cowcalf".into(), at, born);
        calf.place = Place::Trailer(durable);
        calf.position[0] += 10.0;
        calf.updated = game.world_age;
        calf.mother = Some(75);
        // Preserve the original 120 -> 400 occupancy case with a controlled
        // size allele. Cow and calf both have an authored minimum of 0.9.
        let allele = AnimalAllele {
            used: false,
            name: "maxsize".into(),
            value: 1.0 / 0.9,
            ratio: 0.,
            dominant: false,
            disorder: String::new(),
        };
        let size = AnimalGene {
            id: 43,
            name: "maxsize".into(),
            alleles: [allele.clone(), allele],
        };
        calf.genome = vec![age_gene(0.0, 1.0), size.encode()];
        game.commit_animal(id, calf, &[], Vec::new()).unwrap();
    }
    let unavailable_id = 3;
    let mut unavailable = Record::newborn(unavailable_id, "cowcalf".into(), at, born);
    unavailable.place = Place::Trailer(21);
    unavailable.updated = game.world_age;
    game.commit_animal(unavailable_id, unavailable, &[], Vec::new())
        .unwrap();
    game.tick_animals(0);
    assert_eq!(game.animals.records[&1].kind, "cowcalf");
    game.outbox.clear();
    game.world_age = due;
    fail();
    game.tick_animals(500);
    assert_eq!(game.animals.records[&1].kind, "cowcalf");
    assert!(game.animals.records[&1].mother == Some(75));
    assert!(!game.outbox.iter().any(|msg| {
        msg.kind == PacketType::AnimalCommand && msg.payload[2..4] == 1_i16.to_be_bytes()
    }));
    game.world_age = due + 0.1;
    game.tick_animals(800);
    let age = game.world_age;
    let known: Vec<_> = game
        .animals
        .records
        .iter()
        .filter(|(_, record)| record.place == Place::Trailer(durable))
        .collect();
    assert_eq!(known.len(), 2);
    for (&id, record) in known {
        assert_eq!(record.kind, "cow");
        assert_eq!(record.position, pos);
        assert_eq!(record.mother, Some(75));
        assert_eq!(
            record.trailer_size(&game.animals.species["cow"]),
            400.0
        );
        let packets: Vec<_> = game
            .outbox
            .iter()
            .filter(|msg| {
                msg.kind == PacketType::AnimalUpdateReliable
                    && msg.payload.get(8..10) == Some(&id.to_be_bytes())
            })
            .collect();
        assert_eq!(packets.len(), 2);
        for msg in packets {
            check_baseline(
                &msg.payload,
                id,
                record,
                &game.animals.species["cow"],
                age,
                Some(runtime),
            );
        }
    }
    assert_eq!(game.animals.records[&unavailable_id].kind, "cowcalf");
    assert!(!game
        .outbox
        .iter()
        .any(|msg| msg.kind == PacketType::AnimalOwnership));
    let mut observer_sizes = std::collections::HashMap::from([(1_i16, 120.0), (2, 120.0)]);
    let mut cached = 240.0;
    for packet in game
        .outbox
        .iter()
        .filter(|msg| msg.target == Target::Player(2))
    {
        match packet.kind {
            PacketType::AnimalCommand => {
                let id = decode_trailer_exit(packet, 4, 2, runtime);
                cached -= observer_sizes.remove(&id).unwrap();
                assert!(cached >= 0.0);
            }
            PacketType::AnimalUpdateReliable => {
                let id = i16::from_be_bytes(packet.payload[8..10].try_into().unwrap());
                assert!(packet.ordered_with_profile);
                assert!(observer_sizes.insert(id, 400.0).is_none());
                cached = observer_sizes.values().sum();
            }
            _ => {}
        }
    }
    assert_eq!(cached, 800.0);
    assert!(!game
        .outbox
        .iter()
        .any(|msg| msg.target == Target::Player(3)));

    let sow_id = 4_i16;
    let mut sow = Record::newborn(sow_id, "sow".into(), at, due - 2_400.0);
    sow.body_size = Some(1.0);
    sow.updated = game.world_age;
    game.commit_animal(sow_id, sow, &[], Vec::new()).unwrap();
    game.animals.leads.insert(sow_id, 1);
    game.animals.next_relevance = 0;
    game.tick_animals(950);
    let add = request(
        "ISAddAnimalInTrailer",
        &[
            ("animal", 17, &sow_id.to_be_bytes()),
            ("vehicle", 12, &runtime.to_be_bytes()),
        ],
    );
    let add = game.prepare_animal_action(1, &add).unwrap();
    assert_eq!(
        game.finish_animal_action(1, add),
        Err("trailer cannot carry this animal")
    );
    let unload_id = 1_i16;
    let remove = request(
        "ISRemoveAnimalFromTrailer",
        &[
            ("animal", 17, &unload_id.to_be_bytes()),
            ("vehicle", 12, &runtime.to_be_bytes()),
        ],
    );
    let remove = game.prepare_animal_action(1, &remove).unwrap();
    game.outbox.clear();
    let exit = game.animal_trailer_entry(runtime).unwrap();
    let exit_chunk = animal_chunk_at(exit.0, exit.1);
    for actor in [1, 2] {
        game.note_animal_chunk(actor, exit_chunk.0, exit_chunk.1);
    }
    assert!(game.supports_ground_newborn(exit));
    assert_eq!(exit, (11_026, 9_424, 0));
    fail();
    assert_eq!(
        game.finish_animal_action(1, remove.clone()),
        Err("animal action transaction failed")
    );
    assert_eq!(game.animals.records[&1].place, Place::Trailer(durable));
    assert!(game.outbox.is_empty());
    game.finish_animal_action(1, remove.clone()).unwrap();
    assert_eq!(
        game.finish_animal_action(1, remove),
        Err("animal kind or ownership changed during the action")
    );
    assert_eq!(game.animals.records[&1].place, Place::Ground);
    assert_eq!(game.animals.records[&1].at(), exit);
    assert_eq!(game.animals.records[&1].kind, "cow");
    assert_eq!(game.outbox.len(), 2);
    for observer in [1, 2] {
        let packet = game
            .outbox
            .iter()
            .find(|msg| msg.target == Target::Player(observer))
            .unwrap();
        assert_eq!(decode_trailer_exit(packet, 3, observer, runtime), unload_id);
    }
    cached -= observer_sizes.remove(&unload_id).unwrap();
    assert_eq!(cached, 400.0);
    game.tick_animals(1100);
    for observer in [1, 2] {
        let packets: Vec<_> = game
            .outbox
            .iter()
            .filter(|msg| msg.target == Target::Player(observer))
            .collect();
        assert_eq!(packets.len(), 2);
        assert!(packets[1].ordered_with_profile);
        check_baseline(
            &packets[1].payload,
            unload_id,
            &game.animals.records[&1],
            &game.animals.species["cow"],
            age,
            None,
        );
    }
    let add = request(
        "ISAddAnimalInTrailer",
        &[
            ("animal", 17, &sow_id.to_be_bytes()),
            ("vehicle", 12, &runtime.to_be_bytes()),
        ],
    );
    let add = game.prepare_animal_action(1, &add).unwrap();
    assert_eq!(
        game.finish_animal_action(1, add),
        Err("trailer cannot carry this animal")
    );

    let hen_id = 5_i16;
    let mut hen = Record::newborn(hen_id, "hen".into(), at, due - 2_400.0);
    hen.place = Place::Trailer(durable);
    game.commit_animal(hen_id, hen, &[], Vec::new()).unwrap();
    game.animals.next_relevance = 0;
    game.tick_animals(1_400);
    game.outbox.clear();
    let grab = request(
        "ISRemoveAnimalFromTrailer",
        &[
            ("animal", 17, &hen_id.to_be_bytes()),
            ("vehicle", 12, &runtime.to_be_bytes()),
            ("grab", 5, &[1]),
        ],
    );
    let grab = game.prepare_animal_action(1, &grab).unwrap();
    let bag = |player| ContainerId::PlayerInventory { player };
    fail();
    assert_eq!(
        game.finish_animal_action(1, grab.clone()),
        Err("animal action transaction failed")
    );
    assert!(game.outbox.is_empty() && game.inventory.items_in(&bag(1)).unwrap().is_empty());
    game.finish_animal_action(1, grab).unwrap();
    let carried = &game.animals.records[&hen_id];
    let Place::Item(hand) = carried.place else {
        panic!("must carry the committed hen")
    };
    assert_eq!(game.hands[&1], (hand, hand));
    assert_eq!(game.hands[&2], (-1, -1));
    assert!(!game
        .outbox
        .iter()
        .any(|msg| msg.target == Target::Player(3)));
    let grant = game
        .outbox
        .iter()
        .position(|msg| {
            msg.kind == PacketType::AddInventoryItemToContainer && msg.target == Target::Player(1)
        })
        .unwrap();
    for (index, packet) in game.outbox.iter().enumerate() {
        if packet.kind == PacketType::AnimalCommand {
            let Target::Player(observer) = packet.target else {
                panic!("exact trailer recipients")
            };
            assert_eq!(decode_trailer_exit(packet, 4, observer, runtime), hen_id);
            assert!(index < grant);
        }
    }
    assert_eq!(
        game.outbox
            .iter()
            .filter(|msg| msg.kind == PacketType::AddInventoryItemToContainer)
            .count(),
        1
    );
    assert!(game.inventory.items_in(&bag(2)).unwrap().is_empty());
    let items = game.inventory.items_in(&bag(1)).unwrap();
    assert_eq!((items.len(), items[0].id()), (1, hand));
    assert!(game.inventory.floor_items_at(exit).is_empty());
    let item = &items[0];
    check_saved(
        Reader::new(&item.as_bytes()[item.tail_offset().unwrap()..]),
        carried,
        &game.animals.species["hen"],
        age,
        true,
    );
    game.outbox.clear();
    let second_unload = request(
        "ISRemoveAnimalFromTrailer",
        &[
            ("animal", 17, &2_i16.to_be_bytes()),
            ("vehicle", 12, &runtime.to_be_bytes()),
        ],
    );
    let second_unload = game.prepare_animal_action(1, &second_unload).unwrap();
    game.finish_animal_action(1, second_unload).unwrap();
    game.tick_animals(1_700);
    assert_eq!(game.animals.records[&2].place, Place::Ground);
    cached -= observer_sizes.remove(&2).unwrap();
    assert_eq!(cached, 0.0);
    game.outbox.clear();
    let add = request(
        "ISAddAnimalInTrailer",
        &[
            ("animal", 17, &sow_id.to_be_bytes()),
            ("vehicle", 12, &runtime.to_be_bytes()),
        ],
    );
    let add = game.prepare_animal_action(1, &add).unwrap();
    game.finish_animal_action(1, add).unwrap();
    assert_eq!(game.animals.records[&sow_id].place, Place::Trailer(durable));
    // BaseVehicle.addAnimalInTrailer releases the lead before the trailer baseline.
    assert!(!game.animals.leads.contains_key(&sow_id));
    assert_eq!(game.outbox.len(), 4);
    for actor in [1, 2] {
        let mut messages = game.outbox.iter().filter(|msg| msg.target == Target::Player(actor));
        let release = messages.next().unwrap();
        assert!(release.ordered_with_profile);
        assert_eq!(release.kind, PacketType::AnimalCommand);
        assert_eq!(release.payload, nec_proto::animal::player_lead(sow_id, 1, true));
        let msg = messages.next().unwrap();
        assert!(msg.ordered_with_profile);
        assert_eq!(msg.kind, PacketType::AnimalUpdateReliable);
        assert!(messages.next().is_none());
        check_baseline(
            &msg.payload,
            sow_id,
            &game.animals.records[&sow_id],
            &game.animals.species["sow"],
            age,
            Some(runtime),
        );
    }
    assert!(observer_sizes.insert(sow_id, 110.0).is_none());
    assert_eq!(observer_sizes.values().sum::<f32>(), 110.0);
    game.inventory
        .store_mut()
        .commit(&[save_trailer(17, [11_010.5, 9_420.5, 0.0])])
        .unwrap();
    drop(game);

    let (mut cold, rules, _) = open();
    cold.set_vehicle_content(data.vehicles.clone(), rules)
        .unwrap();
    cold.positions.insert(7, (pos[0], pos[1], pos[2]));
    cold.vehicle_chunk(7, chunk.0, chunk.1);
    cold.note_animal_chunk(7, chunk.0, chunk.1);
    cold.tick_vehicles();
    let cold_runtime = cold.vehicle_for_animal(7, durable).unwrap();
    assert_ne!(cold_runtime, runtime);
    assert_eq!(cold.animals.records[&2].place, Place::Ground);
    assert_eq!(cold.animals.records[&sow_id].place, Place::Trailer(durable));
    cold.resume_profile(1, "trailer1", 0).unwrap();
    assert_eq!(cold.hands[&1], (hand, hand));
    assert_eq!(cold.inventory.items_in(&bag(1)).unwrap(), items);
    cold.animal_update(7, &[sow_id], &[], true);
    let packet = cold
        .outbox
        .iter()
        .find(|msg| msg.kind == PacketType::AnimalUpdateReliable)
        .unwrap();
    check_baseline(
        &packet.payload,
        sow_id,
        &cold.animals.records[&sow_id],
        &cold.animals.species["sow"],
        cold.world_age,
        Some(cold_runtime),
    );
    drop(cold);
    std::fs::remove_file(path).unwrap();
}

fn decode_trailer_exit(msg: &crate::game::Outgoing, subtype: u8, player: i16, runtime: i16) -> i16 {
    assert_eq!(msg.kind, PacketType::AnimalCommand);
    assert!(msg.ordered_with_profile);
    let mut read = Reader::new(&msg.payload);
    assert_eq!((read.u8().unwrap(), read.u8().unwrap()), (subtype, 0));
    let animal = read.i16().unwrap();
    assert_eq!(
        (read.i16().unwrap(), read.i16().unwrap()),
        (player, runtime)
    );
    assert_eq!(read.u8().unwrap(), 0);
    assert_eq!(
        (read.i16().unwrap(), read.u8().unwrap()),
        (-1, nec_proto::lifecycle::DEAD_BODY_TYPE)
    );
    assert_eq!(
        (
            read.i32().unwrap(),
            read.i32().unwrap(),
            read.i32().unwrap()
        ),
        (0, 0, 0)
    );
    assert_eq!(read.i32().unwrap(), -1);
    read.finish().unwrap();
    animal
}

#[test]
fn small_enclosure_scales_weight_and_size_without_slowing_age() {
    let species = populate_species(&media());
    let ewe = &species["ewe"];
    assert_eq!(ewe.min_enclosure, 40);
    let mut animal = Record::newborn(1, "ewe".into(), (10, 10, 0), -5280.);
    animal.updated = 0.;
    let genes = super::super::needs::Needs::default();
    animal.clamp_size(ewe, genes);
    let measure = |area| {
        let mut a = animal.clone();
        a.grow_size(ewe, genes, 228, area);
        let mut saved: Record = serde_json::from_slice(&serde_json::to_vec(&a).unwrap()).unwrap();
        saved.grow_size(ewe, genes, 228, area);
        assert_eq!(a.body_weight, saved.body_weight);
        assert_eq!(a.size_day, Some(228));
        (a.size(ewe) - animal.size(ewe), a.weight(ewe) - animal.weight(ewe))
    };
    let normal = measure(None);
    assert_eq!(normal, measure(Some(40)));
    let small = measure(Some(39));
    assert!(small.0 > 0. && small.1 > 0.);
    assert!((small.0 * 8. - normal.0).abs() < 0.00001);
    assert!((small.1 * 8. - normal.1).abs() < 0.0005);
}

#[test]
fn fractional_departure_and_return_use_the_two_clock_hours() {
    let mut chick = Record::newborn(1, "chick".into(), (10, 10, 0), 16.9);
    assert_eq!(chick.age_hours(16.99), 0.);
    assert_eq!(chick.age_hours(17.), 1.);
    chick.accrue_age(17.01, 5, true);
    assert_eq!(chick.age_hours(17.01), 5.);
    chick.updated = 17.01;
    chick.accrue_age(17.99, 5, true);
    assert_eq!(chick.age_hours(17.99), 5.);
    chick.updated = 17.99;
    let mut saved: Record = serde_json::from_slice(&serde_json::to_vec(&chick).unwrap()).unwrap();
    saved.accrue_age(41.1, 5, true);
    assert_eq!(saved.age_hours(41.1), 125.);
    assert_eq!(saved.age_days(41.1), 5);
    saved.accrue_age(41.1, 5, true);
    assert_eq!(saved.age_hours(41.1), 125.);
}

#[test]
fn age_modifier_scales_away_hours_but_loaded_days_and_survives_reload() {
    for (setting, expected) in [(1, 90), (2, 10), (3, 5), (4, 1), (5, 1), (6, 1)] {
        let rules = AnimalRules::default().overlay(&format!("AnimalAgeModifier = {setting},"));
        assert_eq!(rules.age_rate, expected);
    }
    let mut chick = Record::newborn(1, "chick".into(), (10, 10, 0), 0.);
    chick.initial_age_days = 1;
    chick.updated = 0.;
    let mut loaded = chick.clone();
    loaded.accrue_age(23.9, 5, false);
    assert_eq!(loaded.age_hours(23.9), 47.);
    loaded.updated = 23.9;
    loaded.accrue_age(24., 5, false);
    assert_eq!(loaded.age_hours(24.), 144.);
    assert_eq!(loaded.age_days(loaded.updated), 1);

    chick.accrue_age(3., 5, true);
    assert_eq!(chick.age_hours(3.), 39.);
    chick.updated = 3.;
    chick.accrue_age(27., 5, true);
    let mut saved: Record = serde_json::from_slice(&serde_json::to_vec(&chick).unwrap()).unwrap();
    saved.accrue_age(27., 5, true);
    assert_eq!(saved.age_hours(27.), 159.);
    saved.updated = 27.;
    saved.accrue_age(28., 1, true);
    assert_eq!(saved.age_hours(28.), 160.);
    saved.updated = 28.;
    saved.accrue_age(29., 10, true);
    assert_eq!(saved.age_hours(29.), 170.);
}
