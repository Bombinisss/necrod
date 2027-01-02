//! Administration of the Lua-backed data consumed by the direct-IP server.
//! A command argument only selects an installed definition by suffix. Never
//! turn a network-provided filename into a filesystem path or executable code.
use super::Game;
use nec_game::{
    loot::vehicles::VehicleLoot,
    tile_overlays::{ContainerOverlays, TileOverlays},
};
use std::{collections::BTreeSet, fs, io, path::Path, sync::Arc};

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
enum Group {
    Loot,
    Traps,
    Forage,
    Climate,
    Farming,
    Animals,
    Condition,
    Keys,
    Attachments,
    Outfits,
    VehicleCargo,
    Clutter,
    Tiles,
    Containers,
    BodySlots,
    ZombieOutfits,
    NewPlants,
    MapInputs,
    FishingProperties,
    FishingZones,
}

fn group(path: &str) -> Option<Group> {
    use Group::*;
    Some(match path {
        "server/Items/Distributions.lua" | "server/Items/ProceduralDistributions.lua"
        | "server/Items/SuburbsDistributions.lua"
        | "server/Items/Distribution_BagsAndContainers.lua"
        | "server/Items/Distribution_BinJunk.lua"
        | "server/Items/Distribution_ClosetJunk.lua"
        | "server/Items/Distribution_CounterJunk.lua"
        | "server/Items/Distribution_DeskJunk.lua"
        | "server/Items/Distribution_ShelfJunk.lua"
        | "server/Items/Distribution_SideTableJunk.lua" => Loot,
        "server/Items/KeyNamer.lua" => Keys,
        "server/Items/WorldFiller.lua" => Containers,
        "server/Map/MapObjects/MORandomPottedPlant.lua" => NewPlants,
        "server/RandomizedWorldContent/StoryClutter/StoryClutter_Definitions.lua" => Clutter,
        "shared/NPCs/BodyLocations.lua" => BodySlots,
        "shared/NPCs/ZombiesZoneDefinition.lua" => ZombieOutfits,
        p if p
            .strip_prefix("server/Vehicles/")
            .is_some_and(|file| VehicleLoot::SOURCES.contains(&file)) =>
        {
            VehicleCargo
        }
        p if p
            .strip_prefix("server/Items/")
            .and_then(|file| file.strip_suffix(".lua"))
            .is_some_and(|stem| TileOverlays::SOURCES.contains(&stem)) =>
        {
            Tiles
        }
        "server/Traps/TrapDefinition.lua" => Traps,
        "shared/Fishing/fishing_properties.lua" => FishingProperties,
        "shared/Fishing/FishingZones.lua" => FishingZones,
        "server/Climate/ClimateMain.lua" => Climate,
        "shared/defines.lua" => Condition,
        "shared/NPCs/AttachedLocations.lua" => Attachments,
        "shared/NPCs/MainCreationMethods.lua"
        | "shared/Definitions/AttachedWeaponDefinitions.lua"
        | "shared/Definitions/UnderwearDefinition.lua"
        | "shared/Definitions/DefaultClothing.lua"
        | "shared/Definitions/HairOutfitDefinitions.lua" => Outfits,
        p if p.starts_with("shared/Foraging/") => Forage,
        p if p.starts_with("server/Farming/farming_vegetableconf_") => Farming,
        // Routes depend on the selected world maps and are only built by
        // load_animals. The species reload does not rebuild those groups.
        "shared/Definitions/animal/MigrationGroupDefinitions.lua" => return None,
        p if p.starts_with("shared/Definitions/animal/") => Animals,
        _ => return None,
    })
}

fn select(media: &Path, suffix: Option<&str>) -> io::Result<BTreeSet<Group>> {
    let mut entries = Vec::new();
    for dir in [
        "server/Items",
        "server/Map/MapObjects",
        "server/Vehicles",
        "server/RandomizedWorldContent/StoryClutter",
        "server/Traps",
        "server/Climate",
        "server/Farming",
        "shared",
        "shared/NPCs",
        "shared/Definitions",
        "shared/Definitions/animal",
        "shared/Fishing",
        "shared/Foraging",
        "shared/Foraging/Categories",
    ] {
        let files = match fs::read_dir(media.join("lua").join(dir)) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
            result => result?,
        };
        for file in files {
            let file = file?;
            if !file.file_type()?.is_file() {
                continue;
            }
            let path = format!("{dir}/{}", file.file_name().to_string_lossy());
            if !path.ends_with(".lua") {
                continue;
            }
            if let Some(kind) = group(&path) {
                entries.push((format!("media/lua/{path}"), kind));
            }
        }
    }
    entries.sort();
    if let Some(name) = suffix {
        return Ok(entries
            .into_iter()
            .find(|(path, _)| path.ends_with(name))
            .map(|(_, kind)| kind)
            .into_iter()
            .collect());
    }
    Ok(entries.into_iter().map(|(_, kind)| kind).collect())
}

impl Game {
    pub(in crate::game) fn script_command(
        &mut self,
        caller: Option<i16>,
        line: &str,
    ) -> Option<String> {
        let line = line.trim().trim_start_matches('/');
        let cmd = line.split_whitespace().next()?;
        let (capability, help) = match cmd.to_ascii_lowercase().as_str() {
            "checkmodsneedupdate" => ("ManipulateMods", "CheckModsNeedUpdate"),
            "reloadlua" | "reloadalllua" | "reloadluaall" => ("ReloadLuaFiles", "ReloadLua"),
            _ => return None,
        };
        if let Some(id) = caller {
            let name = &self.services.online.get(&id)?.username;
            if !self.has_capability(id, capability) {
                let line = if line.len() > 4096 { cmd } else { line };
                return Some(format!(
                    r#"Player "{name}" has not right to execute "{line}" command"#
                ));
            }
        }
        let words = nec_game::commands::split_words(line);
        let suffix = match &words[1..] {
            [file]
                if cmd.eq_ignore_ascii_case("reloadlua")
                    && !file.is_empty()
                    && !file.contains(char::is_whitespace) =>
            {
                Some(file.as_str())
            }
            [] if !cmd.eq_ignore_ascii_case("reloadlua") => None,
            _ => return Some(self.services.help.description(help)),
        };
        if cmd.eq_ignore_ascii_case("checkModsNeedUpdate") {
            // LuaManager.checkModsNeedUpdate starts an actual Workshop query
            // only in Steam mode. Direct-IP sends no follow-up notification.
            eprintln!("CheckModsNeedUpdate: Checking...");
            return Some(
                "Checking started. The answer will be written in the log file and in the chat"
                    .into(),
            );
        }
        let Some(media) = self.services.media.clone() else {
            return Some("Unknown Lua file".into());
        };
        Some(match self.reload_definitions(&media, suffix) {
            Ok(false) => "Unknown Lua file".into(),
            Ok(true) if suffix.is_some() => "Lua file reloaded".into(),
            Ok(true) => "Lua files reloaded".into(),
            Err(e) => {
                eprintln!("Lua definition reload failed: {e}");
                "Lua reload failed".into()
            }
        })
    }

    fn reload_definitions(&mut self, media: &Path, suffix: Option<&str>) -> io::Result<bool> {
        use Group::*;
        let mut groups = select(media, suffix)?;
        let map_inputs = if groups.is_empty() || suffix.is_none() {
            self.services.map_scripts.stage(media, suffix)?
        } else {
            None
        };
        if map_inputs.is_some() {
            groups.insert(MapInputs);
        }
        if groups.is_empty() {
            return Ok(false);
        }
        // Stage fallible reads first. Do not call startup routines that
        // rebuild player pools, reset clocks, or restore old saved objects.
        let loot = groups
            .contains(&Loot)
            .then(|| -> io::Result<_> {
                let dir = media.join("lua/server/Items");
                let tables = nec_game::loot::LootTables::from_items_dir(&dir)?;
                if tables.room_count() == 0 || tables.procedural_count() == 0 || tables.upgrade_count() == 0 {
                    return Err(io::Error::other("empty distribution tables"));
                }
                Ok(tables)
            })
            .transpose()?;
        let traps = groups
            .contains(&Traps)
            .then(|| nec_game::land_traps::Definitions::load(media))
            .transpose()?;
        let forage = (self.foraging.is_some()
            && (groups.contains(&Forage) || groups.contains(&Traps)))
        .then(|| {
            nec_game::foraging::definitions::Definitions::load(media, self.inventory.catalog())
        })
        .transpose()?;
        let climate = groups
            .contains(&Climate)
            .then(|| fs::read_to_string(media.join("lua/server/Climate/ClimateMain.lua")))
            .transpose()?;
        let crops = groups
            .contains(&Farming)
            .then(|| nec_game::crops::load(media));
        if crops.as_ref().is_some_and(|c| c.is_empty())
            || forage.as_ref().is_some_and(|f| f.items.is_empty())
        {
            return Err(io::Error::other("empty crop or forage definitions"));
        }
        let cargo = groups
            .contains(&VehicleCargo)
            .then(|| VehicleLoot::load(media));
        if cargo.as_ref().is_some_and(VehicleLoot::is_empty) {
            return Err(io::Error::other("empty vehicle distributions"));
        }
        let clutter = groups
            .contains(&Clutter)
            .then(|| crate::game::story_clutter::Clutter::load(media))
            .transpose()?;
        let body = groups
            .contains(&BodySlots)
            .then(|| fs::read_to_string(media.join("lua/shared/NPCs/BodyLocations.lua")))
            .transpose()?
            .map(|lua| nec_game::content::BodyLocations::parse(&lua));
        let outfits = groups
            .contains(&ZombieOutfits)
            .then(|| nec_game::population::Outfits::load(media));
        if outfits.as_ref().is_some_and(|o| o.entry_count() == 0) {
            return Err(io::Error::other("empty zombie outfit definitions"));
        }
        let tiles = || {
            self.map
                .as_ref()
                .map(|world| world.tiles())
                .ok_or_else(|| io::Error::other("no map loaded"))
        };
        let overlays = groups
            .contains(&Tiles)
            .then(|| TileOverlays::load(media, tiles()?))
            .transpose()?;
        let containers = groups
            .contains(&Containers)
            .then(|| ContainerOverlays::load(media, tiles()?))
            .transpose()?;
        let plants = if groups.contains(&NewPlants) {
            let world = self
                .map
                .as_ref()
                .ok_or_else(|| io::Error::other("no map loaded"))?;
            let (source, choices) =
                nec_game::tile_overlays::potted_plant_choices(media, world.tiles())?;
            if world.plant_placeholder() != Some(source) {
                return Err(io::Error::other("unregistered potted plant sprite"));
            }
            Some(choices)
        } else {
            None
        };
        let fishing = (groups.contains(&FishingProperties) || groups.contains(&FishingZones))
            .then(|| crate::game::fishing::Fishing::stage_lua(
                media, groups.contains(&FishingProperties), groups.contains(&FishingZones)))
            .transpose()?;
        if groups.contains(&Animals) {
            self.reload_animal_definitions(media)?;
        }
        if let Some(defs) = fishing {
            self.fishing.publish_lua(defs);
        }
        if let Some(inputs) = map_inputs {
            self.services.map_scripts = inputs;
        }
        if let (Some(world), Some(choices)) = (&self.map, plants) {
            world.replace_plant_choices(choices);
        }
        if let Some(cargo) = cargo {
            self.vehicles.cargo = Arc::new(cargo);
        }
        if let Some(clutter) = clutter {
            self.clutter = clutter;
        }
        if let Some(body) = body {
            self.inventory.set_body_locations(body);
        }
        if let Some(overlays) = overlays {
            self.tile_overlays = overlays;
        }
        if let Some(containers) = containers {
            self.storage_overlays = containers;
        }
        if let Some(outfits) = outfits {
            // Keep persistent outfit IDs and the active world's sandbox and origins.
            Arc::make_mut(&mut self.live_population).outfits = outfits;
        }
        if let Some(tables) = loot {
            self.inventory.set_loot_tables(tables);
        }
        if let Some(defs) = traps {
            self.replace_trap_definitions(defs);
        }
        if let Some(defs) = forage {
            self.replace_forage_definitions(defs);
        }
        if let Some(lua) = climate {
            self.reload_palette(&lua);
        }
        if let Some(defs) = crops {
            self.replace_crop_definitions(defs);
        }
        if groups.contains(&Condition) {
            self.health_rules.reload_defines(media);
        }
        if groups.contains(&Attachments) {
            self.load_attachment_locations(Some(media));
        }
        if groups.contains(&Keys) {
            self.key_names = nec_game::building_keys::KeyNames::load(media);
        }
        if groups.contains(&Outfits) {
            let next = Arc::new(nec_game::outfit_items::OutfitItems::load(media));
            self.inventory.set_outfit_items(next.clone());
            if let Some((items, _)) = &mut self.outfits {
                *items = next;
            }
        }
        eprintln!("Reloaded Lua definitions: {groups:?}");
        Ok(true)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shipped_lua_inputs_have_an_explicit_reload_disposition() {
        let media = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
        let maps = nec_game::map_scripts::MapScripts::installed(&media).unwrap();
        let mut pending = vec![media.join("lua")];
        let mut groups = BTreeSet::new();
        let mut counts = [0; 4];
        while let Some(dir) = pending.pop() {
            for entry in fs::read_dir(dir).unwrap() {
                let path = entry.unwrap().path();
                if path.is_dir() {
                    pending.push(path);
                    continue;
                }
                if path.extension().is_none_or(|ext| ext != "lua") {
                    continue;
                }
                let name = path
                    .strip_prefix(&media)
                    .unwrap()
                    .to_string_lossy()
                    .replace('\\', "/");
                let selected = select(&media, Some(&name)).unwrap();
                if !selected.is_empty() {
                    groups.extend(selected);
                    counts[0] += 1;
                } else if maps.stage(&media, Some(&name)).unwrap().is_some() {
                    counts[1] += 1;
                } else if name == "lua/client/ISUI/Maps/ISMapDefinitions.lua" {
                    counts[2] += 1;
                } else if matches!(name.as_str(),
                    "lua/shared/VehicleZoneDefinition.lua"
                    // load_topology reads both tables into the same startup palette.
                    | "lua/server/BuildingObjects/PaintingReference.lua"
                    | "lua/shared/BuildingObjects/ISPaintMenu.lua"
                    // load_topology initializes the fence transitions and repair parts.
                    | "lua/server/Items/BentFences.lua"
                    | "lua/server/Items/BrokenFences.lua"
                    | "lua/shared/Moveables/ISMoveableDefinitions.lua"
                    | "lua/server/XpSystem/XPSystem_SkillBook.lua"
                    | "lua/server/Vehicles/ProfessionVehicles.lua"
                    | "lua/shared/Definitions/MakeUpDefinitions.lua"
                    | "lua/shared/Definitions/animal/MigrationGroupDefinitions.lua"
                    | "lua/server/metazones/AnimalsPathConfig.lua"
                    | "lua/shared/Definitions/SmashedCarDefinitions.lua"
                    | "lua/shared/RecordedMedia/recorded_media.lua"
                    | "lua/shared/RadioCom/ISRadioInteractions.lua"
                    | "lua/server/radio/ISDynamicRadio.lua"
                ) || (name.starts_with("lua/shared/StashDescriptions/") && name.ends_with("StashDesc.lua")) {
                    // Includes makeup in GameData and migration routes in
                    // the animal system, both initialized at startup.
                    // Skill books are embedded in the binary at build time.
                    counts[3] += 1;
                } else {
                    panic!("unclassified Lua input: {name}");
                }
            }
        }
        assert_eq!(groups.len(), 19);
        assert_eq!(counts, [90, 100, 1, 25]);
    }
}
