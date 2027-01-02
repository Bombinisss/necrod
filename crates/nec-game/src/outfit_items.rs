//! Seeded clothing references from the installed persistent outfits (`M5-ZOMBIES.md` 6f).

use crate::inventory::ItemCatalog;
use crate::lua_table::{table_after, Value};
use nec_proto::classes::ItemVisual;
use nec_proto::join::GameClock;
use nec_proto::lifecycle::{HumanVisualMarks, OutfitHair};
use std::collections::HashMap;
use std::path::Path;

mod attachments;
mod wear;

/// One `m_items` entry of an outfit.
#[derive(Debug, Clone, PartialEq)]
struct Reference {
    guid: String,
    /// 1.0 when the entry has no `probability`.
    probability: f32,
    subs: Vec<Reference>,
}

/// The asset and the visual choices made when the zombie was dressed.
#[derive(Clone)]
pub struct OutfitGarment {
    pub stem: String,
    pub visual: ItemVisual,
}

#[derive(Default)]
pub struct OutfitAppearance {
    pub marks: HumanVisualMarks,
    pub garments: Vec<OutfitGarment>,
    pub hair: OutfitHair,
    pub attachments: Vec<OutfitAttachment>,
}

#[derive(Clone)]
pub struct OutfitAttachment {
    pub location: String,
    pub full_type: String,
    pub condition: u8,
}

#[derive(Debug, Clone, Default)]
struct ClothingAsset {
    random_tint: bool,
    random_hue: bool,
    bases: usize,
    textures: usize,
    decal_group: String,
    spawn_with: Vec<String>,
    masks: Vec<u8>,
}

impl ClothingAsset {
    fn parse(xml: &str) -> Self {
        Self {
            random_tint: first(xml, "m_AllowRandomTint") == Some("true"),
            random_hue: first(xml, "m_AllowRandomHue") == Some("true"),
            bases: blocks(xml, "m_BaseTextures").len(),
            textures: blocks(xml, "textureChoices").len(),
            decal_group: first(xml, "m_DecalGroup").unwrap_or_default().to_owned(),
            spawn_with: blocks(xml, "m_SpawnWith")
                .into_iter()
                .map(|entry| entry.trim().to_owned())
                .collect(),
            masks: blocks(xml, "m_Masks")
                .into_iter()
                .filter_map(|part| part.trim().parse().ok())
                .collect(),
        }
    }
}

#[derive(Debug, Clone)]
struct Outfit {
    items: Vec<Reference>,
    top: bool,
    pants: bool,
    allow_pants_hue: bool,
    allow_pants_tint: bool,
    allow_top_tint: bool,
    allow_decal: bool,
    top_textures: usize,
    pants_textures: usize,
}

#[derive(Debug, Clone, Default)]
struct HairRolls {
    color: String,
    general: String,
    female: String,
    male: String,
    beard: String,
}

#[derive(Debug, Clone, Default)]
struct HairRestriction {
    min_age: i32,
    only_for: Vec<String>,
}

#[derive(Debug, Clone, Default)]
struct HairStyles {
    registered: Vec<String>,
    random: Vec<String>,
    attached: Vec<String>,
}

impl HairStyles {
    fn parse(xml: &str, tag: &str) -> Self {
        let mut styles = Self::default();
        for entry in blocks(xml, tag) {
            if let Some(name) = first(entry, "name") {
                styles.registered.push(name.to_owned());
                if first(entry, "attachedHair") == Some("true") {
                    styles.attached.push(name.to_owned());
                }
                if first(entry, "noChoose") != Some("true") {
                    styles.random.push(name.to_owned());
                }
            }
        }
        styles
    }

    fn contains(&self, name: &str) -> bool {
        name.is_empty()
            || self
                .registered
                .iter()
                .any(|style| style.eq_ignore_ascii_case(name))
    }

    fn fallback(&self) -> Option<&str> {
        self.registered
            .iter()
            .find(|style| style.eq_ignore_ascii_case("Bald"))
            .or_else(|| self.registered.first())
            .map(String::as_str)
    }
}

#[derive(Debug, Clone, Default)]
pub(crate) struct HairModels {
    female: HairStyles,
    male: HairStyles,
    beard: HairStyles,
}

impl HairModels {
    pub(crate) fn attached(&self, female: bool, beard: bool, name: &str) -> Option<bool> {
        let styles = match (female, beard) {
            (true, true) => return None,
            (_, true) => &self.beard,
            (true, _) => &self.female,
            _ => &self.male,
        };
        if !(beard && name.is_empty()) && !styles.registered.iter().any(|style| style == name) {
            return None;
        }
        Some(styles.attached.iter().any(|style| style == name))
    }

    pub(crate) fn saved_replacement(&self, female: bool, model: Option<&str>) -> Option<&str> {
        let styles = if female { &self.female } else { &self.male };
        if model.is_some_and(|name| styles.contains(name)) {
            return None;
        }
        styles.fallback()
    }
}

#[derive(Debug, Clone, Default)]
struct DefaultLayer {
    texture: Vec<String>,
    hue: Vec<String>,
    tint: Vec<String>,
}

#[derive(Debug, Clone)]
struct Underwear {
    female: bool,
    weight: u32,
    bottom: String,
    tops: Vec<(String, u32)>,
}

/// Every outfit's items, by name, for the female and male lists, and the guid-to-stem table.
#[derive(Debug, Clone, Default)]
pub struct OutfitItems {
    female: HashMap<String, Outfit>,
    male: HashMap<String, Outfit>,
    stems: HashMap<String, String>,
    assets: HashMap<String, ClothingAsset>,
    wounds: Vec<String>,
    decals: HashMap<String, Vec<String>>,
    underwear_chance: u32,
    underwear: Vec<Underwear>,
    layers: HashMap<String, DefaultLayer>,
    hair_rolls: HashMap<String, HairRolls>,
    pub(crate) hair_models: HairModels,
    beards: Vec<String>,
    hair_colors: Vec<[u8; 3]>,
    hair_restrictions: HashMap<String, HairRestriction>,
    attachments: attachments::Definitions,
}

/// The inner text of every top-level `<tag>...</tag>` in `text`.
fn blocks<'a>(text: &'a str, tag: &str) -> Vec<&'a str> {
    let (open, close) = (format!("<{tag}>"), format!("</{tag}>"));
    let mut found = Vec::new();
    let mut rest = text;
    while let Some(start) = rest.find(&open) {
        let after = &rest[start + open.len()..];
        let mut cursor = 0;
        let mut depth = 1;
        let end = loop {
            let Some(end) = after[cursor..].find(&close).map(|offset| cursor + offset) else {
                return found;
            };
            if let Some(start) = after[cursor..end].find(&open).map(|offset| cursor + offset) {
                depth += 1;
                cursor = start + open.len();
            } else {
                depth -= 1;
                if depth == 0 {
                    break end;
                }
                cursor = end + close.len();
            }
        };
        found.push(&after[..end]);
        rest = &after[end + close.len()..];
    }
    found
}

fn first<'a>(text: &'a str, tag: &str) -> Option<&'a str> {
    blocks(text, tag).into_iter().next().map(str::trim)
}

impl Reference {
    fn parse(xml: &str) -> Option<Self> {
        let own = xml.split("<subItems>").next()?;
        Some(Self {
            guid: first(own, "itemGUID")?.to_owned(),
            probability: first(own, "probability")
                .and_then(|value| value.parse().ok())
                .unwrap_or(1.0),
            subs: blocks(xml, "subItems")
                .into_iter()
                .filter_map(Self::parse)
                .collect(),
        })
    }
}

fn parse_outfits(text: &str, tag: &str) -> HashMap<String, Outfit> {
    let mut outfits = HashMap::new();
    for outfit in blocks(text, tag) {
        let Some(name) = first(outfit, "m_Name") else {
            continue;
        };
        let items = blocks(outfit, "m_items")
            .into_iter()
            .filter_map(Reference::parse)
            .collect();
        outfits.entry(name.to_owned()).or_insert_with(|| Outfit {
            items,
            top: first(outfit, "m_Top") != Some("false"),
            pants: first(outfit, "m_Pants") != Some("false"),
            allow_pants_hue: first(outfit, "m_AllowPantsHue") != Some("false"),
            allow_pants_tint: first(outfit, "m_AllowPantsTint") == Some("true"),
            allow_top_tint: first(outfit, "m_AllowTopTint") != Some("false"),
            allow_decal: first(outfit, "m_AllowTShirtDecal") != Some("false"),
            top_textures: blocks(outfit, "m_TopTextures").len(),
            pants_textures: blocks(outfit, "m_PantsTextures").len(),
        });
    }
    outfits
}

struct OutfitRng {
    state: [u64; 2],
    seed: u64,
    min_brightness: f32,
}

impl OutfitRng {
    fn new(mut seed: u64) -> Self {
        use crate::outfit_table::splitmix64;
        Self {
            state: [splitmix64(&mut seed), splitmix64(&mut seed)],
            seed,
            min_brightness: 0.2,
        }
    }

    fn for_clothing(seed: u64, catalog: &ItemCatalog) -> Self {
        Self {
            min_brightness: if catalog.allow_dark_tints { 0.1 } else { 0.2 },
            ..Self::new(seed)
        }
    }

    fn resume_after_item_creation(&mut self) {
        // Item creation restores OutfitRNG.getSeed(), the SplitMix cursor,
        // through setSeed. The resulting xoroshiro state starts a new stream.
        *self = Self {
            min_brightness: self.min_brightness,
            ..Self::new(self.seed)
        };
    }

    fn next(&mut self) -> u32 {
        let result = self.state[0].wrapping_add(self.state[1]) as u32;
        let mixed = self.state[1] ^ self.state[0];
        self.state[0] = self.state[0].rotate_left(55) ^ mixed ^ (mixed << 14);
        self.state[1] = mixed.rotate_left(36);
        result
    }

    fn below(&mut self, bound: usize) -> usize {
        ((u64::from(self.next() >> 1) * bound as u64) >> 31) as usize
    }

    fn unit(&mut self) -> f32 {
        (self.next() >> 8) as f32 / 16_777_216.0
    }

    fn pick_index(&mut self, count: usize) -> Option<usize> {
        match count {
            0 => None,
            1 => Some(0),
            _ => Some(self.below(count)),
        }
    }

    fn tint(&mut self) -> [u8; 3] {
        let hue = self.unit() * 6.0;
        let saturation = self.unit() * 0.6;
        // OutfitRNG.randomImmutableColor changes only the lower brightness bound.
        let value = self.min_brightness + self.unit() * (0.9 - self.min_brightness);
        let fraction = hue.fract();
        let low = value * (1.0 - saturation);
        let falling = value * (1.0 - saturation * fraction);
        let rising = value * (1.0 - saturation * (1.0 - fraction));
        let channels = match hue as u8 {
            0 => [value, rising, low],
            1 => [falling, value, low],
            2 => [low, value, rising],
            3 => [low, falling, value],
            4 => [rising, low, value],
            _ => [value, low, falling],
        };
        channels.map(|channel| (channel * 255.0).round() as u8)
    }
}

fn read_underwear(source: &str) -> (u32, Vec<Underwear>) {
    let mut base_chance = 0;
    let mut entries = Vec::new();
    for line in source.lines().map(str::trim) {
        let Some((key, value)) = line
            .strip_prefix("UnderwearDefinition.")
            .and_then(|line| line.split_once('='))
        else {
            continue;
        };
        if key.trim() == "baseChance" {
            base_chance = value
                .trim()
                .split(';')
                .next()
                .and_then(|value| value.parse().ok())
                .unwrap_or_default();
            continue;
        }
        let Some(entry) = table_after(source, &format!("UnderwearDefinition.{key}=")) else {
            continue;
        };
        let (Some(bottom), Some(weight)) = (entry.string("bottom"), entry.number("chanceToSpawn"))
        else {
            continue;
        };
        let tops = entry
            .table("top")
            .into_iter()
            .flat_map(|table| &table.array)
            .filter_map(|value| {
                let Value::Table(top) = value else {
                    return None;
                };
                Some((top.string("name")?.to_owned(), top.number("chance")? as u32))
            })
            .collect();
        entries.push(Underwear {
            female: entry.string("gender") == Some("female"),
            weight: weight as u32,
            bottom: bottom.to_owned(),
            tops,
        });
    }
    (base_chance, entries)
}

fn weighted_pick<T>(
    entries: impl Iterator<Item = (T, u32)> + Clone,
    rng: &mut OutfitRng,
) -> Option<T> {
    let total = entries.clone().map(|(_, weight)| weight as usize).sum();
    let mut roll = rng.below(total);
    for (entry, weight) in entries {
        if roll < weight as usize {
            return Some(entry);
        }
        roll -= weight as usize;
    }
    None
}

fn read_hair_rolls(source: &str) -> HashMap<String, HairRolls> {
    let mut outfits = HashMap::new();
    let mut name = "";
    let mut rolls = HairRolls::default();
    for line in source.lines().map(str::trim) {
        if line.starts_with("table.insert(HairOutfitDefinitions.haircutOutfitDefinition,") {
            if !name.is_empty() {
                outfits
                    .entry(name.to_owned())
                    .or_insert(std::mem::take(&mut rolls));
            }
            name = "";
            continue;
        }
        let Some((key, value)) = line
            .strip_prefix("cat.")
            .and_then(|line| line.split_once('='))
        else {
            continue;
        };
        let Some(value) = value.split('"').nth(1) else {
            continue;
        };
        match key.trim() {
            "outfit" => name = value,
            "haircutColor" => rolls.color = value.to_owned(),
            "haircut" => rolls.general = value.to_owned(),
            "femaleHaircut" => rolls.female = value.to_owned(),
            "maleHaircut" => rolls.male = value.to_owned(),
            "beard" => rolls.beard = value.to_owned(),
            _ => {}
        }
    }
    outfits
}

fn roll_hair_override<'a>(rng: &mut OutfitRng, weights: &'a str) -> Option<&'a str> {
    let mut draw = rng.unit() * 100.0;
    for (name, weight) in weights
        .split(';')
        .filter_map(|entry| entry.rsplit_once(':'))
    {
        draw -= weight.trim().parse::<f32>().unwrap_or_default();
        if draw < 0.0 {
            return Some(name.trim());
        }
    }
    None
}

fn read_hair_restrictions(source: &str) -> HashMap<String, HairRestriction> {
    let mut restrictions = HashMap::new();
    let mut name = None;
    let mut restriction = HairRestriction::default();
    for line in source.lines().map(str::trim) {
        if line.starts_with("table.insert(HairOutfitDefinitions.haircutDefinition,") {
            if let Some(name) = name.take() {
                restrictions.insert(name, std::mem::take(&mut restriction));
            }
        } else if let Some((key, value)) = line.strip_prefix("cat.").and_then(|s| s.split_once('='))
        {
            let value = value.trim();
            match key.trim() {
                "name" => name = value.split('"').nth(1).map(str::to_owned),
                "minWorldAge" => {
                    restriction.min_age = value.trim_end_matches(';').parse().unwrap_or_default();
                }
                "onlyFor" => {
                    restriction.only_for = value
                        .split('"')
                        .nth(1)
                        .into_iter()
                        .flat_map(|list| list.split(','))
                        .map(|name| name.trim().to_owned())
                        .collect();
                }
                _ => {}
            }
        }
    }
    restrictions
}

fn rgb(source: &str) -> Option<[u8; 3]> {
    let mut components = source.split(',');
    let mut color = [0; 3];
    for channel in &mut color {
        let value = components.next()?.trim();
        let unit = if let Some((numerator, denominator)) = value.split_once('/') {
            numerator.trim().parse::<f32>().ok()? / denominator.trim().parse::<f32>().ok()?
        } else {
            value.parse::<f32>().ok()?
        };
        if !unit.is_finite() {
            return None;
        }
        *channel = (unit * 255.0) as u8;
    }
    Some(color)
}

fn roll_hair_style<'a>(
    styles: &[&'a str],
    registry: Option<&'a HairStyles>,
    weights: &'a str,
    rng: &mut OutfitRng,
) -> Option<&'a str> {
    let initial = rng.pick_index(styles.len()).map(|index| styles[index]);
    let chosen = if weights.is_empty() {
        initial
    } else {
        match roll_hair_override(rng, weights) {
            Some("null") => Some(""),
            Some(name) if !name.eq_ignore_ascii_case("random") => {
                if registry
                    .is_none_or(|styles| styles.registered.is_empty() || styles.contains(name))
                {
                    Some(name)
                } else {
                    initial
                }
            }
            _ => rng.pick_index(styles.len()).map(|index| styles[index]),
        }
    };
    chosen.or_else(|| registry.and_then(HairStyles::fallback))
}

fn decal_group(
    group: &str,
    groups: &HashMap<&str, &str>,
    remaining: usize,
    values: &mut Vec<String>,
) {
    if let Some(xml) = groups.get(group).filter(|_| remaining > 0) {
        values.extend(
            blocks(xml, "decal")
                .into_iter()
                .map(|value| value.trim().to_owned()),
        );
        for child in blocks(xml, "group") {
            decal_group(child.trim(), groups, remaining - 1, values);
        }
    }
}

impl OutfitItems {
    /// Read the install's outfits; an install without them gives an empty set (nothing worn).
    pub fn load(media: &Path) -> Self {
        let read = |path: std::path::PathBuf| {
            std::fs::read_to_string(path)
                .map(|text| text.trim_start_matches('\u{feff}').to_owned())
                .unwrap_or_default()
        };
        let outfits = read(media.join("clothing").join("clothing.xml"));
        let table = read(media.join("fileGuidTable.xml"));
        let mut items = Self::parse(&outfits, &table);
        let clothing_dir = media.join("clothing").join("clothingItems");
        items.assets.retain(|stem, asset| {
            let xml = read(clothing_dir.join(format!("{stem}.xml")));
            *asset = ClothingAsset::parse(&xml);
            !xml.is_empty()
        });
        let lua = media.join("lua").join("shared").join("Definitions");
        (items.underwear_chance, items.underwear) =
            read_underwear(&read(lua.join("UnderwearDefinition.lua")));
        let decals = read(media.join("clothing").join("clothingDecals.xml"));
        let groups: HashMap<_, _> = blocks(&decals, "group")
            .into_iter()
            .filter_map(|xml| Some((first(xml, "name")?, xml)))
            .collect();
        for name in groups.keys() {
            let mut values = Vec::new();
            decal_group(name, &groups, groups.len(), &mut values);
            items.decals.insert((*name).to_owned(), values);
        }
        let defaults = read(lua.join("DefaultClothing.lua"));
        for group in ["Pants", "TShirt", "TShirtDecal", "Vest"] {
            if let Some(table) = table_after(&defaults, &format!("DefaultClothing.{group} =")) {
                let choices = |key| {
                    table
                        .table(key)
                        .into_iter()
                        .flat_map(|data| &data.array)
                        .filter_map(|value| match value {
                            Value::Str(name) => Some(name.clone()),
                            _ => None,
                        })
                        .collect()
                };
                items.layers.insert(
                    group.to_owned(),
                    DefaultLayer {
                        texture: choices("texture"),
                        hue: choices("hue"),
                        tint: choices("tint"),
                    },
                );
            }
        }
        items.wounds = items
            .assets
            .keys()
            .filter(|name| name.starts_with("ZedDmg_"))
            .cloned()
            .collect();
        items.wounds.sort_unstable();
        let hair_definitions = read(lua.join("HairOutfitDefinitions.lua"));
        items.hair_rolls = read_hair_rolls(&hair_definitions);
        items.hair_restrictions = read_hair_restrictions(&hair_definitions);
        items.attachments =
            attachments::Definitions::parse(&read(lua.join("AttachedWeaponDefinitions.lua")));
        let styles = media.join("hairStyles");
        let hair = read(styles.join("hairStyles.xml"));
        let beards = read(styles.join("beardStyles.xml"));
        items.hair_models = HairModels {
            female: HairStyles::parse(&hair, "female"),
            male: HairStyles::parse(&hair, "male"),
            beard: HairStyles::parse(&beards, "style"),
        };
        items.beards = items.hair_models.beard.random.clone();
        if !items.beards.is_empty() {
            items.beards.insert(0, String::new());
        }
        items.hair_colors = read(media.join("lua/shared/NPCs/MainCreationMethods.lua"))
            .lines()
            .filter_map(|line| {
                line.trim()
                    .strip_prefix("SurvivorDesc.addHairColor(ColorInfo.new(")
                    .and_then(|components| components.split_once(')'))
                    .and_then(|(components, _)| rgb(components))
            })
            .collect();
        items
    }

    pub fn parse(clothing_xml: &str, guid_table_xml: &str) -> Self {
        let mut stems = HashMap::new();
        for file in blocks(guid_table_xml, "files") {
            let (Some(path), Some(guid)) = (first(file, "path"), first(file, "guid")) else {
                continue;
            };
            let stem = path
                .rsplit(['/', '\\'])
                .next()
                .unwrap_or(path)
                .trim_end_matches(".xml");
            if path.contains("clothingItems/") || path.contains("clothingItems\\") {
                stems.insert(guid.to_owned(), stem.to_owned());
            }
        }
        Self {
            female: parse_outfits(clothing_xml, "m_FemaleOutfits"),
            male: parse_outfits(clothing_xml, "m_MaleOutfits"),
            assets: stems
                .values()
                .map(|stem| (stem.clone(), ClothingAsset::default()))
                .collect(),
            stems,
            ..Self::default()
        }
    }

    pub fn outfit_count(&self) -> (usize, usize) {
        (self.female.len(), self.male.len())
    }

    /// The items explicitly listed by the outfit, without its separately chosen underwear.
    #[cfg(test)]
    fn worn_stems(&self, outfit: &str, female: bool, seed: u64) -> Vec<String> {
        let mut rng = OutfitRng::new(seed);
        self.references(outfit, female)
            .iter()
            .filter_map(|item| self.roll_reference(item, &mut rng).1)
            .map(|garment| garment.stem)
            .collect()
    }

    #[cfg(test)]
    fn references(&self, outfit: &str, female: bool) -> &[Reference] {
        self.outfit(outfit, female)
            .map_or(&[], |outfit| &outfit.items)
    }

    fn outfit(&self, outfit: &str, female: bool) -> Option<&Outfit> {
        let list = if female { &self.female } else { &self.male };
        list.get(outfit)
    }

    fn roll_reference<'a>(
        &self,
        item: &'a Reference,
        rng: &mut OutfitRng,
    ) -> (&'a str, Option<OutfitGarment>) {
        let subs: Vec<_> = item
            .subs
            .iter()
            .map(|child| self.roll_reference(child, rng).0)
            .collect();
        let pick = if subs.is_empty() {
            0
        } else {
            rng.below(subs.len() + 1)
        };
        let guid = if pick == 0 {
            &item.guid
        } else {
            subs[pick - 1]
        };
        let garment = self
            .stems
            .get(guid)
            .and_then(|stem| self.roll_asset(stem, item.probability, rng));
        (guid, garment)
    }

    /// Initialize a fresh item's visual from its installed clothing asset.
    pub(crate) fn item_visual(
        &self,
        info: &crate::inventory::ItemInfo,
        seed: u64,
        catalog: &ItemCatalog,
    ) -> Option<ItemVisual> {
        let stem = info.script.clothing_item.as_deref()?;
        let asset = self.assets.get(stem)?;
        let mut visual = self.roll_visual(stem, asset, &mut OutfitRng::for_clothing(seed, catalog));
        visual.full_type.clone_from(&info.full_type);
        Some(visual)
    }

    fn roll_asset(
        &self,
        stem: &str,
        probability: f32,
        rng: &mut OutfitRng,
    ) -> Option<OutfitGarment> {
        let asset = self.assets.get(stem)?;
        let selected = rng.unit() <= probability;
        let visual = self.roll_visual(stem, asset, rng);
        selected.then(|| OutfitGarment { stem: stem.to_owned(), visual })
    }

    fn roll_visual(&self, stem: &str, asset: &ClothingAsset, rng: &mut OutfitRng) -> ItemVisual {
        let hue = asset
            .random_hue
            .then(|| rng.below(200) as f32 / 100.0 - 1.0);
        let tint = if asset.random_tint {
            rng.tint()
        } else {
            [255; 3]
        };
        let base_texture = rng
            .pick_index(asset.bases)
            .and_then(|index| i8::try_from(index).ok());
        let texture_choice = rng
            .pick_index(asset.textures)
            .and_then(|index| i8::try_from(index).ok());
        let decal = self
            .decals
            .get(&asset.decal_group)
            .and_then(|group| Some(group.get(rng.pick_index(group.len())?)?.clone()));
        ItemVisual {
            clothing_item_name: stem.to_owned(),
            hue,
            tint: Some(tint),
            base_texture,
            texture_choice,
            decal,
            ..ItemVisual::default()
        }
    }

    fn roll_underwear(
        &self,
        female: bool,
        catalog: &ItemCatalog,
        rng: &mut OutfitRng,
    ) -> Vec<OutfitGarment> {
        if rng.below(100) > self.underwear_chance as usize {
            return Vec::new();
        }
        let choices = self.underwear.iter().filter(|entry| entry.female == female);
        let Some(picked) = weighted_pick(choices.map(|choice| (choice, choice.weight)), rng) else {
            return Vec::new();
        };
        let roll = |name: &str, rng: &mut OutfitRng| {
            let info = catalog.info(catalog.lookup(&format!("Base.{name}"))?)?;
            self.roll_asset(info.script.clothing_item.as_deref()?, 1.0, rng)
        };
        let bottom = roll(&picked.bottom, rng);
        let mut top = if picked.tops.is_empty() {
            None
        } else {
            weighted_pick(
                picked.tops.iter().map(|(name, weight)| (name, *weight)),
                rng,
            )
            .and_then(|name| roll(name, rng))
        };
        if let Some(top) = &mut top {
            let match_tint = rng.below(100) < 60;
            if let Some(bottom) = bottom.as_ref().filter(|_| match_tint) {
                top.visual.tint = bottom.visual.tint;
            }
        }
        bottom.into_iter().chain(top).collect()
    }

    fn roll_hair(&self, outfit: &str, female: bool, rng: &mut OutfitRng) -> OutfitHair {
        let palette_color = |rng: &mut OutfitRng| {
            let index = rng.below(self.hair_colors.len());
            self.hair_colors.get(index).copied()
        };
        let empty = HairRolls::default();
        let rolls = self.hair_rolls.get(outfit).unwrap_or(&empty);
        let initial_color = palette_color(rng);
        let color = if rolls.color.is_empty() {
            initial_color
        } else {
            roll_hair_override(rng, &rolls.color)
                .and_then(rgb)
                .or_else(|| palette_color(rng))
        };
        let mut roll_model = |registry: &HairStyles, weights: &str| {
            let styles = &registry.random;
            let options: Vec<_> = styles
                .iter()
                .filter(|style| {
                    self.hair_restrictions
                        .get(style.as_str())
                        .is_none_or(|rule| {
                            rule.min_age <= GameClock::START.nights_survived
                                && (rule.only_for.is_empty()
                                    || rule.only_for.iter().any(|name| name == outfit))
                        })
                })
                .map(String::as_str)
                .collect();
            let weights = if weights.is_empty() {
                rolls.general.as_str()
            } else {
                weights
            };
            roll_hair_style(&options, Some(registry), weights, rng).map(str::to_owned)
        };
        let female_model = roll_model(&self.hair_models.female, &rolls.female);
        let male_model = roll_model(&self.hair_models.male, &rolls.male);
        let beards: Vec<_> = self.beards.iter().map(String::as_str).collect();
        let beard = roll_hair_style(&beards, None, &rolls.beard, rng).map(str::to_owned);
        OutfitHair {
            color,
            model: if female { female_model } else { male_model },
            beard: if female { None } else { beard },
        }
    }

    fn default_garments(
        &self,
        outfit: &Outfit,
        references: &[OutfitGarment],
        rng: &mut OutfitRng,
    ) -> impl Iterator<Item = OutfitGarment> {
        rng.tint(); // Base top tint.
        rng.tint(); // Base pants tint.
        if rng.below(4) == 0 {
            rng.below(200); // Base pants hue.
        }
        rng.below(16); // The optional top roll is still consumed for a default top.
        let t_shirt = rng.below(2) == 0;
        let decal = rng.below(4) == 0;
        rng.pick_index(outfit.top_textures);
        rng.pick_index(outfit.pants_textures);

        let mut layer = |group: &str, hue: bool, tint: bool| {
            let layer = self.layers.get(group)?;
            let options = if hue {
                &layer.hue
            } else if tint {
                &layer.tint
            } else {
                &layer.texture
            };
            self.roll_asset(&options[rng.pick_index(options.len())?], 1.0, rng)
        };
        let pants = outfit
            .pants
            .then(|| layer("Pants", outfit.allow_pants_hue, outfit.allow_pants_tint))
            .flatten();
        let torso_visible = !references.iter().any(|garment| {
            // CharacterMask's Torso and its two subdivisions, Chest and Waist.
            self.assets[&garment.stem]
                .masks
                .iter()
                .any(|part| matches!(part, 1 | 12 | 13))
        });
        let top = if !outfit.top {
            None
        } else if !t_shirt {
            layer("Vest", false, outfit.allow_top_tint)
        } else if outfit.allow_decal && decal && torso_visible {
            layer("TShirtDecal", false, outfit.allow_top_tint)
        } else {
            layer("TShirt", false, outfit.allow_top_tint)
        };
        pants.into_iter().chain(top)
    }

    /// Rebuild the seeded outfit references with the same variant seed sent at join.
    pub fn garments(
        &self,
        outfit: &str,
        female: bool,
        seed: u64,
        no_hat: bool,
        catalog: &ItemCatalog,
    ) -> Vec<OutfitGarment> {
        self.dress(outfit, female, seed, no_hat, catalog)
            .map_or_else(Vec::new, |(appearance, _)| appearance.garments)
    }

    pub fn appearance(
        &self,
        outfit: &str,
        female: bool,
        seed: u64,
        no_hat: bool,
        catalog: &ItemCatalog,
        attachment_chance: u8,
    ) -> OutfitAppearance {
        self.roll_appearance(outfit, female, seed, no_hat, catalog, attachments::Rules {
            chance: attachment_chance, age_days: 0., filter: None,
        })
            .map_or_else(OutfitAppearance::default, |(appearance, _)| appearance)
    }

    pub fn live_appearance(
        &self,
        (outfit, female, seed): (&str, bool, u64),
        inventory: &crate::inventory::Inventory,
        sandbox: &crate::population::Sandbox,
        age_days: f32,
        general_rng: &mut crate::loot::Rng,
    ) -> OutfitAppearance {
        let catalog = inventory.catalog();
        let Some((mut appearance, mut rng)) = self.roll_appearance(
            outfit,
            female,
            seed,
            false,
            catalog,
            attachments::Rules {
                chance: sandbox.chance_of_attached_weapon,
                age_days,
                filter: sandbox.remove_zombie_loot.then_some(inventory),
            },
        ) else {
            return OutfitAppearance::default();
        };
        let wounds: Vec<_> = self
            .wounds
            .iter()
            .filter(|name| catalog.by_clothing_item(name).is_some())
            .map(String::as_str)
            .collect();
        for garment in &mut appearance.garments {
            if let Some(info) = catalog.by_clothing_item(&garment.stem) {
                garment.visual.full_type.clone_from(&info.full_type);
            }
        }
        appearance.garments.sort_by_key(|garment| {
            catalog
                .by_clothing_item(&garment.stem)
                .and_then(|item| {
                    item.script
                        .body_location
                        .as_deref()
                        .or(item.script.can_be_equipped.as_deref())
                })
                .and_then(|slot| catalog.body_locations().order(slot))
        });
        appearance.spawn_wear(
            sandbox.clothing_degradation,
            age_days,
            catalog,
            &wounds,
            &mut rng,
            general_rng,
        );
        appearance
    }

    fn roll_appearance(
        &self,
        outfit: &str,
        female: bool,
        seed: u64,
        no_hat: bool,
        catalog: &ItemCatalog,
        rules: attachments::Rules<'_>,
    ) -> Option<(OutfitAppearance, OutfitRng)> {
        let (mut appearance, mut rng) = self.dress(outfit, female, seed, no_hat, catalog)?;
        rng.below(100); // The client chooses the rot stage before selecting its skin texture.
        rng.below(4);
        self.roll_attachments(
            outfit,
            rules,
            catalog,
            &mut appearance,
            &mut rng,
        );
        Some((appearance, rng))
    }

    /// IsoMannequin calls HumanVisual.dressInNamedOutfit directly. It
    /// doesn't run the separate underwear selection for zombie spawns.
    pub fn mannequin_garments(
        &self,
        outfit: &str,
        female: bool,
        seed: u64,
        catalog: &ItemCatalog,
    ) -> Option<Vec<OutfitGarment>> {
        self.dress_visual(outfit, female, seed, false, catalog, false)
            .map(|(appearance, _)| appearance.garments)
    }

    fn dress(
        &self,
        outfit: &str,
        female: bool,
        seed: u64,
        no_hat: bool,
        catalog: &ItemCatalog,
    ) -> Option<(OutfitAppearance, OutfitRng)> {
        self.dress_visual(outfit, female, seed, no_hat, catalog, true)
    }

    fn dress_visual(
        &self,
        outfit: &str,
        female: bool,
        seed: u64,
        no_hat: bool,
        catalog: &ItemCatalog,
        zombie: bool,
    ) -> Option<(OutfitAppearance, OutfitRng)> {
        let definition = self.outfit(outfit, female)?;
        let mut rng = OutfitRng::for_clothing(seed, catalog);
        let mut garments = if zombie {
            self.roll_underwear(female, catalog, &mut rng)
        } else {
            Vec::new()
        };
        let references = definition
            .items
            .iter()
            .filter_map(|item| self.roll_reference(item, &mut rng).1)
            .collect::<Vec<_>>();
        let hair = self.roll_hair(outfit, female, &mut rng);
        garments.extend(self.default_garments(definition, &references, &mut rng));
        for garment in references {
            let asset = &self.assets[&garment.stem];
            for guid in &asset.spawn_with {
                let paired = self
                    .stems
                    .get(guid)
                    .and_then(|stem| self.roll_asset(stem, 1.0, &mut rng));
                if let Some(mut paired) = paired {
                    paired.visual.tint = garment.visual.tint;
                    paired.visual.hue = garment.visual.hue;
                    paired.visual.base_texture = garment.visual.base_texture;
                    paired.visual.texture_choice = garment.visual.texture_choice;
                    if garment.visual.decal.is_some() {
                        paired.visual.decal.clone_from(&garment.visual.decal);
                    }
                    garments.push(paired);
                }
            }
            garments.push(garment);
        }
        if no_hat {
            garments.retain(|garment| {
                catalog
                    .by_clothing_item(&garment.stem)
                    .is_none_or(|item| item.script.chance_to_fall <= 0)
            });
        }
        Some((
            OutfitAppearance {
                marks: HumanVisualMarks::default(),
                garments,
                hair,
                attachments: Vec::new(),
            },
            rng,
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const CLOTHING: &str = "<outfitManager>\
        <m_FemaleOutfits><m_Name>Agent</m_Name><m_items><probability>0.0</probability>\
        <itemGUID>g-never</itemGUID></m_items>\
        <m_items><itemGUID>g-socks</itemGUID></m_items>\
        <m_items><itemGUID>g-shirt</itemGUID><subItems><itemGUID>g-short</itemGUID></subItems></m_items>\
        </m_FemaleOutfits>\
        <m_MaleOutfits><m_Name>Agent</m_Name><m_items><itemGUID>g-male</itemGUID></m_items></m_MaleOutfits>\
        </outfitManager>";
    const TABLE: &str = "<fileGuidTable>\
        <files><path>media/clothing/clothingItems/Socks_Ankle.xml</path><guid>g-socks</guid></files>\
        <files><path>media/clothing/clothingItems/Shirt_White.xml</path><guid>g-shirt</guid></files>\
        <files><path>media/clothing/clothingItems/Shirt_White_Short.xml</path><guid>g-short</guid></files>\
        <files><path>media/clothing/clothingItems/Never.xml</path><guid>g-never</guid></files>\
        <files><path>media/clothing/clothingItems/Male.xml</path><guid>g-male</guid></files>\
        </fileGuidTable>";

    #[test]
    fn an_outfit_has_its_always_items_and_one_of_each_alternative() {
        let outfits = OutfitItems::parse(CLOTHING, TABLE);
        assert_eq!(outfits.outfit_count(), (1, 1));
        let mut shirts = std::collections::HashSet::new();
        for seed in 0..200 {
            let worn = outfits.worn_stems("Agent", true, seed);
            assert!(worn.contains(&"Socks_Ankle".to_owned()));
            assert!(
                !worn.contains(&"Never".to_owned()),
                "probability 0 is never worn"
            );
            let shirt: Vec<_> = worn.iter().filter(|s| s.starts_with("Shirt")).collect();
            assert_eq!(shirt.len(), 1, "one of the item and its alternatives");
            shirts.insert(shirt[0].clone());
        }
        assert_eq!(
            shirts.len(),
            2,
            "both the shirt and its alternative turn up"
        );
        assert_eq!(outfits.worn_stems("Agent", false, 1), ["Male"]);
        assert!(outfits.worn_stems("Nobody", true, 1).is_empty());
    }

    #[test]
    fn no_black_clothes_changes_only_new_random_tints_in_the_configured_world() {
        use crate::population::Sandbox;

        let media = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
        let data = crate::GameData::load(&media, "Muldraugh, KY").unwrap();
        let mut inventory = data.inventory(Box::new(nec_persist::MemoryStore::new()), 19);
        let shirt = data.items.lookup("Base.Tshirt_WhiteTINT").unwrap();
        let tint = |catalog: &ItemCatalog, seed: u64| {
            catalog
                .build(shirt, 11, seed)
                .unwrap()
                .visual()
                .unwrap()
                .tint
                .unwrap()
        };
        let brightness = |tint: [u8; 3]| *tint.iter().max().unwrap();
        let default = Sandbox::default();
        assert!(default.no_black_clothes);
        inventory.configure_loot(&default, true);
        let original = inventory.catalog().build(shirt, 11, 12).unwrap();
        let saved = original.visual().unwrap().tint.unwrap();
        let file = Sandbox::parse("NoBlackClothes = false,");
        let changed = default
            .clone()
            .with_options(&[("NoBlackClothes".into(), "false".into())].into());
        assert!(!file.no_black_clothes && !changed.no_black_clothes);
        assert!(
            !file
                .overridden_by("NoBlackClothes = bogus,")
                .no_black_clothes
        );
        inventory.configure_loot(&changed, false);
        assert_eq!(original.visual().unwrap().tint, Some(saved));
        let mut dark = 0;
        for seed in 0..1024 {
            let normal = brightness(tint(&data.items, seed));
            let allowed = brightness(tint(inventory.catalog(), seed));
            assert!((51..=230).contains(&normal));
            assert!((26..=normal).contains(&allowed));
            dark += usize::from(allowed < 51);

            let mut rng = OutfitRng::for_clothing(seed, inventory.catalog());
            let mut control = OutfitRng::new(seed);
            rng.resume_after_item_creation();
            control.resume_after_item_creation();
            control.unit(); // Hue
            control.unit(); // Saturation
            let value = 0.1 + (0.9 - 0.1) * control.unit();
            assert_eq!(brightness(rng.tint()), (255.0 * value).round() as u8);
            assert_eq!(rng.next(), control.next());
        }
        assert!((80..=180).contains(&dark), "{dark}");
        inventory.configure_loot(&default, false);
        assert_eq!(tint(inventory.catalog(), 12), saved);
    }

    #[test]
    fn the_same_seed_makes_the_same_picks() {
        let outfits = OutfitItems::parse(CLOTHING, TABLE);
        assert_eq!(
            outfits.worn_stems("Agent", true, 9),
            outfits.worn_stems("Agent", true, 9)
        );
    }

    #[test]
    fn installed_classy_hair_falls_back_without_changing_outfit_rng() {
        let media = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
        let data = crate::GameData::load(&media, "Muldraugh, KY").unwrap();
        let outfits = &data.outfit_items;
        let mut old_outfits = outfits.as_ref().clone();
        old_outfits.hair_models.male.registered.clear();

        // World variant 22 from the stock-client reproduction (M5 closeout).
        let seed = 975_841_253_704_152_073;
        let (before, mut before_rng) = old_outfits
            .dress("Classy", false, seed, false, &data.items)
            .unwrap();
        assert_eq!(before.hair.model.as_deref(), Some("ShortCurly"));
        let (after, mut after_rng) = outfits
            .dress("Classy", false, seed, false, &data.items)
            .unwrap();
        let model = after.hair.model.as_deref().unwrap();
        assert_ne!(model, "ShortCurly");
        assert!(outfits.hair_models.male.contains(model));
        assert_eq!(before.hair.color, after.hair.color);
        assert_eq!(before.hair.beard, after.hair.beard);
        assert_eq!(before_rng.next(), after_rng.next());
        assert_eq!(before.garments.len(), after.garments.len());
        for (previous, current) in before.garments.iter().zip(&after.garments) {
            assert_eq!(previous.stem, current.stem);
            assert_eq!(previous.visual, current.visual);
        }

        let models = &outfits.hair_models;
        assert!(!models
            .male
            .random
            .iter()
            .any(|name| name == "HatLongBraided"));
        for (female, name) in [
            (true, "ShortCurly"),
            (true, "sHoRtCuRlY"),
            (false, "HatLongBraided"),
            (false, "Bald"),
            (false, ""),
        ] {
            let styles = if female { &models.female } else { &models.male };
            let weights = format!("{name}:100");
            let mut rng = OutfitRng::new(seed);
            assert_eq!(
                roll_hair_style(&[], Some(styles), &weights, &mut rng),
                Some(name)
            );
            assert_eq!(models.saved_replacement(female, Some(name)), None);
        }
        assert_eq!(models.saved_replacement(false, None), Some("Bald"));
        assert_eq!(
            HairModels::default().saved_replacement(false, Some("ShortCurly")),
            None
        );
    }

    #[test]
    fn legacy_zombie_hair_is_resolved_in_chunk_after_sqlite_reopen() {
        use nec_persist::{CorpseSquare, Key, SqliteStore};
        use nec_proto::item::ItemContainerData;
        use nec_proto::lifecycle::{visual_with_marks, DeadBody, DEAD_BODY_TYPE};

        let media = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
        let data = crate::GameData::load(&media, "Muldraugh, KY").unwrap();
        let unique = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let path = std::env::temp_dir().join(format!("necrod-m5-hair-{unique}.db"));
        let mut inventory = data.inventory(Box::new(SqliteStore::open(&path).unwrap()), 42);
        let square = CorpseSquare {
            x: 12,
            y: 10,
            z: 0,
            index: 0,
        };
        let mut loot = ItemContainerData::new("inventorymale", 12);
        for (name, id) in [
            ("Base.Tshirt_DefaultTEXTURE_TINT", 8_000_001),
            ("Base.Log", 8_000_002),
        ] {
            let registry = data.items.lookup(name).unwrap();
            loot.items.push(data.items.build(registry, id, 42).unwrap());
        }
        let mut marks = HumanVisualMarks::default();
        marks.skin[0][2] = 200;
        marks.skin[1][6] = 30;
        marks.skin[2][0] = 255;
        marks.overlays.push(ItemVisual {
            full_type: "Base.ZedDmg_HEAD_Bullet".to_owned(),
            clothing_item_name: "ZedDmg_HEAD_Bullet".to_owned(),
            ..ItemVisual::default()
        });
        let mut hair = OutfitHair {
            color: Some([119, 112, 119]),
            model: Some("ShortCurly".to_owned()),
            beard: Some("Chops".to_owned()),
        };
        let original = visual_with_marks(0, &hair, &marks);
        let mut body = DeadBody {
            position: [12.3, 10.5, 0.0],
            female: false,
            was_zombie: true,
            descriptor: None,
            persistent_outfit_id: 0x001e_0016,
            visual: &original,
            object_id: (0, DEAD_BODY_TYPE),
            container_id: 42,
            inventory: &loot,
            worn: &[("base:shirt".to_owned(), 0)],
            attached: &[("Belt Left".to_owned(), 1)],
            fall_on_front: false,
            angle: 0.4,
            death_time: 10.0,
            reanimate_time: -1.0,
        };
        inventory.add_corpse(square, &body, None).unwrap();
        let saved_appearance = body.encode_appearance();
        let saved_items = loot.encode();
        hair.model = Some("Bald".to_owned());
        let repaired = visual_with_marks(0, &hair, &marks);
        body.visual = &repaired;
        let expected = body.encode();

        hair.model = Some("HatLongBraided".to_owned());
        let neighbor = visual_with_marks(0, &hair, &marks);
        let empty = ItemContainerData::new("inventorymale", 12);
        let neighbor_body = DeadBody {
            object_id: (1, DEAD_BODY_TYPE),
            container_id: 43,
            inventory: &empty,
            visual: &neighbor,
            worn: &[],
            attached: &[],
            ..body
        };
        let next_square = CorpseSquare { index: 1, ..square };
        inventory
            .add_corpse(next_square, &neighbor_body, None)
            .unwrap();
        let expected_chunk = [((4, 2, 0), vec![expected, neighbor_body.encode()])];
        drop(inventory);

        for _ in 0..2 {
            let reopened = data.inventory(Box::new(SqliteStore::open(&path).unwrap()), 42);
            assert_eq!(reopened.corpses_in_chunk(1, 1), expected_chunk);
            assert_eq!(
                reopened
                    .store()
                    .get(&Key::CorpseAppearance(square))
                    .unwrap(),
                saved_appearance
            );
            assert_eq!(
                reopened.store().get(&Key::CorpseInventory(square)).unwrap(),
                saved_items
            );
        }
        std::fs::remove_file(path).unwrap();
    }
}
