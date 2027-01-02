// Stock 42.23.0 Magazine registry keys and subject membership.
const REGISTRY: &[(&str, &[&str])] = &[
    ("IGUI_MagazineTitle_AirandSpaceNews", &["base:military"]),
    ("IGUI_MagazineTitle_AltF4", &["base:tech"]),
    ("IGUI_MagazineTitle_AmericanCyclist", &["base:sports"]),
    (
        "IGUI_MagazineTitle_AmericanHobbies",
        &["base:popular", "base:hobby"],
    ),
    ("IGUI_MagazineTitle_AmericanPoet", &[]),
    (
        "IGUI_MagazineTitle_Andborg",
        &["base:science", "base:tech", "base:hobby"],
    ),
    ("IGUI_MagazineTitle_ArtAmerica", &["base:art"]),
    ("IGUI_MagazineTitle_AuNaturel", &["base:outdoors"]),
    ("IGUI_MagazineTitle_AutomobilesMonthly", &["base:cars"]),
    ("IGUI_MagazineTitle_Backroad", &["base:outdoors"]),
    ("IGUI_MagazineTitle_Bassline", &["base:music"]),
    ("IGUI_MagazineTitle_Beauty", &["base:fashion"]),
    ("IGUI_MagazineTitle_Belief", &[]),
    ("IGUI_MagazineTitle_BigBiceps", &["base:health"]),
    ("IGUI_MagazineTitle_BlockoMagazine", &["base:childs"]),
    ("IGUI_MagazineTitle_BluesnJazz", &["base:music"]),
    ("IGUI_MagazineTitle_Boink", &["base:humor"]),
    ("IGUI_MagazineTitle_Brash", &["base:fashion"]),
    ("IGUI_MagazineTitle_Brief", &[]),
    ("IGUI_MagazineTitle_CabinFever", &["base:outdoors"]),
    ("IGUI_MagazineTitle_CardGames", &["base:hobby"]),
    ("IGUI_MagazineTitle_Charm", &["base:fashion"]),
    ("IGUI_MagazineTitle_Checkmate", &["base:hobby"]),
    ("IGUI_MagazineTitle_ChristiansTogether", &[]),
    ("IGUI_MagazineTitle_CigarsCaviar", &["base:rich"]),
    ("IGUI_MagazineTitle_ClassicBattles", &["base:military"]),
    ("IGUI_MagazineTitle_CodeWorld", &["base:tech"]),
    ("IGUI_MagazineTitle_Collecting", &["base:hobby"]),
    ("IGUI_MagazineTitle_CompressedBooks", &["base:popular"]),
    ("IGUI_MagazineTitle_CongressWatcher", &[]),
    ("IGUI_MagazineTitle_CustodialOperator", &["base:police"]),
    ("IGUI_MagazineTitle_DarkTales", &["base:horror"]),
    (
        "IGUI_MagazineTitle_DigitalAdventurePower",
        &["base:tech", "base:teens", "base:hobby"],
    ),
    ("IGUI_MagazineTitle_DragKings", &["base:cars"]),
    ("IGUI_MagazineTitle_Economy", &["base:business"]),
    ("IGUI_MagazineTitle_Electron", &["base:science"]),
    (
        "IGUI_MagazineTitle_Elegant",
        &["base:popular", "base:fashion"],
    ),
    ("IGUI_MagazineTitle_ElegantGirl", &["base:teens"]),
    ("IGUI_MagazineTitle_EverydayMotorist", &["base:cars"]),
    ("IGUI_MagazineTitle_ExecutiveLounge", &["base:rich"]),
    ("IGUI_MagazineTitle_Extinguish", &[]),
    ("IGUI_MagazineTitle_FamilyCaring", &[]),
    ("IGUI_MagazineTitle_Figary", &["base:popular", "base:humor"]),
    ("IGUI_MagazineTitle_Fine", &[]),
    ("IGUI_MagazineTitle_FineWine", &["base:rich"]),
    ("IGUI_MagazineTitle_FireSafetyNews", &["base:police"]),
    ("IGUI_MagazineTitle_FlyingSaucerJournal", &["base:horror"]),
    ("IGUI_MagazineTitle_FootballFrenzy", &["base:sports"]),
    ("IGUI_MagazineTitle_Forces", &[]),
    (
        "IGUI_MagazineTitle_Fore",
        &["base:golf", "base:rich", "base:sports"],
    ),
    ("IGUI_MagazineTitle_ForeverLiving", &["base:health"]),
    ("IGUI_MagazineTitle_FowlIntentions", &["base:outdoors"]),
    (
        "IGUI_MagazineTitle_Freewheelin",
        &["base:teens", "base:sports"],
    ),
    (
        "IGUI_MagazineTitle_FuturePaleontology",
        &["base:childs", "base:science"],
    ),
    (
        "IGUI_MagazineTitle_GameZ",
        &[
            "base:childs",
            "base:tech",
            "base:teens",
            "base:hobby",
            "base:gaming",
        ],
    ),
    ("IGUI_MagazineTitle_GhostlyHauntings", &["base:horror"]),
    (
        "IGUI_MagazineTitle_Greens",
        &["base:golf", "base:rich", "base:sports"],
    ),
    (
        "IGUI_MagazineTitle_GruesomeCrimeScenes",
        &["base:horror", "base:crime"],
    ),
    ("IGUI_MagazineTitle_HeySir", &[]),
    ("IGUI_MagazineTitle_HighFlyer", &["base:rich"]),
    ("IGUI_MagazineTitle_HikingFootwear", &["base:outdoors"]),
    ("IGUI_MagazineTitle_HollywoodNews", &["base:cinema"]),
    ("IGUI_MagazineTitle_HomeRun", &["base:sports"]),
    ("IGUI_MagazineTitle_HospitalTechnology", &[]),
    ("IGUI_MagazineTitle_HouseholdFinances", &[]),
    ("IGUI_MagazineTitle_ImproveYourHouse", &["base:popular"]),
    ("IGUI_MagazineTitle_InFocus", &["base:art"]),
    (
        "IGUI_MagazineTitle_IncredibleHeroes",
        &["base:childs", "base:military"],
    ),
    ("IGUI_MagazineTitle_Inquire", &["base:popular"]),
    ("IGUI_MagazineTitle_JokesJokes", &["base:humor"]),
    ("IGUI_MagazineTitle_Jump", &["base:teens"]),
    ("IGUI_MagazineTitle_KentuckyDriver", &["base:cars"]),
    ("IGUI_MagazineTitle_KentuckyHorseRacing", &["base:sports"]),
    ("IGUI_MagazineTitle_KentuckyLiberal", &[]),
    ("IGUI_MagazineTitle_KentuckyObserver", &["base:popular"]),
    (
        "IGUI_MagazineTitle_KimsTanksandArmorMonthly",
        &["base:military"],
    ),
    ("IGUI_MagazineTitle_KirrusComputing", &["base:tech"]),
    ("IGUI_MagazineTitle_KoolKids", &["base:childs"]),
    (
        "IGUI_MagazineTitle_Labyrinths",
        &["base:hobby", "base:gaming"],
    ),
    (
        "IGUI_MagazineTitle_LatestForensics",
        &["base:police", "base:crime"],
    ),
    ("IGUI_MagazineTitle_Lifestyle", &["base:popular"]),
    (
        "IGUI_MagazineTitle_LouisvilleBusinessReview",
        &["base:business"],
    ),
    ("IGUI_MagazineTitle_LouisvilleLaughter", &["base:humor"]),
    ("IGUI_MagazineTitle_MajesticBigGame", &["base:outdoors"]),
    (
        "IGUI_MagazineTitle_MalpracticeInsuranceMonthly",
        &["base:rich"],
    ),
    (
        "IGUI_MagazineTitle_MansHealth",
        &["base:popular", "base:health"],
    ),
    ("IGUI_MagazineTitle_MarketsMonthly", &["base:business"]),
    ("IGUI_MagazineTitle_Me", &[]),
    ("IGUI_MagazineTitle_Merc", &["base:military"]),
    ("IGUI_MagazineTitle_ModernDance", &["base:art"]),
    ("IGUI_MagazineTitle_ModernTrains", &[]),
    (
        "IGUI_MagazineTitle_MonstrousTrucks",
        &["base:cars", "base:teens"],
    ),
    (
        "IGUI_MagazineTitle_MossyRock",
        &["base:popular", "base:music"],
    ),
    ("IGUI_MagazineTitle_MotorcycleEnthusiast", &["base:cars"]),
    ("IGUI_MagazineTitle_MoviesWeekly", &["base:cinema"]),
    ("IGUI_MagazineTitle_NationalCelebs", &["base:popular"]),
    ("IGUI_MagazineTitle_NatureFacts", &["base:childs"]),
    ("IGUI_MagazineTitle_Newsday", &["base:popular"]),
    (
        "IGUI_MagazineTitle_Newton",
        &["base:popular", "base:science"],
    ),
    ("IGUI_MagazineTitle_Numisatics", &[]),
    ("IGUI_MagazineTitle_OldWestLife", &[]),
    ("IGUI_MagazineTitle_OpenMind", &["base:science"]),
    (
        "IGUI_MagazineTitle_OSCCInsider",
        &["base:cars", "base:sports"],
    ),
    (
        "IGUI_MagazineTitle_PaleGnome",
        &["base:hobby", "base:gaming"],
    ),
    ("IGUI_MagazineTitle_Parentage", &[]),
    ("IGUI_MagazineTitle_Paws", &["base:childs"]),
    ("IGUI_MagazineTitle_PhilatelyLately", &[]),
    ("IGUI_MagazineTitle_Photospread", &["base:art"]),
    (
        "IGUI_MagazineTitle_Piledriver",
        &["base:teens", "base:sports"],
    ),
    (
        "IGUI_MagazineTitle_PoliceFiles",
        &["base:police", "base:crime"],
    ),
    ("IGUI_MagazineTitle_Proletariat", &[]),
    ("IGUI_MagazineTitle_ReadingsMonthly", &["base:popular"]),
    (
        "IGUI_MagazineTitle_RealEstateInvestment",
        &["base:rich", "base:business"],
    ),
    ("IGUI_MagazineTitle_ReelinginandGear", &["base:outdoors"]),
    ("IGUI_MagazineTitle_Revelations", &[]),
    ("IGUI_MagazineTitle_RockOut", &["base:music", "base:teens"]),
    ("IGUI_MagazineTitle_RunningLife", &["base:health"]),
    ("IGUI_MagazineTitle_RunningnGunning", &["base:firearm"]),
    ("IGUI_MagazineTitle_Scoped", &["base:firearm"]),
    ("IGUI_MagazineTitle_ScreenShriek", &["base:horror"]),
    ("IGUI_MagazineTitle_SecondAmendment", &["base:firearm"]),
    ("IGUI_MagazineTitle_ShortsIllustrated", &["base:fashion"]),
    ("IGUI_MagazineTitle_SilverScreen", &["base:cinema"]),
    ("IGUI_MagazineTitle_Sixteen", &["base:teens"]),
    ("IGUI_MagazineTitle_Skeptical", &["base:science"]),
    ("IGUI_MagazineTitle_SongandDance", &["base:music"]),
    ("IGUI_MagazineTitle_Sorbes", &["base:business"]),
    ("IGUI_MagazineTitle_SouthernLiteraryReview", &[]),
    ("IGUI_MagazineTitle_SportsStats", &["base:sports"]),
    ("IGUI_MagazineTitle_Sprinter", &["base:health"]),
    ("IGUI_MagazineTitle_StPatricksJournal", &[]),
    ("IGUI_MagazineTitle_StandYourGround", &["base:firearm"]),
    ("IGUI_MagazineTitle_StockTrends", &["base:business"]),
    ("IGUI_MagazineTitle_Style", &["base:fashion"]),
    ("IGUI_MagazineTitle_StyleLife", &[]),
    ("IGUI_MagazineTitle_SuspectsandWitnesses", &["base:police"]),
    (
        "IGUI_MagazineTitle_TPower",
        &["base:golf", "base:rich", "base:sports"],
    ),
    ("IGUI_MagazineTitle_TakeaLife", &["base:crime"]),
    ("IGUI_MagazineTitle_Telltale", &["base:popular"]),
    (
        "IGUI_MagazineTitle_TheBiclops",
        &["base:hobby", "base:gaming"],
    ),
    ("IGUI_MagazineTitle_TheBigApple", &[]),
    ("IGUI_MagazineTitle_TheForeignReview", &[]),
    ("IGUI_MagazineTitle_TheNationalist", &[]),
    ("IGUI_MagazineTitle_TheWallStreetPost", &["base:business"]),
    ("IGUI_MagazineTitle_TheWorldWars", &["base:military"]),
    (
        "IGUI_MagazineTitle_Thresher",
        &["base:teens", "base:sports"],
    ),
    ("IGUI_MagazineTitle_TodaysBuilder", &[]),
    ("IGUI_MagazineTitle_Trailbeaters", &["base:outdoors"]),
    ("IGUI_MagazineTitle_TruckingHeaven", &["base:cars"]),
    ("IGUI_MagazineTitle_TrueCrimeStories", &["base:crime"]),
    (
        "IGUI_MagazineTitle_TrueSerialKillings",
        &["base:horror", "base:crime"],
    ),
    ("IGUI_MagazineTitle_TTRPG", &["base:hobby", "base:gaming"]),
    ("IGUI_MagazineTitle_TwitchingWeekly", &["base:hobby"]),
    (
        "IGUI_MagazineTitle_UnpopularElectronics",
        &["base:tech", "base:hobby"],
    ),
    ("IGUI_MagazineTitle_UnsoldStories", &[]),
    ("IGUI_MagazineTitle_UpperCrust", &["base:rich"]),
    ("IGUI_MagazineTitle_UptoEleven", &["base:music"]),
    ("IGUI_MagazineTitle_Veteran", &["base:military"]),
    ("IGUI_MagazineTitle_VHSEnthusiast", &["base:cinema"]),
    ("IGUI_MagazineTitle_VitimaniaRx", &["base:health"]),
    (
        "IGUI_MagazineTitle_WatercraftandBikes",
        &["base:cars", "base:outdoors"],
    ),
    ("IGUI_MagazineTitle_WorldGeograph", &["base:popular"]),
    ("IGUI_MagazineTitle_WorldMusic", &["base:music"]),
    (
        "IGUI_MagazineTitle_WorldTrade",
        &["base:popular", "base:business"],
    ),
    (
        "IGUI_MagazineTitle_WWCInsider",
        &["base:teens", "base:sports"],
    ),
    ("IGUI_MagazineTitle_Y", &["base:popular"]),
    ("IGUI_MagazineTitle_YourInvestmentGuide", &["base:business"]),
];

use super::{ItemCatalog, ItemInfo, ItemRecord, Rng};

impl ItemCatalog {
    pub(super) fn magazine_title(
        &self,
        mut item: ItemRecord,
        info: &ItemInfo,
        callback: &str,
        rng: &mut Rng,
    ) -> Option<ItemRecord> {
        let mut data = item.mod_data().unwrap_or_default();
        if callback == "ItemCodeOnCreate.onCreateRecipeMagazine" {
            data.insert_str("literatureTitle", &info.full_type);
            return item.with_mod_data(&data);
        }
        let labels = &self.content.magazine_labels;
        let (key, label, min) = if callback == "ItemCodeOnCreate.onCreateTVMagazine" {
            (
                "TVMagazine",
                self.display_name(&info.full_type)
                    .unwrap_or(&info.full_type),
                1953,
            )
        } else {
            // Magazine.getMagazineBySubject concatenates the per-subject lists.
            let subjects = &info.script.magazine_subjects;
            let key = if subjects.is_empty() {
                REGISTRY[rng.below(REGISTRY.len() as u32) as usize].0
            } else {
                let pool: Vec<_> = subjects
                    .iter()
                    .flat_map(|s| {
                        REGISTRY
                            .iter()
                            .filter(move |(_, members)| members.contains(&s.as_str()))
                            .map(|(key, _)| *key)
                    })
                    .collect();
                if pool.is_empty() {
                    return Some(item);
                }
                pool[rng.below(pool.len() as u32) as usize]
            };
            (key, labels.get(key).map_or(key, String::as_str), 1970)
        };
        let mut month = 1 + rng.below(7);
        let mut year = 1993 + u32::from(self.magazine_start_year.saturating_sub(1));
        if !info.script.tags.iter().any(|t| t == "base:new") {
            year = min + rng.below(year - min);
            if year != 1993 {
                month = 1 + rng.below(12);
            }
        }
        data.insert_str("literatureTitle", &format!("{key}_{month}_{year}"));
        if let (Some(fmt), Some(month)) = (
            labels.get("IGUI_MagazineName"),
            labels.get(&format!("Sandbox_StartMonth_option{month}")),
        ) {
            let name = fmt
                .replace("%1", label)
                .replace("%2", month)
                .replace("%3", &year.to_string());
            item = item.with_display_name(&name)?;
        }
        item.with_mod_data(&data)
    }
}

#[test]
fn installed_magazine_callbacks_have_stable_read_keys() {
    let media = crate::find_media_dir().unwrap();
    let scripts = crate::scripts::scan(&media.join("scripts")).unwrap();
    let catalog = ItemCatalog::from_scripts(&scripts);
    let mut checked = 0;
    for (name, script) in scripts.items.iter().zip(&scripts.item_scripts) {
        if script.magazine_callback.is_none() {
            continue;
        }
        let full = format!("{}.{}", name.module, name.name);
        let id = catalog.lookup(&full).unwrap();
        let item = catalog.build(id, 123, 42).unwrap();
        let data = item.mod_data().unwrap_or_else(|| panic!("{full}"));
        let key = data.get_str("literatureTitle").unwrap();
        if script
            .magazine_callback
            .as_ref()
            .unwrap()
            .ends_with("RecipeMagazine")
        {
            assert_eq!(key, full);
        } else {
            let (prefix, year) = key.rsplit_once('_').unwrap();
            let (_, month) = prefix.rsplit_once('_').unwrap();
            assert!((1..=12).contains(&month.parse::<i32>().unwrap()));
            assert!((1953..=1993).contains(&year.parse::<i32>().unwrap()));
        }
        assert_eq!(item, catalog.build(id, 123, 42).unwrap());
        checked += 1;
    }
    assert!(checked >= 137, "{checked}");
}
