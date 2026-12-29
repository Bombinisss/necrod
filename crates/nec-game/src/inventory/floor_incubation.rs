use super::{decode_floor, FloorItem, Inventory, ItemCatalog, ItemRecord, Key, Store, StoreWrite};
use nec_proto::classes::FoodTail;
use std::collections::{BTreeSet, HashSet};
use std::ops::Bound::{Excluded, Unbounded};

type Square = (i32, i32, i32);
const CURSORS: &str = "m8:floor-egg-hour:";

#[derive(Default)]
pub(super) struct FloorIncubation {
    hour: Option<i64>,
    sites: BTreeSet<Square>,
    last: Option<Square>,
}

fn cursor_key((x, y, z): Square, id: i32) -> Key {
    Key::Meta(format!("{CURSORS}{x}:{y}:{z}:{id}"))
}

pub fn fertile_floor_egg(catalog: &ItemCatalog, item: &ItemRecord) -> Option<FoodTail> {
    let child = match catalog.info(item.registry_id())?.full_type.as_str() {
        "Base.Egg" => "chick",
        "Base.TurkeyEgg" => "turkeypoult",
        _ => return None,
    };
    let food = item.food()?;
    let fertility = food.fertilized.as_ref()?;
    if fertility.animal_hatch != child
        || fertility.animal_hatch_breed.is_empty()
        || fertility.time_to_hatch <= 0
        || fertility.fertilized_time < 0
        || fertility.mother_id <= 0
        || fertility.genome.is_empty()
    {
        return None;
    }
    let mut names = HashSet::new();
    let mut ids = HashSet::new();
    fertility
        .genome
        .iter()
        .all(|gene| {
            !gene.name.is_empty()
                && names.insert(&gene.name)
                && ids.insert(gene.id)
                && gene.alleles.iter().all(|allele| {
                    allele.name == gene.name && allele.value.is_finite() && allele.ratio.is_finite()
                })
        })
        .then_some(food)
}

impl FloorIncubation {
    pub(super) fn load(store: &dyn Store) -> Self {
        let mut this = Self::default();
        match store.meta_entries(CURSORS) {
            Ok(entries) => {
                for (key, _) in entries {
                    let mut parts = key[CURSORS.len()..].split(':');
                    if let (Some(x), Some(y), Some(z), Some(_), None) = (
                        parts.next().and_then(|n| n.parse().ok()),
                        parts.next().and_then(|n| n.parse().ok()),
                        parts.next().and_then(|n| n.parse().ok()),
                        parts.next(),
                        parts.next(),
                    ) {
                        this.sites.insert((x, y, z));
                    }
                }
            }
            Err(error) => eprintln!("m8: could not load floor egg cursors: {error}"),
        }
        this
    }

    pub(super) fn sample(&mut self, age: f64) {
        self.hour = (age.is_finite() && age >= 0.0).then_some(age.floor() as i64);
    }

    pub(super) fn stage_square(
        &self,
        at: Square,
        old: &[FloorItem],
        new: &[FloorItem],
        catalog: &ItemCatalog,
        batch: &mut Vec<StoreWrite>,
    ) -> bool {
        let eligible_ids = |items: &[FloorItem]| -> HashSet<_> {
            items
                .iter()
                .filter(|item| fertile_floor_egg(catalog, &item.record).is_some())
                .map(|item| item.record.id())
                .collect()
        };
        let new = eligible_ids(new);
        let old = eligible_ids(old);
        for &id in old.difference(&new) {
            batch.push(StoreWrite::delete(cursor_key(at, id)));
        }
        if let Some(hour) = self.hour {
            for &id in new.difference(&old) {
                batch.push(StoreWrite::put(
                    cursor_key(at, id),
                    hour.to_be_bytes().to_vec(),
                ));
            }
        }
        !new.is_empty()
    }

    pub(super) fn schedule(&mut self, at: Square, has_eggs: bool) {
        if has_eggs {
            self.sites.insert(at);
        } else {
            self.sites.remove(&at);
        }
    }
}

impl Inventory {
    /// Older untracked floor squares are discovered when their chunk is
    /// materialized. Previously tracked eggs remain scheduled while unloaded.
    pub fn discover_floor_incubation(&mut self, wx: i32, wy: i32) {
        for ((x, y, z), items) in self.floor_items_in_chunk(wx, wy) {
            if items
                .iter()
                .any(|item| fertile_floor_egg(&self.catalog, &item.record).is_some())
            {
                self.floor_incubation
                    .schedule((wx * 8 + i32::from(x), wy * 8 + i32::from(y), z), true);
            }
        }
    }

    pub fn poll_floor_incubation(&mut self, limit: usize) -> Vec<Square> {
        let tracker = &mut self.floor_incubation;
        let sites: Vec<_> = match tracker.last {
            Some(last) => tracker
                .sites
                .range((Excluded(last), Unbounded))
                .chain(tracker.sites.range(..=last))
                .take(limit)
                .copied()
                .collect(),
            None => tracker.sites.iter().take(limit).copied().collect(),
        };
        tracker.last = sites.last().copied();
        sites
    }

    pub fn forget_floor_incubation(&mut self, at: Square) {
        self.floor_incubation.schedule(at, false);
    }

    pub fn floor_items_at(&self, (x, y, z): Square) -> Vec<FloorItem> {
        let mut items = self
            .store
            .get(&Key::FloorItems { x, y, z })
            .and_then(|bytes| decode_floor(&bytes))
            .unwrap_or_default();
        for item in &mut items {
            self.catalog.normalize_saved_item(&mut item.record, 32);
        }
        items
    }

    pub fn floor_egg_hour(&self, at: Square, id: i32) -> Option<i64> {
        self.store
            .get(&cursor_key(at, id))
            .and_then(|bytes| bytes.try_into().ok())
            .map(i64::from_be_bytes)
    }
}

pub fn floor_egg_hour_write(at: Square, id: i32, hour: i64) -> StoreWrite {
    StoreWrite::put(cursor_key(at, id), hour.to_be_bytes().to_vec())
}
