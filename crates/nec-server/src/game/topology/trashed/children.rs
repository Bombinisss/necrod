//! RoomDef.isKidsRoom applies to a whole room, including a bedroom whose
//! only identifying feature is an object in its bounding rectangle.
use super::*;
use nec_world::{BuildingId, Room, WorldMap};

const MARKERS: [(&str, i32, i32); 5] = [
    ("furniture_seating_indoor_02", 12, 15),
    ("walls_decoration_01", 50, 51),
    ("location_community_school_01", 62, 63),
    ("floors_rugs_01", 63, 71),
    ("furniture_bedding_01", 36, 38),
];

fn markers(world: &WorldMap) -> HashSet<i32> {
    MARKERS
        .into_iter()
        .flat_map(|(sheet, first, last)| {
            (first..=last).filter_map(move |i| {
                if sheet == "furniture_bedding_01" && i == 37 {
                    return None;
                }
                world.tiles().sprite_id(&format!("{sheet}_{i}"))
            })
        })
        .collect()
}

fn protected(room: &Room, count: usize, mut marker_at: impl FnMut(At) -> bool) -> bool {
    if room.name == "kidsbedroom" {
        return true;
    }
    if count > 500 {
        return false;
    }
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
    (left..right).any(|x| (top..bottom).any(|y| marker_at((x, y, room.level))))
}

pub(super) fn exclusions(game: &Game, world: &WorldMap, owner: BuildingId) -> HashSet<usize> {
    let ids = markers(world);
    let rooms = world.building_rooms(owner);
    let count = rooms
        .iter()
        .filter(|(_, r)| !r.name.eq_ignore_ascii_case("emptyoutside"))
        .count();
    world.with_square_reads(|| {
        rooms
            .iter()
            .filter_map(|(index, room)| {
                if room.name.eq_ignore_ascii_case("emptyoutside") {
                    return None;
                }
                protected(room, count, |at @ (x, y, z)| {
                    game.server_cell_loaded(x, y)
                        && (game.object_rows(at).iter().any(|o| ids.contains(&o.sprite))
                            || world
                                .square(x, y, z)
                                .is_some_and(|sq| sq.sprites.iter().any(|s| ids.contains(s))))
                })
                .then_some(*index)
            })
            .collect()
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn stock_checks_the_whole_rectangle_only_on_the_room_level() {
        let mut room = Room {
            name: "bedroom".into(),
            level: 1,
            rectangles: vec![(3, 4, 1, 2), (4, 5, 1, 1)],
        };
        assert!(protected(&room, 500, |p| p == (4, 4, 1)));
        for excluded in [(4, 4, 0), (5, 5, 1), (3, 6, 1), (2, 5, 1)] {
            assert!(!protected(&room, 500, |p| p == excluded));
        }
        assert!(!protected(&room, 501, |_| panic!("large building scan")));
        room.name = "kidsbedroom".into();
        assert!(protected(&room, 501, |_| panic!("explicit room scan")));
    }

    #[test]
    fn rosewood_named_and_furnished_rooms_are_spared_but_their_neighbours_are_not() {
        let media = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
        let data = nec_game::GameData::load(&media, "Muldraugh, KY").unwrap();
        let world = &data.world;
        let mut game = Game::new(data.inventory(Box::new(nec_persist::MemoryStore::new()), 82));
        game.set_world(world.clone());
        assert_eq!(markers(world).len(), 19);
        assert!(
            !markers(world).contains(&world.tiles().sprite_id("furniture_bedding_01_37").unwrap())
        );
        for (x, y, other) in [
            (8234, 11547, (8241, 11547)),
            (7946, 11521, (7945, 11528)),
            (7943, 11504, (7947, 11504)),
        ] {
            game.positions
                .insert(1, ((x + 10) as f32, (y + 10) as f32, 0.));
            let owner = world.building_id_at(x, y, 1).unwrap();
            let excluded = exclusions(&game, world, owner);
            assert!(
                excluded.contains(&world.room_id_at(x, y, 1).unwrap().1),
                "{x},{y}"
            );
            assert_eq!(world.building_id_at(other.0, other.1, 1), Some(owner));
            assert!(!excluded.contains(&world.room_id_at(other.0, other.1, 1).unwrap().1));
        }
    }
}
