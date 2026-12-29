//! Generate the Build 42 checksum index from an installed stock media directory.
//! cargo run -p nec-server --example stock_checksums -- <media> <output> [mod-media ...]
use md5::{Digest, Md5};
use std::{
    fmt::Write,
    fs, io,
    path::{Path, PathBuf},
};

fn collect(
    root: &Path,
    dir: &Path,
    ext: &str,
    files: &mut Vec<(String, PathBuf)>,
) -> io::Result<()> {
    for entry in fs::read_dir(dir)? {
        let path = entry?.path();
        if path.is_dir() {
            collect(root, &path, ext, files)?;
        } else if path
            .extension()
            .is_some_and(|s| s.eq_ignore_ascii_case(ext))
        {
            let name = path
                .strip_prefix(root)
                .unwrap()
                .to_str()
                .unwrap()
                .replace('\\', "/")
                .to_lowercase();
            files.push((format!("media/{name}"), path));
        }
    }
    Ok(())
}

fn main() -> io::Result<()> {
    let mut args = std::env::args_os().skip(1);
    let root = PathBuf::from(args.next().expect("stock media directory"));
    let output = args.next().expect("output index");
    let mods: Vec<PathBuf> = args.map(PathBuf::from).collect();
    for dir in &mods {
        assert!(dir.is_dir(), "missing mod media directory");
    }
    let mut totals = String::new();
    let mut index = String::new();
    let mut group = Md5::new();
    let mut entries = String::new();
    let mut count = 0;
    for (category, dirs, ext) in [
        ("script", &["scripts"][..], "txt"),
        ("animation", &["AnimSets", "actiongroups"][..], "xml"),
        (
            "lua",
            &["lua/shared", "lua/client", "lua/server"][..],
            "lua",
        ),
    ] {
        let mut total = Md5::new();
        let mut files = Vec::new();
        let mut overrides = std::collections::HashMap::new();
        // Lua loads each side separately. ScriptManager groups all mod scripts
        // after base files. AdvancedAnimator orders the two folders together.
        let batches: Vec<&[&str]> = if category == "lua" {
            dirs.chunks(1).collect()
        } else {
            vec![dirs]
        };
        for batch in batches {
            let mut added = Vec::new();
            for dir in batch {
                collect(&root, &root.join(dir), ext, &mut added)?;
            }
            let sort = |v: &mut Vec<(String, PathBuf)>| {
                v.sort();
                if category == "script" {
                    v.sort_by_key(|(name, _)| {
                        !name.rsplit('/').next().unwrap().starts_with("template_")
                    });
                }
            };
            sort(&mut added);
            files.extend(added);
            let mut scripts = Vec::new();
            for media in &mods {
                let mut added = Vec::new();
                for dir in batch {
                    let sub = media.join(dir);
                    if sub.is_dir() {
                        collect(media, &sub, ext, &mut added)?;
                    }
                }
                overrides.extend(added.iter().cloned());
                if category == "script" {
                    scripts.extend(added);
                } else {
                    sort(&mut added);
                    files.extend(added);
                }
            }
            sort(&mut scripts);
            files.extend(scripts);
        }
        let mut seen = std::collections::HashSet::new();
        assert!(!files.is_empty());
        for (name, original) in files {
            if !seen.insert(name.clone()) {
                continue;
            }
            let path = overrides.get(&name).unwrap_or(&original);
            let mut data = fs::read(path)?;
            data.retain(|b| *b != b'\r');
            total.update(&data);
            group.update(&data);
            writeln!(entries, "{:x} {name}", Md5::digest(&data)).unwrap();
            count += 1;
            if count == 20 {
                writeln!(index, "@{:x}", group.finalize_reset()).unwrap();
                index.push_str(&entries);
                entries.clear();
                count = 0;
            }
        }
        writeln!(totals, "{:x}", total.finalize()).unwrap();
        // ScriptManager starts the list, AdvancedAnimator finishes the partial
        // group left by scripts. LuaManager then starts a new group.
        if category != "script" && count != 0 {
            writeln!(index, "@{:x}", group.finalize_reset()).unwrap();
            index.push_str(&entries);
            entries.clear();
            count = 0;
        }
    }
    fs::write(output, totals + &index)
}
