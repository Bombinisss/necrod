//! Server-generated text is saved and replicated literally. Client UI language
//! is independent. Select the server locale once, before loading world data.
use std::{collections::HashMap, fs, io, path::Path, sync::OnceLock};

static LANGUAGE: OnceLock<String> = OnceLock::new();
static SHOW_CRAFTING_XP: OnceLock<bool> = OnceLock::new();

/// Core.getOptionShowCraftingXP is read on the authority alongside language.
pub fn show_crafting_xp() -> bool {
    SHOW_CRAFTING_XP.get().copied().unwrap_or(true)
}

fn crafting_xp_option(options: &str) -> bool {
    options
        .trim_start_matches('\u{feff}')
        .lines()
        .filter_map(|line| line.split_once('='))
        .filter(|(key, _)| key.trim().eq_ignore_ascii_case("showCraftingXP"))
        .next_back()
        .is_none_or(|(_, value)| !value.trim().eq_ignore_ascii_case("false"))
}

fn configured(options: &str) -> String {
    options
        .trim_start_matches('\u{feff}')
        .lines()
        .filter_map(|line| line.split_once('='))
        .filter(|(key, _)| key.trim().eq_ignore_ascii_case("language"))
        .map(|(_, code)| code.trim().to_ascii_uppercase())
        .next_back()
        .filter(|code| {
            !code.is_empty()
                && code.len() <= 64
                && code.bytes().all(|c| c.is_ascii_uppercase() || c == b'_')
        })
        .unwrap_or_else(|| "EN".into())
}

pub fn initialize(media: &Path, path: &Path) -> io::Result<()> {
    let mut language = match fs::read_to_string(path) {
        Ok(options) => {
            SHOW_CRAFTING_XP.get_or_init(|| crafting_xp_option(&options));
            configured(&options)
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => "EN".into(),
        Err(e) => return Err(e),
    };
    if language != "EN" && !media.join("lua/shared/Translate").join(&language).is_dir() {
        eprintln!("necrod: missing language {language}, falling back to EN");
        language = "EN".into();
    }
    eprintln!("necrod: server language {language}");
    LANGUAGE
        .set(language)
        .map_err(|_| io::Error::other("server language already set"))
}

pub fn read(media: &Path, file: &str) -> io::Result<HashMap<String, String>> {
    read_for(media, LANGUAGE.get().map_or("EN", String::as_str), file)
}

fn read_for(media: &Path, code: &str, file: &str) -> io::Result<HashMap<String, String>> {
    let root = media.join("lua/shared/Translate");
    let load = |lang: &str| -> io::Result<HashMap<String, String>> {
        let data = fs::read_to_string(root.join(lang).join(file))?;
        Ok(serde_json::from_str(data.trim_start_matches('\u{feff}'))?)
    };
    let mut labels = load("EN")?;
    if code != "EN" {
        match load(code) {
            Ok(local) => {
                for (key, value) in local {
                    if !value.is_empty() || !labels.contains_key(&key) {
                        labels.insert(key, value);
                    }
                }
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => (),
            Err(e) => eprintln!("necrod: using English for {code}/{file}: {e}"),
        }
    }
    Ok(labels)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn language_is_a_code_and_never_a_path() {
        assert!(crafting_xp_option("language=EN"));
        assert!(!crafting_xp_option(
            "\u{feff}showCraftingXP = false\r\nlanguage=PL"
        ));
        assert!(crafting_xp_option(
            "showCraftingXP=false\nshowCraftingXP=true"
        ));
        assert_eq!(configured("\u{feff}language=pl\r\n"), "PL");
        assert_eq!(configured("language=EN\nLanguage = es_mx"), "ES_MX");
        for bad in ["", "language=", "language=../PL", "language=C:\\tmp"] {
            assert_eq!(configured(bad), "EN");
        }
    }

    #[test]
    fn skill_book_feedback_selects_only_the_matching_localized_lines() {
        use std::collections::HashSet;
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
        for code in ["EN", "PL"] {
            let ui = read_for(&root, code, "IG_UI.json").unwrap();
            let messages = crate::content::ReadingFeedback::load(&mut ui.clone());
            let mut rng = crate::loot::Rng::new(72);
            for (advanced, keys) in [
                (true, &["DontGet", "TooComplicated", "DontUnderstand"][..]),
                (false, &["KnowSkill", "BookObsolete"][..]),
            ] {
                let expected: HashSet<_> = keys
                    .iter()
                    .map(|key| ui[&format!("IGUI_PlayerText_{key}")].as_str())
                    .collect();
                let actual: HashSet<_> = (0..100)
                    .map(|_| messages.choose(advanced, &mut rng))
                    .collect();
                assert_eq!(actual, expected);
            }
        }
    }

    #[test]
    fn language_tables_have_english_fallback_and_localized_templates() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
        let labels = read_for(&root, "PL", "ContextMenu.json").unwrap();
        assert_eq!(labels["ContextMenu_EvolvedRecipe_Salad"], "Sałatka");
        assert_eq!(labels["ContextMenu_EvolvedRecipe_RecipeName"], "%2 %1");
        assert_eq!(
            read_for(&root, "PL", "EvolvedRecipeName.json").unwrap()["Base.Carrots"],
            "Marchewka"
        );
        let english = read_for(&root, "EN", "ContextMenu.json").unwrap();
        assert_eq!(
            read_for(&root, "UNKNOWN", "ContextMenu.json").unwrap(),
            english
        );
        assert!(english.keys().all(|k| labels.contains_key(k)));
    }
}
