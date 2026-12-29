//! Lists accepted recipe ids as `id<TAB>capability` (default, stable format).
//! `--diagnostics` additionally prints `id<TAB>rejected<TAB>reason` rows for
//! recipes the parser refused, after the accepted rows.
use nec_game::craft_content::Catalog;
use std::{env, path::PathBuf};

fn main() {
    let mut diagnostics = false;
    let mut media = None;
    for arg in env::args_os().skip(1) {
        if arg == "--diagnostics" {
            diagnostics = true;
        } else if media.is_none() {
            media = Some(PathBuf::from(arg));
        }
    }
    let media = media
        .unwrap_or_else(|| PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../assets"));
    let (catalog, rejected) = if diagnostics {
        Catalog::load_with_diagnostics(&media)
    } else {
        (Catalog::load(&media), Vec::new())
    };
    let mut rows = Vec::new();
    rows.extend(catalog.recipes.keys().map(|id| (id, "craft")));
    rows.extend(catalog.drying_recipes.keys().map(|id| (id, "drying")));
    rows.extend(catalog.research.keys().map(|id| (id, "research")));
    rows.sort_unstable();
    for (id, capability) in rows {
        println!("{id}\t{capability}");
    }
    if diagnostics {
        let mut rejected: Vec<_> = rejected.iter().map(|d| (&d.id, d.reason.to_string())).collect();
        rejected.sort_unstable();
        for (id, reason) in rejected {
            println!("{id}\trejected\t{reason}");
        }
    }
}
