//! Builds the world dictionary from the scanned scripts.
//!
//! New worlds assign IDs in catalog order: items first (`0..n`), then entities
//! (`n..n+m`), sharing the one `nextInfoId` counter, as in the reference
//! capture. The official server hands them out in hash order; the order is not
//! observable on the wire, only that the same name always has the same id.
//!
//! This is a **subset** of the official dictionary: see [`build`].

use nec_proto::world_dictionary::{DictionaryInfo, RegisterEntry, ScriptRegister, WorldDictionary};

use crate::scripts::{ScriptCatalog, ScriptName};

mod saved;
pub(crate) use saved::bind;

/// The mod id the capture lists for the base game.
const VANILLA_MOD_ID: &str = "pz-vanilla";

/// Stock Build 42.22.2 SpriteConfig registration for the authored coffee machine.
pub const COFFEE_MACHINE_SPRITE: (&str, i16, i64) =
    ("Base.Coffee_Machine", 138, 7_503_460_394_020_394_059);

/// Build 42.23.0 dedicated WorldDictionaryReadable.lua.
pub const PILLAR_SPRITE: (&str, i16, i64) =
    ("Base.WoodLampPillar", 180, -8_172_687_297_311_493_433);

/// Keep stock wire IDs and versions stable for serialized fixture components.
pub const SPRITE_CONFIGS: &[(&str, i16, i64)] = &[
    COFFEE_MACHINE_SPRITE,
    PILLAR_SPRITE,
    // 42.23.0 dedicated WorldDictionaryReadable.lua, low fences.
    ("Base.StickFence", 75, 6_547_941_947_969_907_583),
    ("Base.DoubleFenceGate", 36, 7_195_693_685_552_588_762),
    ("Base.DoubleWireGate", 152, 4_887_037_722_169_978_413),
    ("Base.DoubleDoor", 154, 1_824_208_659_237_208_111),
    ("Base.LogGate", 42, -5_313_120_393_490_533_787),
    ("Base.WoodFenceGate", 47, 3_197_093_372_700_690_692),
    ("Base.StoneDoorFrame", 45, -6_264_064_821_679_924_264),
    ("Base.StoneWall", 46, -7_572_820_637_564_848_463),
    ("Base.BrickWindowFrameLvl1", 82, 818_975_104_835_263_900),
    ("Base.BrickWindowFrameLvl2", 83, 7_947_302_523_500_189_317),
    ("Base.StoneWindowFrame", 104, -8_805_657_059_431_547_040),
    ("Base.BrickWallLvl1", 109, -7_884_950_044_681_697_249),
    ("Base.BrickWallLvl2", 111, 3_724_082_350_505_472_117),
    ("Base.BrickDoorFrameLvl1", 125, -4_798_230_698_906_254_703),
    ("Base.BrickDoorFrameLvl2", 126, 6_749_648_424_916_480_084),
    ("Base.BrickFenceLvl2", 182, 484_505_591_955_768_672),
    ("Base.MetalDoorLvl1", 80, 1_646_091_086_135_283_674),
    ("Base.MetalDoorLvl2", 89, -744_741_114_328_988_412),
    ("Base.MetalWallLvl1", 90, 355_241_816_184_719_904),
    ("Base.MetalWallLvl2", 94, -8_558_410_102_028_593_588),
    ("Base.MetalWallFrame", 124, -7_154_277_722_883_704_241),
    ("Base.MetalDoorFrameLvl1", 127, -1_879_518_518_686_663_471),
    ("Base.MetalDoorFrameLvl2", 129, -5_671_590_220_738_030_992),
    ("Base.MetalWindowFrameLvl1", 174, 1_833_380_610_740_683_658),
    ("Base.MetalWindowFrameLvl2", 176, 7_728_335_902_418_851_523),
    ("Base.SandFloor", 13, -6_743_024_515_536_090_638),
    ("Base.SandbagWall", 151, -3_248_999_880_986_169_743),
    ("Base.LeanTo_Shelter", 3, -3_290_403_729_591_950_893),
    ("Base.Tarp_Shelter", 34, -6_066_627_766_952_040_140),
    ("Base.Leather_Shelter", 113, 7_663_212_583_352_956_141),
    ("Base.Log_Stool", 141, 6_656_656_519_201_440_215),
    ("Base.Other_Log_Stool", 119, -6_408_174_791_707_580_423),
    ("Base.Log_Bench", 95, -1_568_437_335_871_010_457),
    ("Base.Log_Table", 160, -3_033_379_367_149_237_360),
    ("Base.Rugged_Stool", 98, -8_475_164_355_285_055_555),
    ("Base.Rugged_Table", 177, -7_173_704_736_892_562_418),
    ("Base.Wood_Chair_Lvl1", 107, 5_911_684_239_311_325_904),
    ("Base.Wood_Chair_Lvl2", 103, -4_455_442_374_627_829_603),
    ("Base.Wood_Chair_Lvl3", 2, -3_260_471_817_203_912_275),
    ("Base.Wood_TableLvl1", 106, 3_918_984_147_055_346_212),
    ("Base.Wood_TableLvl2", 102, -5_743_371_605_927_847_286),
    ("Base.Wood_TableLvl3", 108, -8_758_635_727_028_750_877),
    ("Base.Wood_TableSmall_Lvl1", 206, -7_495_227_064_822_982_868),
    ("Base.Wood_TableSmall_Lvl2", 208, 7_539_461_072_551_160_152),
    ("Base.Wood_TableSmall_Lvl3", 209, -660_768_524_361_045_824),
    ("Base.Wood_Bookcase_Lvl1", 86, -6_467_632_210_584_666_680),
    ("Base.Wood_Bookcase_Lvl2", 87, -1_310_183_504_123_532_726),
    ("Base.Wood_BookcaseSmall_Lvl1", 6, -6_691_331_293_234_370_325),
    ("Base.Wood_BookcaseSmall_Lvl2", 5, 8_568_425_881_160_911_769),
    ("Base.Wood_TableDrawerLvl1", 136, 3_444_235_936_113_915_065),
    ("Base.Wood_TableDrawerLvl2", 135, 4_149_114_752_192_156_210),
    ("Base.Wood_TableDrawerLvl3", 133, -3_978_722_247_789_081_928),
    ("Base.Stick_Bookcase", 73, -1_076_033_727_316_833_521),
    ("Base.Stick_BookcaseSmall_Lvl1", 203, 7_959_927_401_467_952_457),
    ("Base.Wood_BarElement_Lvl1", 38, -147_038_104_349_221_982),
    ("Base.Wood_BarElement_Lvl2", 37, -6_377_375_853_240_477_982),
    ("Base.Wood_BarElement_Lvl3", 40, -2_858_521_746_504_765_711),
    ("Base.Wood_BarElementCorner_Lvl1", 60, -6_111_389_008_559_553_380),
    ("Base.Wood_BarElementCorner_Lvl2", 62, 275_187_385_485_574_753),
    ("Base.Wood_BarElementCorner_Lvl3", 61, -4_919_763_931_110_520_804),
    ("Base.Wood_Crate_Lvl1", 66, 5_416_392_649_134_208_271),
    ("Base.Wood_Crate_Lvl2", 65, -6_020_742_419_890_957_617),
    ("Base.Metal_Counter_Lvl1", 23, 5_896_564_694_230_925_266),
    ("Base.Metal_Counter_Lvl2", 14, 8_852_649_333_015_635_448),
    ("Base.Metal_CounterCorner_Lvl1", 123, -533_280_063_812_224_699),
    ("Base.Metal_CounterCorner_Lvl2", 120, -7_288_125_486_312_137_220),
    ("Base.Metal_LockerSmall_Lvl1", 54, 2_392_072_798_406_232_068),
    ("Base.Metal_LockerSmall_Lvl2", 53, -8_631_125_182_558_649_439),
    ("Base.Metal_LockerBig_Lvl1", 21, 3_060_749_517_930_329_158),
    ("Base.Metal_LockerBig_Lvl2", 20, -1_434_376_925_823_730_939),
    ("Base.Metal_Crate_Lvl1", 56, 766_263_188_750_211_890),
    ("Base.Metal_Crate_Lvl2", 57, -8_890_090_163_053_677_113),
    ("Base.LogWall", 157, 1_925_750_755_540_007_594),
    ("Base.Wood_Shelves_Lvl1", 207, 9_215_968_154_053_885_134),
    ("Base.Wood_Shelves_Lvl2", 202, -5_492_640_094_905_947_307),
    ("Base.Wood_ShelvesDouble_Lvl1", 31, 5_785_590_654_518_377_265),
    ("Base.Metal_Shelves_Lvl1", 96, -4_867_040_731_319_055_086),
    ("Base.Metal_Shelves_Lvl2", 100, -1_773_176_351_951_860_374),
    ("Base.Coffin", 139, 4_226_177_556_721_037_916),
    ("Base.Wood_Bed", 76, 8_418_233_507_149_961_722),
    ("Base.Stone_Cabinet", 51, 3_992_536_317_831_995_143),
    ("Base.WoodDoorFrameLvl1", 15, 5_759_663_258_860_261_414),
    ("Base.WoodDoorFrameLvl2", 17, -1_665_607_240_559_689_819),
    ("Base.WoodDoorFrameLvl3", 19, -3_483_398_833_530_122_912),
    ("Base.WoodenDoorLvl1", 197, 3_946_937_634_197_050_927),
    ("Base.WoodenDoorLvl2", 196, -7_675_939_645_463_155_924),
    ("Base.WoodenDoorLvl3", 199, -7_502_190_222_372_977_134),
    ("Base.BarrelOven", 43, -579_463_917_243_649_090),
    ("Base.Wooden_Windows", 142, -6_825_591_808_187_656_650),
    ("Base.WoodSign", 0, -911_660_624_584_391_723),
    ("Base.WoodPicket", 50, 5_045_303_228_851_215_084),
    ("Base.WoodStake", 183, 928_463_592_222_204_517),
    ("Base.WoodCross", 201, -7_851_970_589_772_564_980),
    ("Base.RuggedCross", 81, -5_879_648_809_178_513_398),
    ("Base.StoneCairn", 11, -808_032_462_772_467_114),
    ("Base.SkullPoleAntlers", 140, 3_962_457_846_070_409_251),
    ("Base.SkullPoleBull", 134, 3_784_867_585_108_969_798),
    ("Base.SkullPoleCow", 30, 8_302_361_408_484_480_088),
    ("Base.SkullPoleDeer", 84, 7_443_424_528_731_804_834),
    ("Base.SkullPoleDeerDoe", 16, 406_373_889_643_657_669),
    ("Base.SkullPolePig", 35, 2_021_360_534_009_676_987),
    ("Base.SkullPoleSheep", 149, 2_111_020_672_223_131_114),
    ("Base.Wood_Stairs", 28, 2_895_276_145_190_402_172),
    ("Base.Log_Stairs", 32, 9_021_018_124_749_820_406),
    ("Base.Metal_Stairs", 69, 8_772_347_245_789_756_074),
    ("Base.LogDoorFrameLvl1", 27, 1_289_275_513_436_513_351),
    ("Base.WoodenPole", 29, -8_738_070_051_931_895_644),
    ("Base.LogWindowFrameLvl1", 115, 5_066_911_931_000_031_820),
    ("Base.WoodFloorLvl1", 24, -3_401_196_240_313_492_417),
    ("Base.WoodFloorLvl2", 25, -1_529_386_167_102_808_213),
    ("Base.WoodFloorLvl3", 26, -2_337_292_303_563_746_130),
    ("Base.BrickFloorLvl1", 58, -3_280_579_021_287_341_168),
    ("Base.GravelFloor", 67, -478_131_543_187_575_208),
    ("Base.DirtFloor", 99, 2_120_205_149_407_799_476),
    ("Base.MetalFloorLvl1", 159, -5_490_915_016_989_571_301),
    ("Base.MetalSmallPoleFence", 4, -4_691_466_784_003_019_711),
    ("Base.MetalFenceLvl2", 70, 7_322_380_525_207_618_772),
    ("Base.MetalFenceLvl1", 71, 230_857_573_199_933_574),
    ("Base.MetalBigWireFence", 77, 2_021_699_694_322_607_090),
    ("Base.MetalBigMetalFence", 175, -2_528_715_596_981_525_997),
    ("Base.MetalSmallWireFence", 190, -5_123_262_822_185_324_948),
    ("Base.MetalPoleFenceGate", 92, 3_375_489_415_445_385_815),
    ("Base.MetalPoleFenceGateSmall", 112, 6_752_949_675_306_278_032),
    ("Base.MetalWireFenceGateSmall", 165, -8_990_414_952_731_443_483),
    ("Base.MetalWireFenceGate", 170, 2_748_863_444_031_435_147),
    ("Base.LogFence", 144, 3_440_780_968_219_405_397),
    ("Base.BarbedWireFence", 187, 9_171_156_892_234_914_189),
    ("Base.WoodFenceLvl1", 191, 5_250_539_328_468_075_681),
    ("Base.WoodFenceLvl2", 192, -5_090_157_028_702_138_198),
    ("Base.WoodFenceLvl3", 193, -2_538_956_495_221_336_395),
    // Generated RZSCharcoalBurner benches, 42.22.2 WorldDictionaryReadable.lua.
    ("Base.Charcoal_Burner_DarkGreenBarrel", 97, -1_318_205_384_261_787_805),
    ("Base.Charcoal_Burner_MetalDrum", 105, 1_066_385_010_596_881_265),
    ("Base.Charcoal_Burner_LightGreenBarrel", 161, -5_772_822_068_412_609_722),
    ("Base.Charcoal_Burner_OrangeBarrel", 195, 8_578_381_864_104_824_494),
    ("Base.Kiln_Large", 7, -7_593_967_278_043_806_314),
    ("Base.Pottery_Bench", 55, 9_181_405_500_386_469_959),
    ("Base.Pottery_Wheel", 59, -1_663_025_804_420_618_598),
    // Multi-square workstations, 42.23.0 dedicated WorldDictionaryReadable.lua.
    ("Base.HeckleComb", 121, -2_399_253_640_338_909_095),
    ("Base.RippleComb", 204, -5_035_826_607_110_397_123),
    ("Base.SimpleLoom", 68, 6_179_450_537_807_462_400),
    ("Base.Charcoal_Pit", 184, -6_220_985_352_309_437_827),
    ("Base.Dome_Kiln", 39, 6_980_964_096_758_578_084),
    ("Base.Forge_Primitive_Forge", 41, 6_818_613_662_149_258_402),
    ("Base.Forge", 44, 9_207_726_510_271_222_060),
    ("Base.Advanced_Forge", 189, -4_877_526_125_303_031_667),
    ("Base.Blast_Furnace", 146, 268_575_691_946_069_345),
    ("Base.Drying_Rack", 150, -1_123_713_896_786_974_564),
    ("Base.Simple_Drying_Rack", 198, 7_007_406_664_567_320_815),
    // Stock 42.22.2 WorldDictionary.bin, decoded.
    ("Base.Herb_Drying_Rack", 91, 7_158_740_967_817_709_024),
    ("Base.Simple_Herb_Drying_Rack", 186, 3_778_640_521_742_765_291),
    // Stock 42.22.2 dedicated-server WorldDictionaryReadable.lua.
    ("Base.Grindstone", 205, 320_445_182_728_361_863),
    // Stock 42.22.2 leather-prep WorldDictionary.bin, decoded against DictionaryScriptInfo.save.
    ("Base.DryingRackLarge", 9, -6_510_442_635_564_353_796),
    ("Base.DryingRackMedium", 74, -1_917_231_519_204_977_166),
    ("Base.DryingRackSmall", 194, 7_662_081_306_009_804_424),
];
pub const RACK_OVERLAYS: &[(&str, i16, i64)] = &[
    ("Base.Drying_Rack", 3, 4_705_895_216_764_091_590),
    ("Base.Simple_Drying_Rack", 0, 3_582_395_442_922_951_605),
    ("Base.Herb_Drying_Rack", 1, -3_202_253_515_560_764_351),
    ("Base.Simple_Herb_Drying_Rack", 6, -4_397_657_523_615_660_946),
    ("Base.DryingRackLarge", 5, -136_833_388_947_840_848),
    ("Base.DryingRackMedium", 2, -8_850_654_873_243_108_175),
    ("Base.DryingRackSmall", 4, 1_071_714_689_170_444_373),
];

/// Build the dictionary for `catalog`.
///
/// Items and entities come from the installed scripts. Fixture component
/// registrations carry wire versions verified by the stock world dictionary.
/// Omitted,
/// because they are not in any file under `media`:
///
/// - the 46 object names (tree and plant names the client registers in code),
///   so `objectIdToNameMap` is empty and `nextObjectNameId` is 0;
/// - the sprite-name map, which is empty in the capture too;
/// - `ContextMenuConfigs`, which the capture also sends empty although 14
///   entities define a `ContextMenuConfig` component.
pub fn build(catalog: &ScriptCatalog) -> WorldDictionary {
    let mut modules: Vec<String> = Vec::new();
    let mut infos = |names: &[ScriptName], first_id: usize| -> Vec<DictionaryInfo> {
        names
            .iter()
            .enumerate()
            .map(|(offset, script)| {
                let module = match modules.iter().position(|m| *m == script.module) {
                    Some(index) => index,
                    None => {
                        modules.push(script.module.clone());
                        modules.len() - 1
                    }
                };
                DictionaryInfo {
                    id: (first_id + offset) as i16,
                    module,
                    name: script.name.clone(),
                }
            })
            .collect()
    };
    let items = infos(&catalog.items, 0);
    let entities = infos(&catalog.entities, catalog.items.len());
    WorldDictionary {
        mod_ids: vec![VANILLA_MOD_ID.to_owned()],
        modules,
        next_info_id: (catalog.items.len() + catalog.entities.len()) as i16,
        items,
        entities,
        object_names: Vec::new(),
        next_object_name_id: 0,
        sprites: Vec::new(),
        next_sprite_name_id: 0,
        string_registers: vec!["Generic".to_owned()],
        script_registers: [
            (
                "SpriteConfigs",
                catalog.sprite_configs.as_slice(),
                SPRITE_CONFIGS,
            ),
            (
                "SpriteOverlayConfigs",
                catalog.sprite_overlay_configs.as_slice(),
                RACK_OVERLAYS,
            ),
            ("ContextMenuConfigs", &[][..], &[][..]),
        ]
        .iter()
        .map(|(name, available, records)| ScriptRegister {
            name: (*name).to_owned(),
            entries: records
                .iter()
                .filter(|&(full_type, _, _)| {
                    full_type.split_once('.').is_some_and(|(module, name)| {
                        available.iter().any(|value| value == name)
                            && catalog
                                .entities
                                .iter()
                                .any(|entity| entity.module == module && entity.name == name)
                    })
                })
                .map(|&(name, id, value)| RegisterEntry {
                    id,
                    value,
                    name: name.to_owned(),
                })
                .collect(),
        })
        .collect(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn installed_fixtures_publish_matching_component_versions() {
        let scripts = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets/scripts");
        let catalog = crate::scripts::scan(&scripts).unwrap();
        let dictionary = build(&catalog);
        for (register, expected) in dictionary
            .script_registers
            .iter()
            .zip([SPRITE_CONFIGS, RACK_OVERLAYS])
        {
            assert_eq!(register.entries.len(), expected.len());
            for (entry, &(name, id, version)) in register.entries.iter().zip(expected) {
                assert_eq!(
                    (entry.name.as_str(), entry.id, entry.value),
                    (name, id, version)
                );
            }
        }
    }

    fn name(module: &str, name: &str) -> ScriptName {
        ScriptName {
            module: module.to_owned(),
            name: name.to_owned(),
        }
    }

    #[test]
    fn items_then_entities_share_one_id_counter() {
        let catalog = ScriptCatalog {
            items: vec![name("Base", "Axe"), name("Base", "Hammer")],
            entities: vec![name("Base", "WoodSign")],
            sprite_configs: vec!["WoodSign".to_owned()],
            sprite_overlay_configs: Vec::new(),
            ..Default::default()
        };
        let dictionary = build(&catalog);
        assert_eq!(dictionary.items[1].id, 1);
        assert_eq!(dictionary.entities[0].id, 2);
        assert_eq!(dictionary.next_info_id, 3);
        assert_eq!(dictionary.modules, ["Base"]);
        assert_eq!(dictionary.script_registers.len(), 3);
        // Script registers have their own stock IDs. WoodSign is slot zero.
        let entries = &dictionary.script_registers[0].entries;
        assert_eq!(entries.len(), 1);
        assert_eq!((entries[0].name.as_str(), entries[0].id), ("Base.WoodSign", 0));
        assert!(dictionary.script_registers[1..].iter().all(|r| r.entries.is_empty()));
    }

    #[test]
    fn the_same_catalog_always_yields_the_same_bytes() {
        let catalog = ScriptCatalog {
            items: vec![name("Base", "Axe")],
            ..Default::default()
        };
        assert_eq!(
            build(&catalog).encode_for_client(),
            build(&catalog).encode_for_client()
        );
    }
}
