use super::*;
use std::sync::Arc;

#[derive(Clone, Debug)]
pub struct Line {
    pub text: String,
    pub codes: String,
    pub color: [f32; 3],
    pub duration: u64,
}

impl Line {
    pub fn new(mut text: String, codes: String, color: [f32; 3]) -> Self {
        let mut duration = (text.encode_utf16().count() as u64 * 100).clamp(1500, 5000);
        if let Some((timer, rest)) = text
            .trim()
            .strip_prefix("${t:")
            .and_then(|s| s.split_once('}'))
        {
            if let Ok(seconds) = timer.trim().parse::<f32>() {
                duration = (seconds * 1000.0) as u64;
                text = format!("[cdt={seconds:?}]{}", rest.trim());
            }
        }
        Self {
            text,
            codes,
            color,
            duration,
        }
    }
    pub fn packet(&self, frequency: i32, tv: bool) -> Vec<u8> {
        let mut out = vec![0; 8];
        put_i32(&mut out, frequency);
        out.push(1);
        put_utf(&mut out, &self.text);
        out.extend([0, 1]);
        put_utf(&mut out, &self.codes);
        for c in self.color {
            out.extend(c.to_be_bytes())
        }
        put_i32(&mut out, -1);
        out.push(tv as u8);
        out
    }
}

struct Program {
    start: i32,
    end: i32,
    lines: Arc<[Line]>,
}
#[derive(Default)]
pub struct Schedule {
    stations: BTreeMap<(i32, bool), Vec<Program>>,
    pub weather: BTreeMap<String, String>,
}

fn read_text(media: &Path, name: &str) -> io::Result<BTreeMap<String, String>> {
    Ok(crate::language::read(media, name)?.into_iter().collect())
}

impl Schedule {
    pub(super) fn load(doc: &roxmltree::Document<'_>, media: &Path, seed: u64) -> io::Result<Self> {
        let translations = read_text(media, "RadioData.json")?;
        let weather = read_text(media, "DynamicRadio.json")?;
        let mut rng = Rng::new(seed);
        let mut stations = BTreeMap::new();
        let lines = |row: roxmltree::Node<'_, '_>| {
            row.children()
                .filter(|l| l.has_tag_name("LineEntry"))
                .map(|l| {
                    let key = format!("RD_{}", l.attribute("ID").unwrap_or_default());
                    let text = translations.get(&key).cloned().unwrap_or(key);
                    let color = ["r", "g", "b"].map(|k| {
                        l.attribute(k)
                            .and_then(|v| v.parse::<f32>().ok())
                            .unwrap_or(255.0)
                            / 255.0
                    });
                    Line::new(text, l.attribute("codes").unwrap_or_default().into(), color)
                })
                .collect::<Vec<_>>()
        };
        let mut ads = BTreeMap::new();
        for row in doc
            .descendants()
            .filter(|n| n.has_tag_name("Adverts"))
            .flat_map(|n| n.children())
            .filter(|n| n.has_tag_name("ScriptEntry"))
        {
            let entries = row
                .children()
                .filter(|n| n.has_tag_name("BroadcastEntry"))
                .map(lines)
                .collect::<Vec<_>>();
            if !entries.is_empty() {
                ads.insert(row.attribute("ID").unwrap_or_default(), entries);
            }
        }
        for ch in doc.descendants().filter(|n| n.has_tag_name("ChannelEntry")) {
            let freq = ch
                .attribute("freq")
                .unwrap_or_default()
                .parse::<i32>()
                .map_err(io::Error::other)?;
            let tv = ch.attribute("cat") == Some("Television");
            let Some(script) = ch.children().find(|s| {
                s.has_tag_name("ScriptEntry") && s.attribute("name") == ch.attribute("startscript")
            }) else {
                continue;
            };
            let mut programs = vec![];
            for b in script
                .children()
                .filter(|n| n.has_tag_name("BroadcastEntry"))
            {
                let stamp = |key: &str| {
                    b.attribute(key)
                        .unwrap_or_default()
                        .parse::<i32>()
                        .map_err(io::Error::other)
                };
                let mut segment = lines(b);
                if let Some(options) = ads
                    .get(b.attribute("advertCat").unwrap_or_default())
                    .filter(|_| rng.below(101) < 75)
                {
                    let before = rng.below(101) < 50;
                    let mut ad = options[rng.below(options.len() as u32) as usize].clone();
                    if before {
                        std::mem::swap(&mut ad, &mut segment);
                    }
                    segment.push(Line::new("~".into(), String::new(), [0.5; 3]));
                    segment.extend(ad);
                }
                programs.push(Program {
                    start: stamp("timestamp")?,
                    end: stamp("endstamp")?,
                    lines: segment.into(),
                });
            }
            stations.insert((freq, tv), programs);
        }
        Ok(Self { stations, weather })
    }

    pub fn at(&self, freq: i32, tv: bool, minute: i32) -> Option<(i32, Arc<[Line]>)> {
        let p = self
            .stations
            .get(&(freq, tv))?
            .iter()
            .find(|p| p.start <= minute && minute < p.end)?;
        Some((p.start, p.lines.clone()))
    }
}
