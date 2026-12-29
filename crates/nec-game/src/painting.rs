//! Stock PaintingReference.lua is a data file shared by the wall and tint paths.
use mlua::{ChunkMode, Lua, Table};
use std::{collections::HashMap, io, path::Path};

#[derive(Default)]
pub struct Palette {
    sprites: HashMap<String, HashMap<String, String>>,
    signs: HashMap<String, [f32; 3]>,
    wallpaper: HashMap<String, HashMap<String, String>>,
    tints: HashMap<String, HashMap<String, [f32; 3]>>,
}
impl Palette {
    pub fn load(media: &Path) -> io::Result<Self> {
        let file = media.join("lua/server/BuildingObjects/PaintingReference.lua");
        if !file.exists() {
            return Ok(Self::default());
        }
        let src = std::fs::read(file)?;
        let menu = media.join("lua/shared/BuildingObjects/ISPaintMenu.lua");
        let menu = if menu.exists() {
            std::fs::read(menu)?
        } else {
            Vec::new()
        };
        Self::read(&src, &menu)
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e.to_string()))
    }

    fn read(src: &[u8], menu: &[u8]) -> mlua::Result<Self> {
        let lua = Lua::new();
        let data = lua.create_table()?;
        lua.load(src)
            .set_mode(ChunkMode::Text)
            .set_environment(data.clone())
            .exec()?;
        let mut palette = Self {
            sprites: data.get("Painting")?,
            wallpaper: data.get::<Option<_>>("WallPaper")?.unwrap_or_default(),
            ..Default::default()
        };
        for pair in data.get::<Table>("OtherPainting")?.pairs::<String, Table>() {
            let (kind, colors) = pair?;
            let group = palette.tints.entry(kind).or_default();
            for entry in colors.pairs::<String, Table>() {
                let (name, rgb) = entry?;
                group.insert(name, [rgb.get("r")?, rgb.get("g")?, rgb.get("b")?]);
            }
        }
        if !menu.is_empty() {
            lua.load(menu)
                .set_mode(ChunkMode::Text)
                .set_environment(data.clone())
                .exec()?;
            let items = data
                .get::<Table>("ISPaintMenu")?
                .get::<Table>("PaintMenuItems")?;
            for row in items.sequence_values::<Table>() {
                let row = row?;
                palette.signs.insert(row.get("paint")?, row.get("color")?);
            }
        }
        Ok(palette)
    }

    pub fn sprite(&self, kind: &str, paint: &str, suffix: &str) -> Option<&str> {
        self.sprites
            .get(kind)?
            .get(&format!("{paint}{suffix}"))
            .map(String::as_str)
    }

    pub fn wallpaper(&self, kind: &str, paper: &str, suffix: &str) -> Option<&str> {
        self.wallpaper
            .get(kind)?
            .get(&format!("{paper}{suffix}"))
            .map(String::as_str)
    }

    pub fn sign_color(&self, paint: &str) -> Option<[f32; 3]> {
        self.signs.get(paint).copied()
    }

    pub fn tint(&self, kind: &str, paint: &str) -> Option<[f32; 3]> {
        self.tints.get(kind)?.get(paint).copied()
    }
}
