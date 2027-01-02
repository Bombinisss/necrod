use std::collections::HashMap;
use std::fs;
use std::path::Path;

#[derive(Clone, Default, Debug)]
pub struct Crop {
    pub season_recipe: Option<String>,
    pub seed_items: Vec<String>,
    pub produce: String,
    pub seed_yield: String,
    pub grow_hours: f64,
    pub rot_hours: Option<f64>,
    pub harvest: i32,
    pub harvest_level: Option<i32>,
    pub full_grown: i32,
    pub grow_back: Option<i32>,
    pub min_yield: u8,
    pub max_yield: u8,
    pub yield_limit: [u8; 2],
    pub seed_ratio: f32,
    pub extra_produce: Option<String>,
    pub immune: [bool; 4],
    pub companion: [bool; 4],
    pub water: i32,
    pub water_max: Option<i32>,
    pub sprites: Vec<String>,
    pub unhealthy_sprites: Vec<String>,
    pub dying_sprites: Vec<String>,
    pub dead_sprites: Vec<String>,
    pub trampled_sprites: Vec<String>,
    pub growing_months: Vec<i32>,
    pub best_months: Vec<i32>,
    pub risk_months: Vec<i32>,
    pub bad_months: Vec<i32>,
    pub bad_month_hardy_level: Option<i32>,
    pub houseplant: bool,
    pub later_water: Option<i32>,
    pub later_water_max: Option<i32>,
    pub cold_hardy: bool,
    pub scythe_harvest: bool,
    pub flower: bool,
    pub low_harvest: bool,
}

fn blocks(text: &str, table: &str) -> Vec<(String, String)> {
    let clean: String = text
        .lines()
        .map(|line| line.split_once("--").map_or(line, |(code, _)| code))
        .collect::<Vec<_>>()
        .join("\n");
    let mut parsed = Vec::new();
    let mut rest = clean.as_str();
    let prefix = format!("farming_vegetableconf.{table}");
    while let Some((_, tail)) = rest.split_once(&prefix) {
        let Some((selector, tail)) = tail.split_once('=') else {
            break;
        };
        let key = selector
            .trim()
            .trim_matches(['.', '[', ']', '"', '\''])
            .trim();
        let Some((space, tail)) = tail.split_once('{') else {
            break;
        };
        if space.trim().is_empty() {
            let mut depth = 1;
            if let Some(end) = tail.char_indices().find_map(|(index, c)| {
                if c == '{' {
                    depth += 1;
                }
                if c == '}' {
                    depth -= 1;
                }
                (depth == 0).then_some(index)
            }) {
                parsed.push((key.to_owned(), tail[..end].to_owned()));
                rest = &tail[end + 1..];
                continue;
            }
        }
        rest = tail;
    }
    parsed
}

fn string(value: &str) -> String {
    value.trim().trim_matches(['"', '\'']).to_owned()
}

pub fn load(media: &Path) -> HashMap<String, Crop> {
    let directory = media.join("lua/server/Farming");
    let mut crops: HashMap<String, Crop> = HashMap::new();
    for group in ["vegetables", "herbs"] {
        let path = directory.join(format!("farming_vegetableconf_{group}.lua"));
        let Ok(text) = fs::read_to_string(path) else {
            continue;
        };
        for (name, body) in blocks(&text, "props") {
            let fields: HashMap<_, _> = body
                .lines()
                .filter_map(|line| {
                    let (key, value) = line.trim().split_once('=')?;
                    Some((key.trim(), value.trim().trim_end_matches(',')))
                })
                .collect();
            let field = |key: &str| fields.get(key).copied().unwrap_or("");
            let strings = |key| {
                field(key)
                    .trim_matches(['{', '}'])
                    .split(',')
                    .map(string)
                    .filter(|value| !value.is_empty())
                    .collect::<Vec<_>>()
            };
            let produce = string(field("vegetableName"));
            let seed_yield = string(field("seedName"));
            if produce.is_empty() || seed_yield.is_empty() {
                continue;
            }
            let mut seed_items = strings("seedTypes");
            if seed_items.is_empty() {
                seed_items.push(seed_yield.clone());
            }
            let harvest_level = field("harvestLevel").parse::<i32>().ok();
            let harvest = harvest_level.unwrap_or(5).clamp(1, 8);
            let months = |name| {
                strings(name)
                    .iter()
                    .filter_map(|m| m.parse().ok())
                    .collect()
            };
            crops.insert(
                name,
                Crop {
                    season_recipe: Some(string(field("seasonRecipe"))).filter(|s| !s.is_empty()),
                    seed_items,
                    produce,
                    seed_yield,
                    rot_hours: field("rotTime").parse().ok(),
                    grow_hours: field("timeToGrow")
                        .parse()
                        .unwrap_or(200.0_f64)
                        .clamp(1.0, 1_200.0),
                    harvest,
                    harvest_level,
                    full_grown: field("fullGrown")
                        .parse()
                        .unwrap_or(harvest + 1)
                        .clamp(harvest, 12),
                    grow_back: field("growBack")
                        .parse::<i32>()
                        .ok()
                        .filter(|stage| (0..harvest).contains(stage)),
                    min_yield: field("minVeg").parse().unwrap_or(2_u8).clamp(1, 12),
                    max_yield: field("maxVeg").parse().unwrap_or(4_u8).clamp(1, 12),
                    yield_limit: [
                        field("minVegAutorized").parse().unwrap_or(6),
                        field("maxVegAutorized").parse().unwrap_or(8),
                    ],
                    seed_ratio: field("seedPerVeg")
                        .parse::<f32>()
                        .ok()
                        .filter(|r| (0.0..=8.0).contains(r))
                        .unwrap_or(0.5),
                    extra_produce: (!field("produceExtra").is_empty())
                        .then(|| string(field("produceExtra"))),
                    companion: ["mildew", "aphids", "flies", "slugs"].map(|pest| {
                        pest != "mildew" && field(&format!("{pest}Bane")) == "true"
                    }),
                    immune: ["mildew", "aphids", "flies", "slugs"].map(|pest| {
                        field(&format!("{pest}Bane")) == "true"
                            || field(&format!("{pest}Proof")) == "true"
                    }),
                    water: field("waterNeeded").parse().unwrap_or(70_i32).clamp(0, 100),
                    water_max: field("waterNeededMax").parse().ok(),
                    growing_months: months("sowMonth"),
                    best_months: months("bestMonth"),
                    risk_months: months("riskMonth"),
                    bad_months: months("badMonth"),
                    bad_month_hardy_level: field("badMonthHardyLevel").parse().ok(),
                    houseplant: field("isHouseplant") == "true",
                    later_water: field("waterLvl").parse().ok(),
                    later_water_max: field("waterLvlMax").parse().ok(),
                    cold_hardy: field("coldHardy") == "true",
                    scythe_harvest: field("scytheHarvest") == "true",
                    flower: field("isFlower") == "true",
                    low_harvest: matches!(string(field("harvestPosition")).as_str(), "" | "Low"),
                    ..Crop::default()
                },
            );
        }
        let path = directory.join(format!("farming_vegetableconf_{group}_sprites.lua"));
        let Ok(text) = fs::read_to_string(path) else {
            continue;
        };
        for table in [
            "sprite",
            "trampledSprite",
            "dyingSprite",
            "unhealthySprite",
            "deadSprite",
        ] {
            for (name, body) in blocks(&text, table) {
                if let Some(crop) = crops.get_mut(&name) {
                    let sprites = body
                        .split(',')
                        .map(string)
                        .filter(|value| value.starts_with("vegetation"))
                        .collect();
                    match table {
                        "sprite" => crop.sprites = sprites,
                        "dyingSprite" => crop.dying_sprites = sprites,
                        "unhealthySprite" => crop.unhealthy_sprites = sprites,
                        "deadSprite" => crop.dead_sprites = sprites,
                        _ => crop.trampled_sprites = sprites,
                    }
                }
            }
        }
    }
    crops.retain(|_, crop| !crop.sprites.is_empty());
    crops
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn repository_assets_load_vegetables_and_herbs_with_stage_sprites() {
        let media = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
        let crops = load(&media);
        let broccoli = &crops["Broccoli"];
        assert_eq!(broccoli.grow_hours, 292.0);
        assert_eq!(broccoli.rot_hours, Some(248.));
        assert_eq!(broccoli.seed_items, ["Base.BroccoliSeed"]);
        assert_eq!(broccoli.sprites.len(), 8);
        let carrots = &crops["Carrots"];
        assert_eq!(carrots.harvest_level, Some(5));
        assert_eq!(carrots.later_water, Some(30));
        assert_eq!(carrots.risk_months, [7]);
        assert_eq!(carrots.best_months, [2, 6]);
        assert_eq!(carrots.dying_sprites[0], "vegetation_farming_dying_01_32");
        assert_eq!(
            carrots.unhealthy_sprites[0],
            "vegetation_farming_unhealthy_01_32"
        );
        assert_eq!(carrots.dead_sprites[0], "vegetation_farming_dead_01_32");
        assert_eq!(crops["Basil"].seed_items, ["Base.BasilSeed", "Base.Basil"]);
        assert_eq!(crops["Basil"].sprites[0], "vegetation_farming_02_0");
        assert_eq!(crops["Barley"].seed_items, ["Base.BarleySeed"]);
        assert!(crops.len() > 10);
    }
}
