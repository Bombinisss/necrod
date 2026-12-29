use super::super::{storage, FIRE};
use super::*;
use crate::game::Target;
use nec_game::fixtures::store_with_failure_injection;
use nec_game::inventory::CookingHeat;
use nec_game::GameData;
use nec_persist::{MemoryStore, SqliteStore, Store};
use nec_proto::{PacketType, Reader};
use std::collections::HashMap;
use std::path::Path;

const OVEN: At = (10_639, 10_266, 0);

fn assets() -> std::path::PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets")
}

fn open(data: &GameData, store: Box<dyn Store>) -> Game {
    let mut game = Game::new(data.inventory(store, 105));
    game.set_world(data.world.clone());
    game.world_age = 24.0;
    game.load_topology(Some(&assets())).unwrap();
    game.load_fires("").unwrap();
    game.sample_carried_food_clock();
    game
}

fn object((x, y, z): At, index: i16) -> ContainerId {
    ContainerId::ObjectContainer {
        x,
        y,
        z: z as i8,
        index,
        container_index: 0,
    }
}

fn seed_food(
    game: &mut Game,
    container: &ContainerId,
    name: &str,
    progress: f32,
    heat: f32,
) -> i32 {
    let registry = game.inventory.catalog().lookup(name).unwrap();
    let id = game.inventory.allocate_container_id();
    let item = game.inventory.build_item(registry, id).unwrap();
    let mut food = item.food().unwrap();
    assert!(food.is_cookable);
    food.burnt = true;
    food.cooking_time = Some(progress);
    food.heat = Some(heat);
    game.inventory
        .insert_item(container, item.with_food(&food).unwrap())
        .unwrap();
    id
}

fn seed_for_roll(hit: bool) -> Rng {
    Rng::new(
        (0..)
            .find(|&seed| (Rng::new(seed).below(66) == 0) == hit)
            .unwrap(),
    )
}

#[test]
fn burnt_food_flame_and_disable_commit_together_and_reload() {
    let data = GameData::load(&assets(), "Muldraugh, KY").unwrap();
    let save = std::env::temp_dir().join(format!("necrod-cooking-fire-{}.db", std::process::id()));
    let _ = std::fs::remove_file(&save);
    let (store, fail_next) =
        store_with_failure_injection(Box::new(SqliteStore::open(&save).unwrap()));
    let mut game = open(&data, store);
    let (x, y, z) = OVEN;
    let oven = object(OVEN, 1);
    let key = (x, y, z, 1);
    game.prepare_character(1, "cook", 0, &[], &[], &[]).unwrap();
    game.positions
        .insert(1, (x as f32 + 0.5, y as f32 + 0.5, 0.0));
    game.positions
        .insert(2, (x as f32 + 100.0, y as f32 + 0.5, 0.0));
    game.finish_stove_toggle(1, key).unwrap();
    for _ in 0..8 {
        game.advance_stoves(6.0);
    }
    let egg = seed_food(&mut game, &oven, "Base.Egg", 47.0, 3.0);
    let sample = |game: &mut Game, minute| {
        let heaters = game.raw_food_heaters();
        assert_eq!(heaters[&key].temperature, 3.0);
        game.process_cooking_pass(
            minute as u64 * 6_000,
            [(x.div_euclid(8), y.div_euclid(8))].into(),
            minute,
            &heaters,
        )
    };
    let read = |game: &mut Game| {
        let item = game.inventory.items_in(&oven).unwrap().pop().unwrap();
        assert_eq!(item.id(), egg);
        item.food().unwrap()
    };
    game.bite_rng = seed_for_roll(true);
    sample(&mut game, 1).unwrap();
    assert_eq!(read(&mut game).cooking_time, Some(49.0));
    assert_eq!(game.bite_rng.clone().below(66), 0);
    assert!(game.fires.flames.is_empty());

    game.bite_rng = seed_for_roll(false);
    sample(&mut game, 2).unwrap();
    assert_eq!(read(&mut game).cooking_time, Some(51.0));
    assert!(read(&mut game).is_cookable);
    assert!(game.fires.flames.is_empty());

    game.bite_rng = seed_for_roll(true);
    sample(&mut game, 2).unwrap(); // Rechecking the same minute consumes no ignition roll.
    assert_eq!(game.bite_rng.clone().below(66), 0);
    game.outbox.clear();
    let prior = game.inventory.items_in(&oven).unwrap();
    fail_next();
    assert!(sample(&mut game, 3).is_err());
    assert_eq!(game.inventory.items_in(&oven).unwrap(), prior);
    assert_eq!(game.bite_rng.clone().below(66), 0);
    assert!(game.inventory.store().get(&storage(FIRE, OVEN)).is_none());
    assert!(game.object_rows(OVEN).is_empty());
    assert!(game.outbox.is_empty());

    game.world_age = 23.0;
    game.start_player_fire_clock(1);
    game.world_age = 24.0;
    let before_fire = game.bodies[&1].overall();
    sample(&mut game, 3).unwrap();
    assert!(read(&mut game).burnt);
    assert!(!read(&mut game).is_cookable);
    let flame = &game.fires.flames[&OVEN];
    let floor = game.brush_floor_requirement(OVEN).unwrap();
    let energy = 500_000 - floor;
    let mut rng = seed_for_roll(true);
    assert_eq!(rng.below(66), 0);
    let mut life = 800 + rng.below(2200) as i32 - floor * 100;
    if life < 600 {
        life = 300 + rng.below(300) as i32;
    }
    assert_eq!(flame.life, life);
    assert_eq!(
        flame.spread_delay,
        rng.below((life - life / 2) as u32) as i32
    );
    assert_eq!(flame.energy, energy);
    assert_eq!(flame.particles(), 1);
    assert_eq!(game.object_rows(OVEN)[0].id, flame.id);
    let flame_id = flame.id;
    let start = game
        .outbox
        .iter()
        .position(|packet| packet.kind == PacketType::StartFire)
        .unwrap();
    assert!(game.outbox[..start]
        .iter()
        .any(|packet| packet.kind == PacketType::ItemStats));
    let packet = &game.outbox[start];
    assert_eq!(packet.target, Target::Player(1));
    let mut reader = Reader::new(&packet.payload);
    for coordinate in [x, y, z] {
        assert_eq!(reader.f32().unwrap(), coordinate as f32);
    }
    assert_eq!(reader.i32().unwrap(), energy);
    assert_eq!(reader.u8().unwrap(), 1);
    assert_eq!(reader.i32().unwrap(), life);
    assert_eq!(reader.u8().unwrap(), 0);
    assert_eq!(reader.i32().unwrap(), flame.spread_delay);
    assert_eq!(reader.i32().unwrap(), 1);
    reader.finish().unwrap();

    // The player occupied the oven square before ignition. Contact starts at
    // the committed flame's start time while the prior hour stays cold.
    assert!(game.settle_player_fire(1));
    assert_eq!(game.bodies[&1].overall(), before_fire);
    game.world_age += 5.0 / game.brush_ticks_per_hour();
    assert!(game.settle_player_fire(1));
    assert!(game.bodies[&1].overall() < before_fire);

    game.outbox.clear();
    game.bite_rng = seed_for_roll(true);
    sample(&mut game, 4).unwrap();
    assert_eq!(game.bite_rng.clone().below(66), 0);
    assert!(game
        .outbox
        .iter()
        .all(|packet| packet.kind != PacketType::StartFire));
    drop(game);

    let mut game = open(&data, Box::new(SqliteStore::open(&save).unwrap()));
    assert!(!read(&mut game).is_cookable);
    assert_eq!(game.fires.flames[&OVEN].life, life);
    assert_eq!(game.fires.flames[&OVEN].particles(), 1);
    assert_eq!(game.object_rows(OVEN)[0].id, flame_id);
    drop(game);
    std::fs::remove_file(&save).unwrap();
}

#[test]
fn burnt_food_threshold_exclusions_and_start_fire_policy_follow_stock_order() {
    let data = GameData::load(&assets(), "Muldraugh, KY").unwrap();
    let mut game = open(&data, Box::new(MemoryStore::new()));
    game.setup_m7_options("NoFire=true", None, None).unwrap();
    let camp = (10_760, 9_423, 0);
    game.build_campfire(1, camp, Vec::new()).unwrap();
    let camp_index = game.site(camp).unwrap().sprites.len() as i16;
    let mut sources = vec![(camp, camp_index)];
    for (at, sprite) in [((10_779, 9_411, 0), 166_912), ((10_835, 9_476, 0), 17)] {
        let index = game
            .site(at)
            .unwrap()
            .sprites
            .iter()
            .position(|&id| id == sprite)
            .unwrap();
        sources.push((at, index as i16));
    }
    for (at @ (x, y, z), index) in sources {
        let container = object(at, index);
        let heat = 1.8;
        seed_food(&mut game, &container, "Base.Egg", 50.0, heat);
        game.bite_rng = seed_for_roll(true);
        let mut consumed = game.bite_rng.clone();
        assert_eq!(consumed.below(66), 0);
        let heaters = HashMap::from([(
            (x, y, z, index),
            CookingHeat {
                temperature: heat,
                microwave: false,
            },
        )]);
        game.process_cooking_pass(
            6_000,
            [(x.div_euclid(8), y.div_euclid(8))].into(),
            1,
            &heaters,
        )
        .unwrap();
        let food = game.inventory.items_in(&container).unwrap()[0]
            .food()
            .unwrap();
        assert!(food.cooking_time.unwrap() > 50.0, "{at:?}");
        assert!(food.is_cookable, "{at:?}");
        assert_eq!(
            game.bite_rng.clone().below(u32::MAX),
            consumed.below(u32::MAX),
            "{at:?}"
        );
    }

    let (x, y, z) = OVEN;
    let oven = object(OVEN, 1);
    // CakePrep's second threshold is 2*40 + 110/2 = 135.
    seed_food(&mut game, &oven, "Base.CakePrep", 131.0, 3.0);
    let heaters = HashMap::from([(
        (x, y, z, 1),
        CookingHeat {
            temperature: 3.0,
            microwave: false,
        },
    )]);
    game.bite_rng = seed_for_roll(true);
    for minute in [1, 2] {
        game.process_cooking_pass(
            minute * 6_000,
            [(x.div_euclid(8), y.div_euclid(8))].into(),
            minute as i32,
            &heaters,
        )
        .unwrap();
        if minute == 1 {
            assert_eq!(game.bite_rng.clone().below(66), 0);
            assert!(
                game.inventory.items_in(&oven).unwrap()[0]
                    .food()
                    .unwrap()
                    .is_cookable
            );
        }
    }
    let cake = game.inventory.items_in(&oven).unwrap()[0].food().unwrap();
    assert_eq!(cake.cooking_time, Some(135.0));
    assert!(!cake.is_cookable);
    assert!(game.fires.flames.is_empty());
    assert!(game
        .outbox
        .iter()
        .all(|packet| packet.kind != PacketType::StartFire));
}
