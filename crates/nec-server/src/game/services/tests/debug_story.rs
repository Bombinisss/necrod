use super::*;
use crate::game::vehicles::VehicleRules;
use nec_game::{fixtures::store_with_failure_injection, vehicle_content::VehicleContent};
use std::sync::Arc;

#[test]
fn debug_story_checks_role_and_residency_and_retries_without_natural_markers() {
    let media = nec_game::find_media_dir().unwrap();
    let data = nec_game::GameData::load(&media, "Muldraugh, KY").unwrap();
    let content = Arc::new(VehicleContent::load(&media, "Muldraugh, KY"));
    let (store, fail) = store_with_failure_injection(Box::new(MemoryStore::new()));
    let mut game = Game::new(data.inventory(store, 523));
    game.set_world(data.world.clone());
    game.load_foraging(Some(&media), &data.game_map, "", 19).unwrap();
    let zones = game.foraging.as_mut().unwrap();
    for (x, y, name, bounds, center) in [
        (11259, 6748, "Nav", [11258, 6717, 8, 179], Some([11262., 6748.])),
        (11259, 6846, "TownZone", [11256, 6752, 8, 144], Some([11260., 6844.])),
        (11264, 6846, "TownZone", [11264, 6768, 16, 128], None),
        (11401, 6902, "Nav", [11396, 6755, 8, 272], Some([11400., 6900.])),
    ] {
        let zone = zones.ground_zone(x, y).unwrap().unwrap();
        assert_eq!(zone.name.as_ref(), name);
        assert_eq!([zone.x, zone.y, zone.width.into(), zone.height.into()], bounds);
        let chunk = (x / 8, y / 8);
        let road = content.debug_story_road(chunk, zone);
        assert_eq!(road.map(|r| r.center(chunk, 5.)), center);
    }
    game.set_vehicle_content(content, VehicleRules::default())
        .unwrap();
    game.clutter = crate::game::story_clutter::Clutter::load(&media).unwrap();
    bind(&mut game, 1, "Alice", "admin");
    bind(&mut game, 2, "Bob", "user");
    let zone = b"\x46\x1d\xcc\x00\x46\x15\x20\x00\0\0\0\0\0\0\0\x01\0\x0eNasty Mattress";
    let road = b"\x46\x1e\x30\x00\x46\x14\xd8\x00\0\0\0\0\0\0\0\0\0\x09Burnt Car";
    let count = |g: &Game| g.inventory.store().meta_entries("story:").unwrap().len();
    game.on_debug_story(1, zone).unwrap();
    game.positions.insert(1, (10110., 9544., 0.));
    game.on_debug_story(2, zone).unwrap();
    game.on_debug_story(2, road).unwrap();
    assert_eq!(count(&game), 0);
    fail();
    assert!(game.on_debug_story(1, road).is_err());
    assert_eq!(count(&game), 0);
    game.on_debug_story(1, road).unwrap();
    game.on_debug_story(1, zone).unwrap();
    game.on_debug_story(1, zone).unwrap();
    assert_eq!(count(&game), 3);
    for marker in [
        "road:debug:10124:9526:0",
        "zone:debug:10099:9544:0",
        "zone:debug:10099:9544:1",
    ] {
        assert!(game
            .inventory
            .store()
            .try_meta(&format!("story:{marker}"))
            .unwrap()
            .is_some());
    }

    // Stock packet 299, roof of the mall. The street story has no Nav
    // on this floor. A failed zone publication must leave no drops behind.
    game.positions.insert(1, (13945., 5914., 0.));
    let elevated = |bytes: &[u8]| {
        let mut payload = bytes.to_vec();
        for (field, coord) in payload.chunks_exact_mut(4).zip([13916f32, 5901., 2.]) {
            field.copy_from_slice(&coord.to_be_bytes());
        }
        payload
    };
    let drops = |g: &Game, z| (13911..13920).flat_map(|x| (5896..5905).map(move |y| (x, y, z)))
        .map(|at| g.inventory.floor_items_at(at).len()).sum::<usize>();
    game.on_debug_story(1, &elevated(road)).unwrap();
    assert_eq!(count(&game), 3);
    fail();
    assert!(game.on_debug_story(1, &elevated(zone)).is_err());
    assert_eq!(count(&game), 3);
    assert_eq!(drops(&game, 2), 0);
    game.on_debug_story(1, &elevated(zone)).unwrap();
    assert_eq!(count(&game), 4);
    assert!(game.inventory.store().try_meta("story:zone:debug:13916:5901:2:0").unwrap().is_some());
    assert!((3..=6).contains(&drops(&game, 2)));
    assert_eq!(drops(&game, 1) + drops(&game, 0), 0);
}
