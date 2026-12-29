//! Four environment settings configure the world: where the
//! install is (`NECROD_MEDIA`), which map (`NECROD_MAP`), the loot seed
//! (`NECROD_SEED`) and where the world is kept (`NECROD_SAVE`). Only the
//! persistence timer may also read its diagnostic threshold. Two recovery
//! tests pass the parent PID to a child copy of the test executable. Check
//! those reads separately. An environment variable that changes gameplay (a debug
//! drop, a spawn on join) is a hidden switch, and a server that ships one is not
//! the server that was tested. Test aids belong in a mod or in a command with a
//! permission gate, where they are visible.
//!
//! This scans the source of the server and of the crates it runs the game from.

use std::fs;
use std::path::{Path, PathBuf};

const ALLOWED: [&str; 4] = ["NECROD_MEDIA", "NECROD_MAP", "NECROD_SEED", "NECROD_SAVE"];

// Neither PID is a server option. Match the exact test, its local constant
// and the call site so a new production read in the same file still fails.
fn recovery_test_read(file: &Path, lines: &[&str], index: usize) -> bool {
    let (test, key) = if file.ends_with("nec-persist/src/sqlite.rs") {
        (
            "interrupted_pose_batch_recovers_previous_complete_pair",
            "NEC_TEST_POSE_PARENT",
        )
    } else if file.ends_with("nec-server/src/game/ordinary_zombies.rs") {
        (
            "abrupt_exit_recovers_last_pose_damage_and_retirement_as_a_whole",
            "NEC_TEST_POSE_REOPEN_PARENT",
        )
    } else {
        return false;
    };
    if !lines[index].contains("std::env::var(CHILD)") {
        return false;
    }
    let before = &lines[..index];
    let Some(start) = before
        .iter()
        .rposition(|s| s.trim_start().starts_with("fn "))
    else {
        return false;
    };
    start > 0
        && before[start - 1].trim() == "#[test]"
        && before[start].trim() == format!("fn {test}() {{")
        && before[start + 1..]
            .iter()
            .all(|s| !s.trim().starts_with('}'))
        && before[start + 1..]
            .iter()
            .any(|s| s.trim() == format!("const CHILD: &str = \"{key}\";"))
}

fn sources(dir: &Path, out: &mut Vec<PathBuf>) {
    for entry in fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            sources(&path, out);
        } else if path.extension().is_some_and(|ext| ext == "rs") {
            out.push(path);
        }
    }
}

#[test]
fn the_environment_is_read_only_for_the_four_configuration_names() {
    let crates = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
    let mut files = Vec::new();
    for name in [
        "nec-server",
        "nec-game",
        "nec-persist",
        "nec-proto",
        "nec-world",
    ] {
        sources(&crates.join(name).join("src"), &mut files);
    }
    // Built from pieces so this file does not match itself.
    let needle = format!("env{}var", "::");
    let mut found = 0;
    let mut diagnostic_reads = 0;
    let mut recovery_reads = 0;
    let mut offenders = Vec::new();
    for file in files {
        let text = fs::read_to_string(&file).unwrap();
        let lines: Vec<&str> = text.lines().collect();
        for (index, line) in lines.iter().enumerate() {
            if !line.contains(&needle) || line.trim_start().starts_with("//") {
                continue;
            }
            if recovery_test_read(&file, &lines, index) {
                recovery_reads += 1;
                continue;
            }
            // The name is on this line or the next two (rustfmt may wrap the call).
            let context = lines[index..lines.len().min(index + 3)].join(" ");
            if file == crates.join("nec-persist/src/sqlite/timing.rs")
                && context.contains("\"NECROD_SLOW_SAVE_MS\"")
            {
                diagnostic_reads += 1;
                continue;
            }
            found += 1;
            if !ALLOWED
                .iter()
                .any(|name| context.contains(&format!("\"{name}\"")))
            {
                offenders.push(format!("{}:{}: {}", file.display(), index + 1, line.trim()));
            }
        }
    }
    assert!(
        offenders.is_empty(),
        "environment reads outside the allowed names:\n{}",
        offenders.join("\n")
    );
    // The scan is looking at the right place: the four reads exist.
    assert_eq!(found, 4, "expected exactly the four configuration reads");
    assert_eq!(
        diagnostic_reads, 1,
        "expected one save timer threshold read"
    );
    assert_eq!(
        recovery_reads, 2,
        "expected both recovery tests to pass the parent PID"
    );
}

#[test]
fn a_production_read_of_the_same_child_key_is_rejected() {
    let file = Path::new("nec-persist/src/sqlite.rs");
    let lines = [
        "#[test]",
        "fn interrupted_pose_batch_recovers_previous_complete_pair() {",
        "const CHILD: &str = \"NEC_TEST_POSE_PARENT\";",
        "let parent = std::env::var(CHILD);",
        "}",
        "fn run() {",
        "let parent = std::env::var(CHILD);",
    ];
    assert!(recovery_test_read(file, &lines, 3));
    assert!(!recovery_test_read(file, &lines[1..], 2));
    assert!(!recovery_test_read(file, &lines, 6));
    assert!(!recovery_test_read(Path::new("src/main.rs"), &lines, 3));
}
