//! Optional comparisons against separately captured stock client data.
use std::collections::BTreeMap;

pub(crate) fn moveable(records: &BTreeMap<String, String>) {
    if let Some(path) = std::env::var_os("NECROD_MOVEABLE_ORACLE") {
        let expected = std::fs::read_to_string(path).unwrap();
        let mut diff = Vec::new();
        for row in expected.lines() {
            let key = row.split('|').next().unwrap();
            if records.get(key).map(String::as_str) != Some(row) {
                diff.push((row, records.get(key)));
            }
        }
        assert_eq!(expected.lines().count(), records.len());
        assert!(
            diff.is_empty(),
            "{} unmatched: {:?}",
            diff.len(),
            &diff[..diff.len().min(6)]
        );
    }
}

pub(crate) fn loot(results: &BTreeMap<String, String>) {
    if let Some(path) = std::env::var_os("NECROD_LOOT_ORACLE") {
        let oracle = std::fs::read_to_string(path).unwrap();
        let mut mismatches = Vec::new();
        for row in oracle.lines() {
            let (name, kind) = row.split_once('\t').unwrap();
            if results.get(name).map(String::as_str) != Some(kind) {
                mismatches.push((name, kind, results.get(name)));
            }
        }
        assert!(oracle.lines().count() > 4000);
        assert!(
            mismatches.is_empty(),
            "{} categories differ: {:?}",
            mismatches.len(),
            &mismatches[..mismatches.len().min(12)]
        );
    }
}
