//! Install content the item builders read (`M4-PERSISTENCE.md` 6e, "The rule that
//! splits code from content"): the tile properties a moveable is looked up by, the
//! map ids a map picks from, the channels a radio's presets are drawn from, and
//! the rules for wearing clothes. The server loads them from `media` at startup.

use std::collections::{HashMap, HashSet};

use nec_world::MoveableTile;

/// One `ChannelEntry` of `media/radio/RadioData.xml`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RadioChannel {
    pub name: String,
    /// `Radio`, `Television`, `Amateur`, `Military`, ...
    pub category: String,
    pub frequency: i32,
}

/// What the item builders need from the install.
#[derive(Debug, Clone, Default)]
pub struct ItemContent {
    /// The moveable tiles the item scripts' `WorldObjectSprite` names refer to, by
    /// sprite name. A name that is not here is not a moveable sprite.
    pub moveables: HashMap<String, MoveableTile>,
    /// Sprite used by the stock crafted scarecrow's mannequin settings.
    pub scarecrow_sprite: Option<i32>,
    /// The keys of `LootMaps.Init`, in file order.
    pub map_ids: Vec<String>,
    /// Every radio channel, in file order.
    pub channels: Vec<RadioChannel>,
    /// The human clothing slots and wear rules from `BodyLocations.lua`.
    pub body_locations: BodyLocations,
    /// English display names used by stock's item stats packets.
    pub item_names: HashMap<String, String>,
    pub makeup: HashMap<String, Vec<String>>,
    pub evolved_names: HashMap<String, String>,
    pub recipe_names: HashMap<String, String>,
    pub stash_text: HashMap<String, String>,
    pub context_menu: HashMap<String, String>,
    /// Stock Tooltip_* templates the crafting callbacks format (%1 is the argument).
    pub tooltips: HashMap<String, String>,
    pub literature_title_format: Option<String>,
    pub reading_feedback: ReadingFeedback,
    pub skill_labels: HashMap<String, String>,
    pub subject_books: crate::subject_books::Titles,
    pub magazine_labels: HashMap<String, String>,
}

/// ISReadABook.doHaloText chooses a server-localized line before replication.
#[derive(Debug, Clone, Default)]
pub struct ReadingFeedback {
    advanced: [String; 3],
    obsolete: [String; 2],
}

impl ReadingFeedback {
    pub(crate) fn load(ui: &mut HashMap<String, String>) -> Self {
        let mut line = |suffix: &str| {
            let key = format!("IGUI_PlayerText_{suffix}");
            ui.remove(&key).unwrap_or(key)
        };
        Self {
            advanced: ["DontGet", "TooComplicated", "DontUnderstand"].map(&mut line),
            obsolete: ["KnowSkill", "BookObsolete"].map(line),
        }
    }

    pub fn choose(&self, too_advanced: bool, rng: &mut crate::loot::Rng) -> &str {
        let lines: &[String] = if too_advanced { &self.advanced } else { &self.obsolete };
        &lines[rng.below(lines.len() as u32) as usize]
    }
}

#[derive(Debug, Clone, Default)]
pub struct BodyLocations {
    order: HashMap<String, usize>,
    exclusive: HashMap<String, HashSet<String>>,
    multi_item: HashSet<String>,
}

impl BodyLocations {
    pub fn parse(lua: &str) -> Self {
        let mut locations = Self::default();
        for line in lua.lines() {
            let Some((method, rest)) = line.trim_start().split_once('(') else {
                continue;
            };
            let Some((args, _)) = rest.split_once(')') else {
                continue;
            };
            let mut args = args.split(',').map(str::trim);
            let Some(slot) = args.next().and_then(slot_symbol) else {
                continue;
            };
            match method {
                "group:getOrCreateLocation" => {
                    let next = locations.order.len();
                    locations.order.entry(slot).or_insert(next);
                }
                "group:setExclusive" => {
                    if let Some(other) = args.next().and_then(slot_symbol) {
                        locations
                            .exclusive
                            .entry(slot.clone())
                            .or_default()
                            .insert(other.clone());
                        locations.exclusive.entry(other).or_default().insert(slot);
                    }
                }
                "group:setMultiItem" => match args.next() {
                    Some("true") => {
                        locations.multi_item.insert(slot);
                    }
                    Some("false") => {
                        locations.multi_item.remove(&slot);
                    }
                    _ => {}
                },
                _ => {}
            }
        }
        locations
    }

    /// Whether putting on an item at `new` takes off an item at `worn`.
    pub fn replaces(&self, new: &str, worn: &str) -> bool {
        let (Some(new_slot), Some(worn_slot)) = (base_slot(new), base_slot(worn)) else {
            return new == worn;
        };
        if new == worn || (new_slot == worn_slot && self.order.contains_key(&new_slot)) {
            return !self.multi_item.contains(&new_slot);
        }
        self.exclusive
            .get(&new_slot)
            .is_some_and(|slots| slots.contains(&worn_slot))
    }

    pub fn order(&self, location: &str) -> Option<usize> {
        self.order.get(&base_slot(location)?).copied()
    }
}

fn slot_symbol(arg: &str) -> Option<String> {
    arg.strip_prefix("ItemBodyLocation.").map(slot_key)
}

fn base_slot(location: &str) -> Option<String> {
    let name = location.strip_prefix("base:").unwrap_or(location);
    // Old saves can contain a bare location. Other namespaces keep their own slots.
    (!name.contains(':')).then(|| slot_key(name))
}

fn slot_key(name: &str) -> String {
    // Lua symbols and the registered slot names can use different underscores.
    name.chars()
        .filter(|&c| c != '_')
        .map(|c| c.to_ascii_lowercase())
        .collect()
}

/// The map ids of `media/lua/client/ISUI/Maps/ISMapDefinitions.lua`: every
/// `LootMaps.Init.<MapId> = ...` assignment, in file order, once each.
pub fn parse_map_ids(lua: &str) -> Vec<String> {
    const PREFIX: &str = "LootMaps.Init.";
    let mut ids: Vec<String> = Vec::new();
    for line in lua.lines() {
        let line = line.trim_start();
        let Some(rest) = line.strip_prefix(PREFIX) else {
            continue;
        };
        let id: String = rest
            .chars()
            .take_while(|c| c.is_ascii_alphanumeric() || *c == '_')
            .collect();
        let after = rest[id.len()..].trim_start();
        if !id.is_empty() && after.starts_with('=') && !ids.contains(&id) {
            ids.push(id);
        }
    }
    ids
}

/// The `ChannelEntry` rows of `media/radio/RadioData.xml`. An entry needs a
/// `name`, a `cat` and a numeric `freq`; one without them is skipped.
pub fn parse_radio_channels(xml: &str) -> Vec<RadioChannel> {
    let mut channels = Vec::new();
    let mut rest = xml;
    while let Some(start) = rest.find("<ChannelEntry") {
        rest = &rest[start + "<ChannelEntry".len()..];
        let end = rest.find('>').unwrap_or(rest.len());
        let tag = &rest[..end];
        if let (Some(name), Some(category), Some(frequency)) = (
            attribute(tag, "name"),
            attribute(tag, "cat"),
            attribute(tag, "freq").and_then(|value| value.trim().parse().ok()),
        ) {
            channels.push(RadioChannel {
                name: name.to_owned(),
                category: category.to_owned(),
                frequency,
            });
        }
        rest = &rest[end..];
    }
    channels
}

/// The value of `name="..."` inside one tag's text.
fn attribute<'a>(tag: &'a str, name: &str) -> Option<&'a str> {
    let mut from = 0;
    while let Some(found) = tag[from..].find(name) {
        let at = from + found;
        let before_ok = tag[..at]
            .chars()
            .next_back()
            .is_none_or(|c| c.is_whitespace());
        let after = tag[at + name.len()..].trim_start();
        if before_ok {
            if let Some(value) = after.strip_prefix('=') {
                let value = value.trim_start();
                let quote = value.chars().next().filter(|c| *c == '"' || *c == '\'')?;
                let inner = &value[1..];
                return inner.find(quote).map(|close| &inner[..close]);
            }
        }
        from = at + name.len();
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn map_ids_are_the_assigned_keys_of_the_init_table_once_each() {
        let lua = "
LootMaps = {}
LootMaps.Init = {}
LootMaps.Init.Rosewood = function(mapUI)
    mapUI.x = 1
end
-- LootMaps.Init.Commented = function() end
  LootMaps.Init.Riverside = function(mapUI)
LootMaps.Init.Rosewood = function(mapUI)
LootMaps.Init.Callsite = LootMaps.Init.Riverside
LootMaps.InitOther.Nope = 1
LootMaps.Init.NotAssigned
";
        assert_eq!(
            parse_map_ids(lua),
            ["Rosewood", "Riverside", "Callsite"],
            "file order, a repeated key once, comments and non-assignments ignored"
        );
        assert!(parse_map_ids("").is_empty());
    }

    #[test]
    fn channel_entries_need_a_name_a_category_and_a_numeric_frequency() {
        let xml = r#"
<RadioData>
  <Channels>
    <ChannelEntry ID="1" name="Rosewood Radio" freq="91600" cat="Radio" uuid="x">
      <Scripts/>
    </ChannelEntry>
    <ChannelEntry cat='Television' freq='1' name='Knox TV'/>
    <ChannelEntry name="Broken" cat="Radio" freq="abc"/>
    <ChannelEntry name="NoCat" freq="5"/>
    <ChannelEntry name="Name" cat="Military" freq="108000"/>
  </Channels>
</RadioData>"#;
        let channels = parse_radio_channels(xml);
        assert_eq!(
            channels,
            vec![
                RadioChannel {
                    name: "Rosewood Radio".into(),
                    category: "Radio".into(),
                    frequency: 91_600
                },
                RadioChannel {
                    name: "Knox TV".into(),
                    category: "Television".into(),
                    frequency: 1
                },
                RadioChannel {
                    name: "Name".into(),
                    category: "Military".into(),
                    frequency: 108_000
                },
            ]
        );
    }

    #[test]
    fn an_attribute_is_matched_by_whole_name() {
        // `uname` is not `name`.
        assert_eq!(attribute(r#" uname="no" name="yes""#, "name"), Some("yes"));
        assert_eq!(attribute(r#" uname="no""#, "name"), None);
    }
}

pub(crate) fn makeup_definitions(lua: &str) -> HashMap<String, Vec<String>> {
    let mut result = HashMap::new();
    let mut appearance = None;
    let mut kinds = Vec::new();
    for line in lua.lines().map(str::trim) {
        if line.starts_with("makeup.item = ") {
            appearance = line.split('"').nth(1);
            kinds.clear();
        } else if line.starts_with("makeup.makeuptypes[") && line.ends_with("= true;") {
            if let Some(kind) = line.split('"').nth(1) {
                kinds.push(kind.to_owned());
            }
        } else if line == "table.insert(MakeUpDefinitions.makeup, makeup);" {
            if let Some(name) = appearance.take() {
                result.insert(name.to_owned(), std::mem::take(&mut kinds));
            }
        }
    }
    result
}
