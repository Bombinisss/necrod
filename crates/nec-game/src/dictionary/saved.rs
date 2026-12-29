//! Keep registry IDs stable across script insertions, including references in
//! nested item records, vehicle parts and previously generated chunks.
use nec_persist::{SqliteStore, Store};
use nec_proto::world_dictionary::WorldDictionary;
use std::{collections::HashMap, io};

const KEY: &str = "world:script-registry:v1";

fn invalid(reason: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, reason)
}

fn names(dict: &WorldDictionary) -> Vec<String> {
    dict.items
        .iter()
        .map(|n| format!("{}.{}", dict.modules[n.module], n.name))
        .chain(
            dict.entities
                .iter()
                .map(|n| format!("@{}.{}", dict.modules[n.module], n.name)),
        )
        .collect()
}

// Fingerprint the complete ordered list, including entity IDs. Never apply
// the historical insertion rule to a different script set by position alone.
fn fingerprint(names: &[String]) -> u64 {
    names
        .iter()
        .flat_map(|s| s.bytes().chain([b'\n']))
        .fold(0xcbf29ce484222325, |h, b| {
            (h ^ u64::from(b)).wrapping_mul(0x100000001b3)
        })
}

fn initial(current: &[String], versions: &[i32]) -> io::Result<Vec<String>> {
    if versions.is_empty() {
        return Ok(current.to_vec());
    }
    if versions.iter().all(|v| matches!(v, 251 | 252)) {
        let mut old = current.to_vec();
        old.retain(|n| n != "Base.NutritionistMag");
        if fingerprint(&old) == 0xa8fa1e99d1f8456c {
            return Ok(old);
        }
    }
    if versions == [253] && fingerprint(current) == 0x92d45f31eced9ba4 {
        return Ok(current.to_vec());
    }
    Err(invalid(
        "unrecognized or mixed pre-registry save. Restore an unmixed backup with matching scripts",
    ))
}

pub(crate) fn bind(store: &mut SqliteStore, dict: &mut WorldDictionary) -> io::Result<()> {
    let current = names(dict);
    let prior = store.try_meta(KEY)?;
    let mut order: Vec<String> = match &prior {
        Some(bytes) => serde_json::from_slice(bytes).map_err(io::Error::other)?,
        None => initial(&current, &store.payload_versions()?)?,
    };
    if order.is_empty() && !current.is_empty() {
        return Err(invalid("empty saved script registry"));
    }
    let mut ids: HashMap<String, usize> = order
        .iter()
        .cloned()
        .enumerate()
        .map(|(i, n)| (n, i))
        .collect();
    if ids.len() != order.len() {
        return Err(invalid("duplicate saved script registry entry"));
    }
    for name in &current {
        if !ids.contains_key(name) {
            ids.insert(name.clone(), order.len());
            order.push(name.clone());
        }
    }
    if order.len() != current.len() {
        return Err(invalid("installed scripts missing a saved item or entity"));
    }
    dict.next_info_id = i16::try_from(order.len()).map_err(|_| invalid("script registry full"))?;
    for (entry, name) in dict.items.iter_mut().chain(&mut dict.entities).zip(current) {
        entry.id = ids[&name] as i16;
    }
    let bytes = serde_json::to_vec(&order).map_err(io::Error::other)?;
    if prior.as_ref() != Some(&bytes) {
        store.set_meta(KEY, &bytes)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{dictionary, inventory::ItemCatalog};

    #[test]
    fn upgraded_world_preserves_item_and_entity_slots_across_reopen() {
        let scripts = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets/scripts");
        let catalog = crate::scripts::scan(&scripts).unwrap();
        let current = names(&dictionary::build(&catalog));
        assert_eq!(initial(&current, &[253]).unwrap(), current);
        let old = initial(&current, &[251]).unwrap();
        assert_eq!(old.len(), 5311);
        assert!(initial(&current, &[251, 253]).is_err());
        assert!(initial(&current[1..], &[251]).is_err());
        let mut store = SqliteStore::open_in_memory().unwrap();
        store
            .set_meta(KEY, &serde_json::to_vec(&old).unwrap())
            .unwrap();
        for _ in 0..2 {
            let mut dict = dictionary::build(&catalog);
            bind(&mut store, &mut dict).unwrap();
            let mut items = ItemCatalog::from_scripts(&catalog);
            items.bind_registry(&dict.items);
            for (name, id) in [
                ("Base.Nails", 3843),
                ("Base.Doily", 4207),
                ("Base.KnittingNeedles", 4393),
                ("Base.Hammer", 4744),
                ("Base.NutritionistMag", 5311),
            ] {
                assert_eq!(items.lookup(name), Some(id));
                assert_eq!(items.info(id).unwrap().full_type, name);
            }
            assert_eq!(dict.entities[0].id, 5092);
            assert!(items.info(5092).is_none());
            assert_eq!(dict.next_info_id, 5312);
        }
    }

    #[test]
    fn invalid_registry_is_not_replaced() {
        let mut store = SqliteStore::open_in_memory().unwrap();
        let mut dict = dictionary::build(&Default::default());
        for data in [r#"["Base.A","Base.A"]"#, r#"["Base.Missing"]"#, "invalid"] {
            store.set_meta(KEY, data.as_bytes()).unwrap();
            assert!(bind(&mut store, &mut dict).is_err());
            assert_eq!(store.try_meta(KEY).unwrap().unwrap(), data.as_bytes());
        }
    }
}
