//! Stock ItemCodeOnCreate.onCreateSubjectBook.
use crate::{loot::Rng, scripts::ScriptCatalog};
use std::{collections::HashMap, sync::Arc};

#[path = "book_registry.rs"]
mod registry;

#[derive(Clone, Copy, PartialEq)]
enum Cover {
    Hardcover,
    Softcover,
    Both,
}

#[derive(Clone, Debug, Default)]
pub struct Titles {
    pools: Arc<HashMap<String, Vec<&'static str>>>,
    labels: Arc<HashMap<String, String>>,
}

impl Titles {
    pub(crate) fn load(scripts: &ScriptCatalog, mut labels: HashMap<String, String>) -> Self {
        labels.retain(|key, _| key.starts_with("IGUI_BookTitle_"));
        let mut pools = HashMap::new();
        for (name, script) in scripts.items.iter().zip(&scripts.item_scripts) {
            if !script.subject_book {
                continue;
            }
            let hard = script.tags.iter().any(|tag| {
                matches!(tag.as_str(), "base:hardcover" | "base:hollowbook" | "base:fancybook")
            });
            let soft = script.tags.iter().any(|tag| tag == "base:softcover");
            let cover = match (hard, soft) {
                (true, false) => Cover::Hardcover,
                (false, true) => Cover::Softcover,
                _ => Cover::Both,
            };
            // Stock scans the registry once. Repeating a subject in an item
            // script or matching several subjects never reweights a title.
            let mut keys = Vec::new();
            for &(binding, subjects, group) in registry::GROUPS {
                if (cover == Cover::Both || binding == Cover::Both || binding == cover)
                    && script.book_subjects.iter().any(|s| subjects.contains(&s.as_str()))
                {
                    keys.extend_from_slice(group);
                }
            }
            pools.insert(format!("{}.{}", name.module, name.name), keys);
        }
        Self { pools: Arc::new(pools), labels: Arc::new(labels) }
    }

    pub(crate) fn choose(&self, item: &str, rng: &mut Rng) -> Option<(&'static str, &str)> {
        let pool = self.pools.get(item).filter(|keys| !keys.is_empty())?;
        let key = pool[rng.below(pool.len() as u32) as usize];
        Some((key, self.labels.get(key).map_or(key, String::as_str)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{collections::HashSet, path::Path};

    #[test]
    fn stock_subject_books_match_cover_and_subject_and_save_localized_title() {
        let media = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
        let data = crate::GameData::load(&media, "Muldraugh, KY").unwrap();
        let scripts = crate::scripts::scan(&media.join("scripts")).unwrap();
        let ui = crate::language::read(&media, "IG_UI.json").unwrap();
        let titles = Titles::load(&scripts, ui);
        assert_eq!(titles.pools.len(), 122);
        assert_eq!(titles.pools.values().map(Vec::len).sum::<usize>(), 6125);
        let general = &titles.pools["Base.Book"];
        assert_eq!(general.len(), 397);
        assert!(!general.contains(&"IGUI_BookTitle_ABriefHistoryofSwimming"));
        assert!(general.contains(&"IGUI_BookTitle_ABusinessManifesto"));
        assert_eq!(titles.pools["Base.Book_Classic"], titles.pools["Base.HollowBook"]);
        assert_eq!(titles.pools["Base.BookFancy_Bible"].len(), 1);
        for (name, keys) in titles.pools.iter() {
            assert_eq!(keys.len(), keys.iter().collect::<HashSet<_>>().len());
            assert!(keys.iter().all(|key| titles.labels.contains_key(*key)));
            let reg = data.items.lookup(name).unwrap();
            let item = data.items.build(reg, 123, 42).unwrap_or_else(|| panic!("{name}"));
            let saved = nec_proto::item::ItemRecord::from_bytes(item.as_bytes().to_vec()).unwrap();
            let table = saved.mod_data().unwrap();
            let key = table.get_str("literatureTitle").unwrap();
            assert!(keys.contains(&key));
            let fields = saved.item_stats_fields().unwrap();
            assert!(!fields.custom_name);
            assert_eq!(fields.name.unwrap(), format!("{}: {}", data.items.display_name(name).unwrap(), titles.labels[key]));
            assert_eq!(saved.bag().is_some(), name.starts_with("Base.Hollow"));
            assert_eq!(data.items.build(reg, 123, 42).unwrap(), saved);
        }
    }
}
