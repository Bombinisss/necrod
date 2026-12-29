//! World-specific poisonous varieties used by stock's item factory and join payload.

use crate::loot::Rng;
use nec_persist::Store;
use nec_proto::classes::FoodTail;
use std::io;

pub mod biomes;
pub mod definitions;
pub mod spawn;

const KEY: &str = "foraging:poisonous_food";
// Core.initPoisonousBerry and initPoisonousMushroom pass size - 1 to an
// exclusive upper bound. Ivy and MushroomGeneric7 are outside the roll.
const BERRIES: &[&str] = &[
    "Base.BerryGeneric1",
    "Base.BerryGeneric2",
    "Base.BerryGeneric3",
    "Base.BerryGeneric4",
    "Base.BerryGeneric5",
];
const MUSHROOMS: &[&str] = &[
    "Base.MushroomGeneric1",
    "Base.MushroomGeneric2",
    "Base.MushroomGeneric3",
    "Base.MushroomGeneric4",
    "Base.MushroomGeneric5",
    "Base.MushroomGeneric6",
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WildFood {
    pub berry: &'static str,
    pub mushroom: &'static str,
}

impl WildFood {
    fn saved(store: &dyn Store) -> Option<Self> {
        let value = store.meta(KEY)?;
        let (berry, mushroom) = std::str::from_utf8(&value).ok()?.split_once('\n')?;
        Some(Self {
            berry: BERRIES.iter().copied().find(|&name| name == berry)?,
            mushroom: MUSHROOMS.iter().copied().find(|&name| name == mushroom)?,
        })
    }

    fn rolled(seed: u64) -> Self {
        let mut rng = Rng::new(seed ^ 0x666f_7261_6765_6664);
        Self {
            berry: BERRIES[rng.below(BERRIES.len() as u32) as usize],
            mushroom: MUSHROOMS[rng.below(MUSHROOMS.len() as u32) as usize],
        }
    }

    pub(crate) fn load(store: &dyn Store, seed: u64) -> Self {
        Self::saved(store).unwrap_or_else(|| Self::rolled(seed))
    }

    pub fn load_or_create(store: &mut dyn Store, seed: u64) -> io::Result<Self> {
        if let Some(saved) = Self::saved(store) {
            return Ok(saved);
        }
        let food = Self::rolled(seed);
        store.set_meta(KEY, format!("{}\n{}", food.berry, food.mushroom).as_bytes())?;
        Ok(food)
    }

    pub(crate) fn apply(self, full_type: &str, food: &mut FoodTail) {
        let (power, detection) = if full_type == self.berry {
            (5, 1)
        } else if full_type == self.mushroom {
            (10, 2)
        } else {
            return;
        };
        food.poison_power = Some(power);
        food.poison_detection_level = Some(detection);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use nec_persist::MemoryStore;
    use std::path::Path;

    #[test]
    fn foraging_restores_the_world_choices_and_marks_new_items() {
        let assets = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
        let data = crate::GameData::load(&assets, "Muldraugh, KY").unwrap();
        let mut store = MemoryStore::new();
        let selected = WildFood::load_or_create(&mut store, 29).unwrap();
        let different_seed = (30..)
            .find(|&seed| WildFood::rolled(seed) != selected)
            .unwrap();
        assert_eq!(
            WildFood::load_or_create(&mut store, different_seed).unwrap(),
            selected
        );

        let inventory = data.inventory(Box::new(store), different_seed);
        assert_eq!(inventory.catalog().wild_food(), Some(selected));
        let build_food = |name| {
            let registry_id = inventory.catalog().lookup(name).unwrap();
            inventory
                .build_item(registry_id, 18)
                .unwrap()
                .food()
                .unwrap()
        };
        let berry = build_food(selected.berry);
        assert_eq!(berry.poison_power, Some(5));
        assert_eq!(berry.poison_detection_level, Some(1));
        let mushroom = build_food(selected.mushroom);
        assert_eq!(mushroom.poison_power, Some(10));
        assert_eq!(mushroom.poison_detection_level, Some(2));
        let other_berry = BERRIES
            .iter()
            .copied()
            .find(|&name| name != selected.berry)
            .unwrap();
        assert_eq!(build_food(other_berry).poison_power.unwrap_or(0), 0);
    }
}
