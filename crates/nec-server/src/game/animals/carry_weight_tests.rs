use super::*;
use nec_game::inventory::Move;
use nec_proto::animal::{AnimalAllele, AnimalGene};

fn size_gene(first: f32, second: f32, disorder: &str) -> Vec<u8> {
    let allele = |value, dominant| AnimalAllele {
        used: false,
        name: "maxsize".into(),
        value,
        ratio: 0.0,
        dominant,
        disorder: disorder.into(),
    };
    AnimalGene {
        id: 17,
        name: "maxsize".into(),
        alleles: [allele(first, true), allele(second, false)],
    }
    .encode()
}

#[test]
fn carried_animal_weight_uses_authored_size_bounds_and_reloads_legacy_snapshots() {
    let media = nec_game::find_media_dir().unwrap();
    let data = nec_game::GameData::load(&media, "Muldraugh, KY").unwrap();
    let save = std::env::temp_dir().join(format!("necrod-animal-carry-{}.db", std::process::id()));
    let _ = std::fs::remove_file(&save);
    let at @ (x, y, z) = (10_760, 9_423, 0);
    let open = || {
        let store = Box::new(nec_persist::SqliteStore::open(&save).unwrap());
        let mut game = Game::new(data.inventory(store, 105));
        game.set_world(data.world.clone());
        game.world_age = 100.0 * 24.0;
        game.load_topology(Some(&media)).unwrap();
        game.load_animals(Some(&media), &data.game_map, AnimalRules::default())
            .unwrap();
        for (actor, name) in [(1, "hen-keeper"), (2, "chick-keeper")] {
            game.prepare_character(actor, name, 0, &[], &[], &[])
                .unwrap();
            game.positions
                .insert(actor, (x as f32 + 0.5, y as f32 + 0.5, z as f32));
        }
        game
    };
    let mut game = open();
    let registry = game.inventory.catalog().lookup("Base.Animal").unwrap();
    assert_eq!(
        game.inventory
            .catalog()
            .info(registry)
            .unwrap()
            .script
            .weight,
        0.1
    );
    assert!(game.inventory.build_item(registry, 1_300_000).is_none());
    assert_eq!(
        game.animals.species["hen"]
            .carried_definition
            .unwrap()
            .base_encumbrance,
        20.0
    );
    assert_eq!(
        game.animals.species["chick"]
            .carried_definition
            .unwrap()
            .base_encumbrance,
        10.0
    );
    assert_eq!(
        game.animals.species["cockerel"]
            .carried_definition
            .unwrap()
            .base_encumbrance,
        20.0
    );

    let mut hen = Record::newborn(31, "hen".into(), at, game.world_age - 90.0 * 24.0);
    hen.name = "Mature keeper".into();
    hen.body_size = Some(1.0); // already grown, clamped to the saved allele on pickup
    hen.genome = vec![size_gene(0.95, 0.82, "")];
    game.commit_animal(31, hen, &[], Vec::new()).unwrap();
    let mut chick = Record::newborn(32, "chick".into(), at, game.world_age - 2.0 * 24.0);
    chick.name = "Legacy keeper".into();
    game.commit_animal(32, chick, &[], Vec::new()).unwrap();

    let from = |player| ContainerId::PlayerInventory { player };
    let pickup = |game: &mut Game, actor, id, kind: &str| {
        game.finish_animal_action(
            actor,
            Job {
                id,
                target: Some((kind.to_owned(), Place::Ground)),
                operation: Operation::Pickup,
                duration: 600,
            },
        )
        .unwrap();
        let item_id = match &game.animals.records[&id].place {
            Place::Item(item_id) => *item_id,
            place => panic!("expected a held animal, found {place:?}"),
        };
        assert_eq!(game.hands[&actor], (item_id, item_id));
        game.inventory
            .items_in(&from(actor))
            .unwrap()
            .into_iter()
            .find(|item| item.id() == item_id)
            .unwrap()
    };
    let held_hen = pickup(&mut game, 1, 31, "hen");
    let hen_size = held_hen.saved_animal_size().unwrap();
    assert_eq!((hen_size.size, hen_size.size_allele), (1.0, Some(0.82)));
    assert_eq!(held_hen.base_fields().unwrap().weight, None);
    let hen_weight = (1.1_f32 * 0.82) * 20.0;
    let held_chick = pickup(&mut game, 2, 32, "chick");
    let chick_size = held_chick.saved_animal_size().unwrap();
    let chosen = chick_size.size_allele.unwrap();
    assert_eq!(chick_size.size, 0.9);
    assert!((0.85..0.95).contains(&chosen));
    let chick_weight = 0.9_f32.min(chosen) * 10.0;

    let check_weight = |game: &mut Game, actor, item: &ItemRecord, weight| {
        assert_eq!(
            game.inventory.player_carry_weight(actor, |_| false, 1.0),
            weight
        );
        assert_eq!(
            game.inventory
                .player_carry_weight(actor, |id| id == item.id(), 0.3),
            weight * 0.3
        );
        assert_eq!(
            game.inventory.moved_weight(&Move {
                item_id: item.id(),
                source: from(actor),
                destination: ContainerId::Floor {
                    x,
                    y,
                    z: z as i8,
                    squares: Vec::new()
                },
                offset: None,
            }),
            weight
        );
    };
    check_weight(&mut game, 1, &held_hen, hen_weight);
    check_weight(&mut game, 2, &held_chick, chick_weight);

    let mut root = game.inventory.player_inventory(2).unwrap();
    let snapshot = |game: &Game, saved: &Record| {
        let mut bytes = ItemRecord::fresh(registry, held_chick.id()).into_bytes();
        bytes.extend(
            saved
                .view(
                    32,
                    &game.animals.species["chick"],
                    Location::Carried,
                    game.world_age,
                    false,
                )
                .save(),
        );
        ItemRecord::from_bytes(bytes).unwrap()
    };
    let mut dwarf = game.animals.records[&32].clone();
    dwarf.genome = vec![size_gene(0.85, 0.90, "dwarf")];
    let dwarf = snapshot(&game, &dwarf);
    assert!(dwarf.saved_animal_size().unwrap().dwarf);
    root.items = vec![dwarf.clone()];
    game.inventory
        .set_player_inventory(2, root.clone())
        .unwrap();
    check_weight(&mut game, 2, &dwarf, (1.0_f32 / 1.5 * 0.9) * 10.0);
    let mut renamed = game.animals.records[&32].clone();
    renamed.name = "Base.Animal".into();
    let renamed = snapshot(&game, &renamed);
    root.items = vec![renamed.clone()];
    game.inventory
        .set_player_inventory(2, root.clone())
        .unwrap();
    check_weight(&mut game, 2, &renamed, 0.0);

    // The closed save contains the pre-fix item bytes, with no weight or size gene.
    let legacy = snapshot(&game, &game.animals.records[&32]);
    assert_eq!(legacy.saved_animal_size().unwrap().size_allele, None);
    root.items = vec![legacy];
    game.inventory.set_player_inventory(2, root).unwrap();
    drop(game);

    let mut reloaded = open();
    let chick = reloaded
        .inventory
        .items_in(&from(2))
        .unwrap()
        .pop()
        .unwrap();
    assert_eq!(chick, held_chick);
    check_weight(&mut reloaded, 1, &held_hen, hen_weight);
    check_weight(&mut reloaded, 2, &chick, chick_weight);
    drop(reloaded);
    std::fs::remove_file(&save).unwrap();
}
