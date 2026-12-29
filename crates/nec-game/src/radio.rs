//! Stock recorded media indexes and the station directory are distinct join messages.
mod schedule;
use crate::loot::Rng;
use nec_proto::services::{put_i32, put_utf};
pub use schedule::{Line, Schedule};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs, io,
    path::Path,
};

#[derive(Default)]
pub struct Radio {
    pub schedule: Schedule,
    pub recordings: std::sync::Arc<Recordings>,
    stations: BTreeMap<String, BTreeMap<i32, String>>,
}

impl Radio {
    pub fn load(
        media: &Path,
        seed: u64,
        recordings: std::sync::Arc<Recordings>,
    ) -> io::Result<Self> {
        let xml = fs::read_to_string(media.join("radio/RadioData.xml"))?;
        let document = roxmltree::Document::parse(&xml).map_err(io::Error::other)?;
        let mut stations = BTreeMap::<String, BTreeMap<i32, String>>::new();
        let mut occupied = BTreeSet::new();
        for row in document
            .descendants()
            .filter(|n| n.has_tag_name("ChannelEntry"))
        {
            let attr = |name| {
                row.attribute(name)
                    .ok_or_else(|| io::Error::other("missing radio channel attribute"))
            };
            let freq = attr("freq")?.parse::<i32>().map_err(io::Error::other)?;
            occupied.insert(freq);
            stations
                .entry(attr("cat")?.into())
                .or_default()
                .insert(freq, attr("name")?.into());
        }
        let dynamic = fs::read_to_string(media.join("lua/server/radio/ISDynamicRadio.lua"))?;
        let field = |key: &str| {
            dynamic
                .lines()
                .find_map(|line| line.trim().strip_prefix(key))
                .ok_or_else(|| io::Error::other("missing dynamic radio setting"))
        };
        let quoted =
            |key: &str| field(key).map(|s| s.split('"').next().unwrap_or_default().to_owned());
        let category = quoted("category = \"")?;
        let name = quoted("name = \"")?;
        let (lo, hi) = field("freq = {")?
            .split('}')
            .next()
            .unwrap_or_default()
            .split_once(',')
            .ok_or_else(|| io::Error::other("invalid dynamic radio range"))?;
        let bound = |v: &str| v.trim().parse::<i32>().map_err(io::Error::other);
        let available: Vec<_> = (bound(lo)?..bound(hi)?)
            .step_by(200)
            .filter(|f| !occupied.contains(f))
            .collect();
        if let Some(&freq) = available.get(Rng::new(seed).below(available.len() as u32) as usize) {
            stations.entry(category).or_default().insert(freq, name);
        }
        Ok(Self {
            schedule: Schedule::load(&document, media, seed)?,
            recordings,
            stations,
        })
    }

    pub fn index(&self) -> Vec<u8> {
        nec_proto::world_data::radio_data(self.recordings.entries.iter().map(|r| r.id.as_str()))
    }

    pub fn emergency(&self) -> Option<i32> {
        self.stations.get("Emergency")?.keys().next().copied()
    }

    pub fn directory(&self, silent: bool) -> Vec<u8> {
        let mut data = Vec::new();
        put_i32(&mut data, self.stations.len() as i32);
        for (category, channels) in &self.stations {
            put_utf(&mut data, category);
            put_i32(&mut data, channels.len() as i32);
            for (freq, name) in channels {
                put_i32(&mut data, *freq);
                put_utf(&mut data, name);
            }
        }
        data.push(silent as u8);
        data
    }
}

#[derive(Default, Debug, Clone)]
pub struct Recordings {
    entries: Vec<Recording>,
    skills: BTreeMap<String, String>,
}

#[derive(Debug, Clone)]
struct Recording {
    id: String,
    category: String,
    rarity: u8,
    lines: Vec<(String, String, u64)>,
}

impl Recordings {
    pub fn load(media: &Path) -> io::Result<Self> {
        let lua = fs::read_to_string(media.join("lua/shared/RecordedMedia/recorded_media.lua"))?;
        let text = crate::language::read(media, "Recorded_Media.json")?;
        let mut entries = Vec::new();
        for row in lua.split("RecMedia[\"").skip(1) {
            let Some((id, body)) = row.split_once("\"] = {") else {
                continue;
            };
            let field = |key: &str| {
                body.lines()
                    .find_map(|s| s.trim().strip_prefix(key))
                    .map(|s| s.trim_end_matches(',').trim_matches('"'))
                    .ok_or_else(|| io::Error::other("incomplete recorded media entry"))
            };
            let category = field("category = ")?.to_owned();
            let rarity = field("spawning = ")?.parse().map_err(io::Error::other)?;
            let lines = body
                .lines()
                .filter_map(|s| {
                    let key = s.split_once("text = \"")?.1.split('"').next()?;
                    let codes = s
                        .split_once("codes = \"")
                        .and_then(|(_, v)| v.split('"').next())
                        .unwrap_or_default();
                    let len = text
                        .get(key)
                        .map_or(key.len(), |v| v.encode_utf16().count());
                    Some((
                        key.to_owned(),
                        codes.to_owned(),
                        (len as u64 * 100).clamp(1500, 5000),
                    ))
                })
                .collect::<Vec<_>>();
            if lines.is_empty() {
                return Err(io::Error::other(format!("empty recording {id}")));
            }
            entries.push(Recording {
                id: id.into(),
                category,
                rarity,
                lines,
            });
        }
        entries.sort_by(|a, b| a.id.cmp(&b.id));
        if entries.is_empty()
            || entries.len() > i16::MAX as usize
            || entries.windows(2).any(|p| p[0].id == p[1].id)
        {
            return Err(io::Error::other("invalid recorded media index"));
        }
        let interactions =
            fs::read_to_string(media.join("lua/shared/RadioCom/ISRadioInteractions.lua"))?;
        let skills = interactions
            .lines()
            .filter_map(|s| {
                let (code, row) = s.trim().strip_prefix("Interactions.")?.split_once(" = ")?;
                let skill = row.split_once("Perks.")?.1.split(')').next()?;
                Some((code.to_string(), skill.to_string()))
            })
            .collect();
        Ok(Self { entries, skills })
    }

    pub fn item_type(&self, index: i16) -> Option<&'static str> {
        match self.entries.get(index as usize)?.category.as_str() {
            "CDs" => Some("Base.Disc_Retail"),
            "Retail-VHS" => Some("Base.VHS_Retail"),
            "Home-VHS" => Some("Base.VHS_Home"),
            _ => None,
        }
    }

    pub fn delay(&self, index: i16, line: usize) -> Option<u64> {
        Some(self.line(index, line)?.2)
    }

    pub fn line(&self, index: i16, line: usize) -> Option<&(String, String, u64)> {
        self.entries.get(index as usize)?.lines.get(line)
    }

    pub fn skill(&self, code: &str) -> Option<&str> {
        self.skills.get(code).map(String::as_str)
    }

    pub fn roll(&self, category: &str, rng: &mut Rng) -> Option<i16> {
        let roll = rng.below(1000);
        let rarity = if category == "Home-VHS" {
            if roll >= 200 {
                return None;
            }
            0
        } else if roll < 100 {
            2
        } else if roll < 400 {
            1
        } else {
            0
        };
        for r in [rarity, 0] {
            let matches = || {
                self.entries.iter().enumerate().filter(|(_, rec)| {
                    rec.category == category && (category == "Home-VHS" || rec.rarity == r)
                })
            };
            let n = matches().count();
            if n > 0 {
                return matches()
                    .nth(rng.below(n as u32) as usize)
                    .map(|(i, _)| i as i16);
            }
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn captured_stock_directory_and_sorted_media() {
        let media = crate::find_media_dir().unwrap();
        let data = Radio::load(&media, 17, Recordings::load(&media).unwrap().into()).unwrap();
        assert_eq!(data.index().len(), 13380);
        assert_eq!(data.recordings.entries.len(), 352);
        assert_eq!(
            data.recordings.entries.first().unwrap().id,
            "00a8b565-a566-44f3-b6d2-7a1ae2eafb0c"
        );
        assert_eq!(data.directory(false).len(), 436);
        assert_eq!(data.stations.len(), 5);
        let s = &data.schedule;
        assert!(s.at(203, false, 540).is_none());
        let (start, lines) = s.at(203, true, 540).unwrap();
        assert_eq!(start, 360);
        assert!(lines.iter().any(|l| l.codes == "COO+1"));
        assert!(lines.iter().all(|l| !l.text.starts_with("RD_")));
        assert_eq!(s.at(203, true, 720).unwrap().0, 720);
        assert!(s.at(203, true, 17250).is_none());
        assert!(s.at(93200, false, 540).is_some());
        assert_eq!(data.stations["Television"][&203], "Life and Living TV");
        let all: BTreeSet<_> = data.stations.values().flat_map(|m| m.keys()).collect();
        assert_eq!(all.len(), 19);
        let f = *data.stations["Emergency"].keys().next().unwrap();
        assert!((88000..108000).contains(&f) && f % 200 == 0);
    }
}
