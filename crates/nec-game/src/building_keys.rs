//! Stock eligibility and durable map-building lock IDs (M5 §6f).

use crate::loot::Rng;
use nec_persist::Store;
use nec_world::BuildingId;
use std::collections::HashMap;
use std::io;
use std::path::Path;

pub fn threshold(key_loot: f32) -> f32 {
    (50.0 * key_loot).clamp(0.0, 90.0)
}

pub fn roll_spawn(rng: &mut Rng, threshold: f32) -> bool {
    (rng.below(100).min(rng.below(100)) as f32) < threshold
}

pub fn outfit_eligible(outfit: &str) -> bool {
    !["Inmate", "Backpacker", "Stripper", "Naked", "Evacuee"]
        .iter()
        .any(|part| outfit.contains(part))
        && !matches!(
            outfit,
            "Bathrobe"
                | "Bedroom"
                | "Hobbo"
                | "HockeyPyscho"
                | "HospitalPatient"
                | "Swimmer"
                | "Bandit"
        )
}

pub fn room_eligible(outfit: &str, room: &str) -> bool {
    match room {
        "cells" => false,
        "prisoncells" => outfit.contains("Police") || outfit == "PrisonGuard",
        _ => true,
    }
}

const RESIDENTIAL: &[&str] = &["bedroom", "livingroom", "kitchen"];
/// The ordered returns of VirtualZombieManager.checkZombieKeyForBuilding.
/// The later allow branches have the same result as the stock final allow,
/// after the restrictive outfit and secure-room branches have run.
pub fn building_eligible(outfit: &str, rooms: &[&str]) -> bool {
    let has = |room: &str| rooms.contains(&room);
    let matches = |terms: &[&str]| terms.iter().any(|term| outfit.contains(term));
    let any = |names: &[&str]| names.iter().any(|room| has(room));
    let all = |names: &[&str]| names.iter().all(|room| has(room));

    if outfit.is_empty() {
        return false;
    }
    if outfit == "Security" || outfit.contains("Survivalist") {
        return true;
    }
    if matches!(outfit, "Young" | "Student") || matches(&["Generic", "Dress"]) {
        return all(RESIDENTIAL);
    }
    if matches(&["Army", "Ghillie"]) && any(&["armyhanger", "armystorage"])
        || matches(&["Police"]) && has("policestorage")
        || matches(&["PrisonGuard"]) && has("prisoncells")
        || matches(&["AmbulanceDriver", "Doctor", "Nurse", "Pharmacist"]) && has("hospitalroom")
    {
        return true;
    }
    if matches(&[
        "Fireman",
        "Police",
        "Ranger",
        "AmbulanceDriver",
        "Ghillie",
        "PrisonGuard",
        "Tourist",
    ]) {
        return false;
    }
    if matches(&["Army"]) {
        return has("bedroom");
    }
    if any(&["prisoncells", "policestorage"]) {
        return false;
    }
    // These remaining stock branches return true on a match. They also fall
    // through to true. Room selection above handles the restrictive branches.
    true
}

/// The room-based portion of ItemPickerJava.KeyNamer. These rules and display
/// strings come from the same installed assets the stock server reads.
#[derive(Clone, Default)]
pub struct KeyNames {
    building_rooms: Vec<String>,
    rooms: Vec<String>,
    room_substrings: Vec<String>,
    restaurants: Vec<String>,
    restaurant_substrings: Vec<String>,
    translations: HashMap<String, String>,
    vehicle_names: HashMap<String, String>,
    key_label: Option<String>,
}

impl KeyNames {
    pub fn load(media: &Path) -> Self {
        let rooms = std::fs::read_to_string(media.join("lua/server/Items/KeyNamer.lua"))
            .unwrap_or_default();
        let mut names = Self::parse(
            &rooms,
            crate::language::read(media, "IG_UI.json").unwrap_or_default(),
        );
        names.key_label = crate::language::read(media, "ItemName.json")
            .ok()
            .and_then(|mut items| items.remove("Base.Key1"));
        names
    }

    fn parse(rooms: &str, texts: HashMap<String, String>) -> Self {
        let mut names = Self::default();
        for line in rooms.lines().map(str::trim) {
            let Some((list, room)) = line
                .strip_prefix("KeyNamer.")
                .and_then(|call| call.split_once(":add(\""))
            else {
                continue;
            };
            let Some((room, _)) = room.split_once('"') else {
                continue;
            };
            let target = match list {
                "bigBuildingRooms" => &mut names.building_rooms,
                "rooms" => &mut names.rooms,
                "roomSubstrings" => &mut names.room_substrings,
                "restaurants" => &mut names.restaurants,
                "restaurantSubstrings" => &mut names.restaurant_substrings,
                _ => continue,
            };
            target.push(room.to_owned());
        }
        for (key, text) in texts {
            if let Some(model) = key.strip_prefix("IGUI_VehicleName") {
                names.vehicle_names.insert(model.to_owned(), text);
                continue;
            }
            if let Some(category) = key.strip_prefix("IGUI_").and_then(|k| k.strip_suffix("Key")) {
                names.translations.insert(category.to_owned(), text);
            }
        }
        names
    }

    pub fn vehicle_name(&self, model: &str) -> Option<&str> {
        self.vehicle_names.get(model).map(String::as_str)
    }

    pub fn for_room(&self, building: &[&str], room: &str) -> Option<String> {
        let category = self.category(building, room)?;
        self.translations
            .get(category)
            .map(|place| format!("{} - {place}", self.key_label.as_deref().unwrap_or("Key")))
    }

    fn category<'a>(&'a self, building: &[&str], room: &'a str) -> Option<&'a str> {
        let has = |name: &str| building.contains(&name);
        if RESIDENTIAL.iter().all(|name| has(name)) {
            return Some("Residential");
        }
        // These rooms approximate the stock zone tags where the lot header
        // carries the room names but the server has no zone index.
        if has("prisoncells") {
            return Some("Prison");
        }
        if has("policestorage") {
            return Some("Police");
        }
        if let Some(name) = self
            .building_rooms
            .iter()
            .take_while(|name| name.as_str() != "storageunit" || !has("bedroom"))
            .find(|name| has(name))
        {
            return Some(name);
        }
        if has("armystorage") {
            return Some("Army");
        }
        let room_match = |names: &'a [String], substring| {
            names
                .iter()
                .find(|name| {
                    if substring {
                        room.contains(name.as_str())
                    } else {
                        room == name.as_str()
                    }
                })
                .map(String::as_str)
        };
        room_match(&self.rooms, false)
            .or_else(|| room_match(&self.room_substrings, true))
            .or_else(|| room_match(&self.restaurants, false))
            .or_else(|| room_match(&self.restaurant_substrings, true))
    }
}

/// Resolve once and persist the lock ID before a key or door can expose it.
pub fn lock_id(store: &mut dyn Store, building: BuildingId, seed: u64) -> io::Result<i32> {
    let (id, write) = plan_lock(store, building, seed)?;
    if let Some(write) = write {
        store.commit(&[write])?;
    }
    Ok(id)
}

/// A map-loot roll must commit the new lock together with its first key.
pub fn plan_lock(store: &dyn Store, building: BuildingId, seed: u64)
    -> io::Result<(i32, Option<nec_persist::StoreWrite>)> {
    let name = format!(
        "building-lock/{}/{}/{}",
        building.cell.0, building.cell.1, building.index
    );
    if let Some(bytes) = store.try_meta(&name)? {
        let bytes = bytes.try_into().map_err(|_| {
            io::Error::new(io::ErrorKind::InvalidData, "invalid building lock record")
        })?;
        return Ok((i32::from_be_bytes(bytes), None));
    }
    let mut seed = seed;
    for byte in name.bytes() {
        seed = (seed ^ u64::from(byte)).wrapping_mul(0x100_0000_01b3);
    }
    let id = Rng::new(seed).below(100_000_000) as i32;
    let write = nec_persist::StoreWrite::put(nec_persist::Key::Meta(name), id.to_be_bytes().to_vec());
    Ok((id, Some(write)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use nec_persist::MemoryStore;

    #[test]
    fn stock_branch_order_and_indoor_gate() {
        assert!(building_eligible("Classy", &[]));
        assert!(!building_eligible("Generic01", &["motelroom"]));
        assert!(building_eligible("Generic01", RESIDENTIAL));
        assert!(building_eligible("Police", &["policestorage"]));
        assert!(!building_eligible("Police", RESIDENTIAL));
        assert!(!building_eligible("Fireman", &["firestorage"]));
        assert!(building_eligible("Survivalist", &["prisoncells"]));
        assert!(!room_eligible("Survivalist", "prisoncells"));
        assert!(!room_eligible("Police", "cells"));
        assert!(room_eligible("Police", "prisoncells"));
        assert!(!outfit_eligible("Backpacker"));
        assert!(!outfit_eligible("HockeyPyscho"));
        assert!(outfit_eligible("HockeyPsycho"));
    }

    #[test]
    fn key_name_uses_stock_room_order_and_display_text() {
        let names = KeyNames::parse(
            r#"
            KeyNamer.bigBuildingRooms:add("hospitalroom");
            KeyNamer.rooms:add("bakery");
            KeyNamer.roomSubstrings:add("bank");
            "#,
            HashMap::from([
                ("IGUI_hospitalroomKey".into(), "Hospital".into()),
                ("IGUI_bakeryKey".into(), "Bakery".into()),
                ("IGUI_bankKey".into(), "Bank".into()),
                ("IGUI_ResidentialKey".into(), "Residence".into()),
            ]),
        );
        assert_eq!(
            names.for_room(RESIDENTIAL, "kitchen").as_deref(),
            Some("Key - Residence")
        );
        assert_eq!(
            names
                .for_room(&["bakery", "hospitalroom"], "bakery")
                .as_deref(),
            Some("Key - Hospital")
        );
        assert_eq!(
            names.for_room(&["bakery"], "bakery").as_deref(),
            Some("Key - Bakery")
        );
        assert_eq!(
            names.for_room(&["bankstorage"], "bankstorage").as_deref(),
            Some("Key - Bank")
        );
        assert_eq!(names.for_room(&["shed"], "shed"), None);
    }

    #[test]
    fn a_saved_building_lock_survives_a_seed_change() {
        let mut store = MemoryStore::default();
        let building = BuildingId {
            cell: (42, 19),
            index: 2,
        };
        let key = lock_id(&mut store, building, 1).unwrap();
        assert_eq!(lock_id(&mut store.clone(), building, 99).unwrap(), key);
        assert!((0..100_000_000).contains(&key));
    }
}
