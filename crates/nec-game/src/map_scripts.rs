//! Stock builds the terrain generator and biome raster lookup once in
//! IsoMetaGrid.Create. Lua reload changes definitions, never that live snapshot.
//! Keep the installed sources so reloading one file uses the other definitions
//! from the last successful load, even if other files have changed on disk.
use mlua::{ChunkMode, HookTriggers, Lua, LuaOptions, StdLib, Table};
use std::{fs, io, path::Path, sync::Arc};

const WORLD: &str = "media/lua/server/WorldGen";
const PRESET: &str = "media/lua/shared/Sandbox/Apocalypse.lua";
const BIOMES: &str = "media/lua/server/metazones/BiomeMapConfig.lua";

#[derive(Default, Clone)]
pub struct MapScripts(Vec<(String, Arc<[u8]>)>);

impl MapScripts {
    pub fn installed(media: &Path) -> io::Result<Self> {
        let root = media.join("lua/server/WorldGen");
        let mut files = Vec::new();
        // Dependency order, independent of the platform directory listing.
        for directory in [
            "features/bush",
            "features/ground",
            "features/ore",
            "features/plant",
            "features/tree",
            "prefabs",
            "biomes/subbiomes",
            "biomes/map",
            "biomes/worldgen",
        ] {
            let entries = match fs::read_dir(root.join(directory)) {
                Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
                other => other?,
            };
            let mut names = Vec::new();
            for entry in entries {
                let entry = entry?;
                let name = entry.file_name();
                let Some(name) = name.to_str() else { continue };
                if entry.file_type()?.is_file() && name.ends_with(".lua") {
                    names.push(format!("{WORLD}/{directory}/{name}"));
                }
            }
            names.sort();
            files.extend(names);
        }
        files.extend([
            format!("{WORLD}/Selection.lua"),
            format!("{WORLD}/Roads.lua"),
            BIOMES.into(),
            PRESET.into(),
        ]);
        let mut scripts = Self::default();
        for path in files {
            let file = media.join(&path["media/".len()..]);
            if file.try_exists()? {
                scripts.0.push((path, fs::read(file)?.into()));
            }
        }
        Ok(scripts)
    }

    pub fn stage(&self, media: &Path, suffix: Option<&str>) -> io::Result<Option<Self>> {
        let mut next = self.clone();
        let mut changed = false;
        for (path, source) in &mut next.0 {
            if suffix.is_none_or(|name| path.ends_with(name)) {
                *source = fs::read(media.join(&path["media/".len()..]))?.into();
                changed = true;
                if suffix.is_some() {
                    break;
                }
            }
        }
        if !changed {
            return Ok(None);
        }
        next.evaluate()
            .map_err(|e| io::Error::other(e.to_string()))?;
        Ok(Some(next))
    }

    fn evaluate(&self) -> mlua::Result<()> {
        let lua = Lua::new_with(StdLib::NONE, LuaOptions::default())?;
        lua.set_memory_limit(16 * 1024 * 1024)?;
        lua.set_hook(
            HookTriggers::new().every_nth_instruction(1_000_000),
            |_, _| Err(mlua::Error::runtime("map data exceeded instruction limit")),
        )?;
        // Only the data tables are exposed. require can refer to the already
        // initialized WorldGen table, never to the host module loader.
        let env = lua.create_table()?;
        let world = lua.create_table()?;
        for key in ["biomes", "biomes_map", "subbiomes", "prefabs"] {
            world.set(key, lua.create_table()?)?;
        }
        let features = lua.create_table()?;
        for key in ["TREE", "BUSH", "PLANT", "ORE", "GROUND"] {
            features.set(key, lua.create_table()?)?;
        }
        world.set("features", features)?;
        env.set("worldgen", world.clone())?;
        env.set(
            "require",
            lua.create_function(|_, name: String| {
                if name != "WorldGen/WorldGen" {
                    return Err(mlua::Error::runtime("unknown map dependency"));
                }
                Ok(true)
            })?,
        )?;
        for (name, src) in &self.0 {
            let script = lua
                .load(src.as_ref())
                .set_mode(ChunkMode::Text)
                .set_name(name)
                .set_environment(env.clone());
            if name == PRESET {
                let preset = script.eval::<Table>()?;
                preset.get::<i32>("Version")?;
            } else {
                script.exec()?;
                if name == BIOMES {
                    env.get::<Table>("biome_map_config")?;
                }
                if name.ends_with("/Selection.lua") {
                    world.get::<Table>("selection")?;
                }
                if name.ends_with("/Roads.lua") {
                    world.get::<Table>("roads")?;
                }
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn reloading_installed_map_tables_resolves_dependencies_and_excludes_client_files() {
        let media = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
        let scripts = MapScripts::installed(&media).unwrap();
        assert_eq!(scripts.0.len(), 100);
        for name in [
            Some("WorldGen/Roads.lua"),
            Some("Selection.lua"),
            Some("BiomeMapConfig.lua"),
            Some("Sandbox/Apocalypse.lua"),
            Some("features/tree/yellowwood.lua"),
            None,
        ] {
            assert!(scripts.stage(&media, name).unwrap().is_some());
        }
        assert!(scripts
            .stage(&media, Some("ISMapDefinitions.lua"))
            .unwrap()
            .is_none());
    }
    #[test]
    fn single_file_reload_is_isolated_and_never_resolves_a_supplied_path() {
        let dir = std::env::temp_dir().join(format!("necrod-map-scripts-{}", std::process::id()));
        fs::create_dir(&dir).unwrap();
        let root = dir.join("lua/server/WorldGen");
        fs::create_dir_all(&root).unwrap();
        fs::write(root.join("Roads.lua"), "worldgen.roads = {}").unwrap();
        fs::write(root.join("Selection.lua"), "worldgen.selection = {}").unwrap();
        let scripts = MapScripts::installed(&dir).unwrap();
        fs::write(root.join("Selection.lua"), "require('unexpected')").unwrap();
        fs::write(root.join("Roads.lua"), "worldgen.roads = { width = 8 }").unwrap();
        let next = scripts.stage(&dir, Some("Roads.lua")).unwrap().unwrap();
        assert_ne!(scripts.0, next.0);
        assert!(next.stage(&dir, Some("../Roads.lua")).unwrap().is_none());
        assert!(next.stage(&dir, None).is_err());
        assert!(next.evaluate().is_ok());
        fs::remove_dir_all(dir).unwrap();
    }
}
