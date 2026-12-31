//! Stock 42.23.0 SandboxOptions, grouped by the domain of the serialized value.
//! The dedicated server has three extra DayLength choices. Strong enums start at 1.
use super::Game;

enum Domain {
    Flag,
    Whole(i32, i32),
    Decimal(f64, f64),
    List,
}

impl Domain {
    fn accepts(&self, value: &str) -> bool {
        match *self {
            Self::Flag => matches!(value, "true" | "false"),
            Self::Whole(lo, hi) => value.parse::<i32>().is_ok_and(|n| (lo..=hi).contains(&n)),
            Self::Decimal(lo, hi) => value.parse::<f64>().is_ok_and(|n| (lo..=hi).contains(&n)),
            Self::List => value.len() <= 4096,
        }
    }
}

fn domain(key: &str) -> Option<Domain> {
    use Domain::*;
    Some(match key {
        "Alarm"
        | "AlarmDecay"
        | "AnimalAgeModifier"
        | "AnimalEggHatch"
        | "AnimalMetaStatsModifier"
        | "AnimalMilkIncModifier"
        | "AnimalPathChance"
        | "AnimalPregnancyTime"
        | "AnimalStatsModifier"
        | "AnimalTrackChance"
        | "AnimalWoolIncModifier"
        | "AnnotatedMapChance"
        | "CarAlarm"
        | "ClimateCycle"
        | "FridgeFactor"
        | "InitialGas"
        | "LockedCar"
        | "LockedHouses"
        | "ZombieLore.Memory"
        | "ZombieLore.Reanimate"
        | "Zombies" => Whole(1, 6),
        "Distribution" => Whole(1, 2),
        "AllClothesUnlocked"
        | "AllowExteriorGenerator"
        | "AnimalMatingSeason"
        | "AnimalMetaPredator"
        | "AnimalSoundAttractZombies"
        | "AttackBlockMovements"
        | "BoneFracture"
        | "ConstructionPreventsLootRespawn"
        | "EasyClimbing"
        | "EnableSnowOnGround"
        | "EnableTaintedWaterText"
        | "EnableVehicles"
        | "FireSpread"
        | "FirearmHeadGearEffect"
        | "FuelStationGasInfinite"
        | "ItemRemovalListBlacklistToggle"
        | "KillInsideCrops"
        | "Map.AllowMiniMap"
        | "Map.AllowWorldMap"
        | "Map.MapAllKnown"
        | "Map.MapNeedsLight"
        | "MultiHitZombies"
        | "MultiplierConfig.GlobalToggle"
        | "NoBlackClothes"
        | "Nutrition"
        | "PlaceDirtAboveground"
        | "PlantGrowingSeasons"
        | "PlayerDamageFromCrash"
        | "RemoveStoryLoot"
        | "RemoveZombieLoot"
        | "SeeNotLearntRecipe"
        | "SirenEffectsZombies"
        | "StarterKit"
        | "TrafficJam"
        | "VehicleEasyUse"
        | "ZombieHealthImpact"
        | "ZombieLore.SpottedLogic"
        | "ZombieLore.ThumpNoChasing"
        | "ZombieLore.ThumpOnConstruction"
        | "ZombieLore.TriggerHouseAlarm"
        | "ZombieLore.ZombiesCrawlersDragDown"
        | "ZombieLore.ZombiesDragDown"
        | "ZombieLore.ZombiesFenceLunge"
        | "ZombieMigrate"
        | "ZombieVoronoiNoise" => Flag,
        "ClothingDegradation"
        | "Helicopter"
        | "MaxFogIntensity"
        | "NegativeTraitsPenalty"
        | "NightDarkness"
        | "RecentlySurvivorVehicles"
        | "ZombieLore.Cognition"
        | "ZombieLore.PlayerSpawnZombieRemoval"
        | "ZombieLore.Speed"
        | "ZombieLore.Strength"
        | "ZombieLore.Toughness"
        | "ZombieLore.Transmission"
        | "ZombieRespawn" => Whole(1, 4),
        "DayLength" => Whole(1, 30),
        "GeneratorTileRange" | "StartYear" => Whole(1, 100),
        "StartMonth" => Whole(1, 12),
        "StartDay" => Whole(1, 31),
        "ElecShut" | "StartTime" | "WaterShut" => Whole(1, 9),
        "ChanceHasGas"
        | "DayNightCycle"
        | "EnablePoisoning"
        | "FirearmUseDamageChance"
        | "FogCycle"
        | "InjurySeverity"
        | "MaggotSpawn"
        | "MaxRainFxIntensity"
        | "MetaEvent"
        | "MetaKnowledge"
        | "RearVulnerability"
        | "SleepingEvent"
        | "ZombieLore.ActiveOnly"
        | "ZombieLore.DisableFakeDead" => Whole(1, 3),
        "AlarmDecayModifier"
        | "DaysForRottenFoodRemoval"
        | "ElecShutModifier"
        | "WaterShutModifier" => Whole(-1, i32::MAX),
        "AmmoLootNew"
        | "CannedFoodLootNew"
        | "ClothingLootNew"
        | "ContainerLootNew"
        | "CookwareLootNew"
        | "FarmingLootNew"
        | "FoodLootNew"
        | "KeyLootNew"
        | "LiteratureLootNew"
        | "MaterialLootNew"
        | "MechanicsLootNew"
        | "MediaLootNew"
        | "MedicalLootNew"
        | "MementoLootNew"
        | "OtherLootNew"
        | "RangedWeaponLootNew"
        | "RecipeResourceLoot"
        | "SkillBookLoot"
        | "SurvivalGearsLootNew"
        | "ToolLootNew"
        | "WeaponLootNew"
        | "ZombieConfig.PopulationMultiplier"
        | "ZombieConfig.PopulationPeakMultiplier"
        | "ZombieConfig.PopulationStartMultiplier" => Decimal(0.0, 4.0),
        "FarmingSpeedNew" | "RollsMultiplier" => Decimal(0.1, 100.0),
        "LootItemRemovalList" | "WorldItemRemovalList" => List,
        "ZombiePopLootEffect" => Whole(0, 20),
        "InsaneLootFactor" => Decimal(0.0, 0.2),
        "ExtremeLootFactor" => Decimal(0.05, 0.6),
        "RareLootFactor" => Decimal(0.2, 1.0),
        "NormalLootFactor" => Decimal(0.6, 2.0),
        "CommonLootFactor" => Decimal(1.0, 3.0),
        "AbundantLootFactor" => Decimal(2.0, 4.0),
        "BloodLevel"
        | "CarDamageOnImpact"
        | "CarGeneralCondition"
        | "CarSpawnRate"
        | "ConstructionBonusPoints"
        | "DamageToPlayerFromHitByACar"
        | "DecayingCorpseHealthImpact"
        | "EndRegen"
        | "ErosionSpeed"
        | "Farming"
        | "FishAbundance"
        | "FoodRotSpeed"
        | "NatureAbundance"
        | "NightLength"
        | "PlantAbundance"
        | "PlantResilience"
        | "Rain"
        | "StatsDecrease"
        | "Temperature"
        | "ZombieLore.Hearing"
        | "ZombieLore.Sight" => Whole(1, 5),
        "ErosionDays" => Whole(-1, 36500),
        "CompostTime" => Whole(1, 8),
        "HoursForLootRespawn" | "MaxItemsForLootRespawn" | "SeenHoursPreventLootRespawn" => {
            Whole(0, i32::MAX)
        }
        "HoursForWorldItemRemoval" => Decimal(0.0, i32::MAX as f64),
        "TimeSinceApo" => Whole(1, 13),
        "CarGasConsumption"
        | "GeneratorFuelConsumption"
        | "ZombieAttractionMultiplier"
        | "ZombieLore.ZombiesArmorFactor"
        | "ZombieLore.ZombiesFallDamage" => Decimal(0.0, 100.0),
        "AnimalRanchChance"
        | "Basement.SpawnFrequency"
        | "GeneratorSpawning"
        | "SurvivorHouseChance"
        | "VehicleStoryChance"
        | "ZombieLore.CrawlUnderVehicle"
        | "ZombieLore.Mortality"
        | "ZoneStoryChance" => Whole(1, 7),
        "CharacterFreePoints" => Whole(-100, 100),
        "HoursForCorpseRemoval" => Decimal(-1.0, i32::MAX as f64),
        "ClayLakeChance"
        | "ClayRiverChance"
        | "FuelStationGasMax"
        | "FuelStationGasMin"
        | "ZombieConfig.RespawnMultiplier" => Decimal(0.0, 1.0),
        "FuelStationGasEmptyChance"
        | "MaximumDiminishedLoot"
        | "ZombieConfig.RallyGroupSizeVariance"
        | "ZombieLore.ChanceOfAttachedWeapon"
        | "ZombieLore.DoorOpeningPercentage"
        | "ZombieLore.SprinterPercentage"
        | "ZombieLore.ZombiesMaxDefense" => Whole(0, 100),
        "SirenShutoffHours" => Decimal(0.0, 168.0),
        "AnimalGrassRegrowTime" => Whole(1, 9999),
        "MaximumRatIndex" => Whole(0, 50),
        "BloodSplatLifespanDays" | "DaysUntilMaximumRatIndex" => Whole(0, 365),
        "MaximumLooted" | "MaximumLootedBuildingRooms" => Whole(0, 200),
        "LightBulbLifespan"
        | "MultiplierConfig.Aiming"
        | "MultiplierConfig.Axe"
        | "MultiplierConfig.Blacksmith"
        | "MultiplierConfig.Blunt"
        | "MultiplierConfig.Butchering"
        | "MultiplierConfig.Carving"
        | "MultiplierConfig.Cooking"
        | "MultiplierConfig.Doctor"
        | "MultiplierConfig.Electricity"
        | "MultiplierConfig.Farming"
        | "MultiplierConfig.Fishing"
        | "MultiplierConfig.Fitness"
        | "MultiplierConfig.FlintKnapping"
        | "MultiplierConfig.Glassmaking"
        | "MultiplierConfig.Global"
        | "MultiplierConfig.Husbandry"
        | "MultiplierConfig.Lightfoot"
        | "MultiplierConfig.LongBlade"
        | "MultiplierConfig.Maintenance"
        | "MultiplierConfig.Masonry"
        | "MultiplierConfig.Mechanics"
        | "MultiplierConfig.MetalWelding"
        | "MultiplierConfig.Nimble"
        | "MultiplierConfig.PlantScavenging"
        | "MultiplierConfig.Pottery"
        | "MultiplierConfig.Reloading"
        | "MultiplierConfig.SmallBlade"
        | "MultiplierConfig.SmallBlunt"
        | "MultiplierConfig.Sneak"
        | "MultiplierConfig.Spear"
        | "MultiplierConfig.Sprinting"
        | "MultiplierConfig.Strength"
        | "MultiplierConfig.Tailoring"
        | "MultiplierConfig.Tracking"
        | "MultiplierConfig.Trapping"
        | "MultiplierConfig.Woodwork" => Decimal(0.0, 1000.0),
        "LevelForDismantleXPCutoff" | "LevelForMediaXPCutoff" => Whole(0, 10),
        "LiteratureCooldown" | "ZombieConfig.PopulationPeakDay" => Whole(1, 365),
        "MinutesPerPage" => Decimal(0.0, 60.0),
        "FarmingAmountNew" => Decimal(0.1, 10.0),
        "DaysUntilMaximumDiminishedLoot" | "DaysUntilMaximumLooted" => Whole(0, 3650),
        "RuralLooted" => Decimal(0.0, 2.0),
        "DiscomfortFactor"
        | "FirearmJamMultiplier"
        | "FirearmMoodleMultiplier"
        | "FirearmWeatherMultiplier"
        | "MuscleStrainFactor"
        | "WoundInfectionFactor" => Decimal(0.0, 10.0),
        "MaximumFireFuelHours" => Whole(1, 168),
        "FirearmNoiseMultiplier" => Decimal(0.2, 2.0),
        "GeneratorVerticalPowerRange" => Whole(1, 15),
        "ZombieConfig.RedistributeHours"
        | "ZombieConfig.RespawnHours"
        | "ZombieConfig.RespawnUnseenHours" => Decimal(0.0, 8760.0),
        "ZombieConfig.FollowSoundDistance" => Whole(10, 1000),
        "ZombieConfig.RallyGroupSize" => Whole(0, 1000),
        "ZombieConfig.RallyTravelDistance" => Whole(5, 50),
        "ZombieConfig.RallyGroupSeparation" => Whole(5, 25),
        "ZombieConfig.RallyGroupRadius" => Whole(1, 10),
        "ZombieConfig.ZombiesCountBeforeDelete" => Whole(0, 5000),
        "ZombieLore.FenceThumpersRequired" => Whole(-1, 100),
        "ZombieLore.FenceDamageMultiplier" => Decimal(0.01_f32 as f64, 100.0),
        _ => return None,
    })
}

pub(super) fn valid(key: &str, value: &str) -> bool {
    domain(key).is_some_and(|kind| kind.accepts(value))
}

impl Game {
    // Keep file values separate from the durable admin overlay. Opening a world
    // must not freeze its INI-adjacent settings into a saved admin snapshot.
    pub(crate) fn load_sandbox_fields(&mut self, lua: &str) {
        self.services.sandbox_file = nec_game::population::sandbox_fields(lua)
            .filter_map(|(group, key, raw)| {
                let name = match group {
                    Some(group) => format!("{group}.{key}"),
                    None => key.to_owned(),
                };
                let kind = domain(&name)?;
                let value = if matches!(kind, Domain::List) {
                    raw.strip_prefix('"')
                        .and_then(|s| s.strip_suffix('"'))
                        .or_else(|| raw.strip_prefix('\'').and_then(|s| s.strip_suffix('\'')))?
                } else {
                    raw
                };
                kind.accepts(value).then(|| (name, value.to_owned()))
            })
            .collect();
    }

    pub(crate) fn sandbox_file_fields(&self) -> impl Iterator<Item = (&str, &str)> {
        self.services
            .sandbox_file
            .iter()
            .map(|(k, v)| (k.as_str(), v.as_str()))
    }

    pub(crate) fn sandbox_setting(&self, key: &str) -> Option<&str> {
        self.services
            .sandbox_wire
            .as_ref()
            .and_then(|wire| wire.get(key))
            .or_else(|| self.services.sandbox_file.get(key))
            .map(String::as_str)
    }
}
