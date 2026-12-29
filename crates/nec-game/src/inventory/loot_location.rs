use super::{Inventory, SquareView};
use crate::loot::Force;

impl Inventory {
    pub(super) fn loot_location(
        &self,
        (x, y, z): (i32, i32, i32),
        square: Option<&SquareView>,
        kind: Force,
        names: &[String],
    ) -> bool {
        if kind == Force::Zones {
            // ItemPickerJava always requests the zones at z=0, even upstairs.
            return self.loot.in_zone(x, y, names);
        }
        let Some(map) = self.world.authored_map() else {
            return false;
        };
        let matches = |x, y, sq: Option<&SquareView>, sprites: &[i32]| {
            sq.is_some_and(|s| {
                s.sprites.iter().enumerate().any(|(i, id)| {
                    sprites.contains(id) && !self.burnt_map_objects.contains(&(x, y, z, i as i16))
                })
            }) || self
                .built
                .get(&(x, y, z))
                .is_some_and(|objects| objects.iter().any(|obj| sprites.contains(&obj.sprite)))
        };
        let sprites = || {
            names
                .iter()
                .filter_map(|s| map.tiles().sprite_id(s))
                .collect::<Vec<_>>()
        };
        if kind == Force::Tiles {
            return matches(x, y, square, &sprites());
        }
        let Some((_, index)) = map.room_id_at(x, y, z) else {
            return false;
        };
        let Some(building) = map.building_id_at(x, y, z) else {
            return false;
        };
        let rooms = map.building_rooms(building);
        if kind == Force::Rooms {
            return rooms.iter().any(|(_, room)| names.contains(&room.name));
        }
        // forceForItems is a sprite search across the RoomDef bounding box.
        // RandomizedBuildingBase.maximumRoomCount in 42.23 is 500.
        if rooms.len() > 500 {
            return false;
        }
        let Some((_, room)) = rooms.iter().find(|(i, _)| *i == index) else {
            return false;
        };
        let sprites = sprites();
        if sprites.is_empty() {
            return false;
        }
        let mut bounds = (i32::MAX, i32::MAX, i32::MIN, i32::MIN);
        for &(l, t, w, h) in &room.rectangles {
            bounds = (
                bounds.0.min(l),
                bounds.1.min(t),
                bounds.2.max(l + w),
                bounds.3.max(t + h),
            );
        }
        (bounds.0..bounds.2).any(|i| {
            (bounds.1..bounds.3)
                .any(|j| matches(i, j, self.world.square(i, j, z).as_ref(), &sprites))
        })
    }
}

#[test]
fn installed_location_rules_select_lists_on_first_exploration() {
    let media = crate::find_media_dir().unwrap();
    let data = crate::GameData::load(&media, "Muldraugh, KY").unwrap();
    let mut inv = data.inventory(Box::new(nec_persist::MemoryStore::new()), 4242);
    inv.set_loot_tables(
        crate::loot::LootTables::from_items_dir(&media.join("lua/server/Items")).unwrap(),
    );
    for ((x, y, z, object), room, kind, expected) in [
        (
            (8156, 11737, 0, 1),
            "firegarage",
            "locker",
            "FireDeptLockers",
        ),
        ((6630, 5325, 0, 2), "kitchen", "fridge", "FridgeRich"),
        (
            (6629, 5323, 1, 4),
            "bedroom",
            "desk",
            "OfficeDeskHomeClassy",
        ),
        (
            (10683, 9927, 0, 3),
            "bedroom",
            "sidetable",
            "BedroomSidetableChild",
        ),
    ] {
        let id = data.world.room_id_at(x, y, z).unwrap();
        let square = inv.world.square(x, y, z).unwrap();
        assert_eq!(square.room.as_deref(), Some(room));
        assert_eq!(inv.container_specs(x, y, z, object).unwrap()[0].0, kind);
        if expected == "BedroomSidetableChild" {
            let dist = inv.loot.distributions_for(Some(room), kind);
            let (_, names) = dist
                .iter()
                .flat_map(|d| &d.procedural_lists)
                .find(|e| e.name == expected)
                .unwrap()
                .condition
                .as_ref()
                .unwrap();
            assert!(!inv.loot_location((x, y, z), Some(&square), Force::Tiles, names));
            assert!(inv.loot_location((x, y, z), Some(&square), Force::Items, names));
            assert!(!inv.loot_location(
                (x, y, z),
                Some(&square),
                Force::Rooms,
                &["firestorage".into()]
            ));
        }
        let site = [(x, y, z, object)];
        inv.explore_map_storage(&site).unwrap();
        assert_eq!(inv.room_rolls[&id].get(expected), Some(&1), "{room}/{kind}");
        inv.explore_map_storage(&site).unwrap();
        assert_eq!(inv.room_rolls[&id].get(expected), Some(&1));
    }
}
