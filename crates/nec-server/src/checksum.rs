//! Build-specific stock client content verification. The server ships only
//! names and digests for comparison, never loads files named by the peer.
use nec_proto::{services::put_utf, Checksum, ChecksumKind, DecodeError, Reader};
use std::{
    sync::OnceLock,
    time::{Duration, Instant},
};

type Hash = [u8; 16];
struct Group {
    digest: Hash,
    files: Vec<(String, Hash)>,
}
pub(crate) struct Index {
    totals: [String; 3],
    groups: Vec<Group>,
}

fn parse_hash(s: &str) -> Option<Hash> {
    if s.len() != 32 || !s.is_ascii() {
        return None;
    }
    let mut bytes = [0; 16];
    for (i, b) in bytes.iter_mut().enumerate() {
        *b = u8::from_str_radix(&s[i * 2..i * 2 + 2], 16).ok()?;
    }
    Some(bytes)
}

impl Index {
    fn parse(source: &str) -> Option<Self> {
        let mut lines = source.lines();
        let [script, animation, lua] = [lines.next()?, lines.next()?, lines.next()?];
        for value in [script, animation, lua] {
            parse_hash(value)?;
        }
        let mut groups = Vec::new();
        for line in lines {
            if let Some(h) = line.strip_prefix('@') {
                groups.push(Group {
                    digest: parse_hash(h)?,
                    files: Vec::new(),
                });
            } else {
                let (h, path) = line.split_once(' ')?;
                if !path.starts_with("media/")
                    || path.len() > 1024
                    || path.chars().any(char::is_control)
                {
                    return None;
                }
                groups
                    .last_mut()?
                    .files
                    .push((path.to_owned(), parse_hash(h)?));
            }
        }
        if groups.is_empty()
            || groups.len() > i16::MAX as usize
            || groups.iter().any(|g| !(1..=20).contains(&g.files.len()))
        {
            return None;
        }
        Some(Index {
            totals: [lua.to_owned(), script.to_owned(), animation.to_owned()],
            groups,
        })
    }

    pub fn load(options_path: Option<&std::path::Path>) -> std::io::Result<Option<Self>> {
        let Some(path) = options_path.map(|p| p.with_extension("checksums")) else {
            return Ok(None);
        };
        let source = match std::fs::read_to_string(&path) {
            Ok(text) => text,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(e),
        };
        Self::parse(&source).map(Some).ok_or_else(|| {
            std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "Invalid server checksum index",
            )
        })
    }
}

pub(super) fn index() -> &'static Index {
    static DATA: OnceLock<Index> = OnceLock::new();
    DATA.get_or_init(|| Index::parse(include_str!("stock-42.23.0.checksums")).unwrap())
}

#[derive(Default, Debug)]
pub(super) struct Comparison {
    pub(super) validated: bool,
    different: Option<Instant>,
}

impl Comparison {
    #[cfg(test)]
    pub(super) fn matched() -> Self {
        let mut totals = vec![0, 1];
        for value in &index().totals {
            put_utf(&mut totals, value);
        }
        let mut result = Self::default();
        result.reply(index(), &totals, false, Instant::now()).unwrap();
        assert!(result.validated);
        result
    }

    pub fn expired(&mut self, now: Instant) -> bool {
        if self
            .different
            .is_some_and(|start| now.saturating_duration_since(start) > Duration::from_secs(60))
        {
            self.different = None;
            return true;
        }
        false
    }

    pub fn reply(
        &mut self,
        db: &Index,
        payload: &[u8],
        bypass: bool,
        now: Instant,
    ) -> Result<Option<Vec<u8>>, DecodeError> {
        let packet = Checksum::decode(payload)?;
        let mut reader = Reader::new(&payload[2..]);
        match packet.kind {
            ChecksumKind::Total => {
                let [lua, script, animation] = db.totals.each_ref().map(String::as_str);
                let flags = [
                    (packet.lua, lua),
                    (packet.script, script),
                    (packet.animation, animation),
                ]
                .map(|(value, expected)| value.as_deref() == Some(expected));
                // A bypass can be revoked while the player is still loading.
                self.validated = !flags.contains(&false);
                let flags = flags.map(|matched| bypass || matched);
                self.different = flags.contains(&false).then_some(now);
                Ok(Some(Checksum::encode_total_reply(
                    flags[0], flags[1], flags[2],
                )))
            }
            ChecksumKind::Group => {
                let first = reader.i16()?;
                let last = reader.i16()?;
                if first < 0 || last < first || last - first >= 10 {
                    return Ok(Some(error(
                        "PacketGroupChecksum: firstIndex and/or lastIndex are invalid",
                    )));
                }
                for i in first..=last {
                    if reader.i16()? != 16 {
                        return Ok(Some(error("PacketGroupChecksum: numBytes is invalid")));
                    }
                    let digest = reader.take(16)?;
                    if db
                        .groups
                        .get(i as usize)
                        .is_none_or(|group| group.digest != digest)
                    {
                        return Ok(Some(group_reply(i, false)));
                    }
                }
                Ok(Some(group_reply(first, true)))
            }
            ChecksumKind::Files => {
                let id = reader.i16()?;
                let count = reader.i16()?;
                if id < 0 || !(1..=20).contains(&count) {
                    return Ok(Some(error(
                        "PacketFileChecksums: groupIndex and/or fileCount are invalid",
                    )));
                }
                let files = db
                    .groups
                    .get(id as usize)
                    .map(|g| g.files.as_slice())
                    .unwrap_or_default();
                for i in 0..count as usize {
                    let path = reader.utf()?;
                    if path.len() > 1024 || path.chars().any(char::is_control) {
                        return Ok(Some(error("Invalid checksum path")));
                    }
                    let Some((expected, digest)) = files.get(i) else {
                        return Ok(Some(file_reply(id, &path, 2)));
                    };
                    if reader.u8()? != 16 {
                        return Ok(Some(error("PacketFileChecksums: numBytes is invalid")));
                    }
                    if &path != expected {
                        let known = db
                            .groups
                            .iter()
                            .flat_map(|group| &group.files)
                            .any(|(name, _)| *name == path);
                        return Ok(Some(if known {
                            file_reply(id, expected, 3)
                        } else {
                            file_reply(id, &path, 2)
                        }));
                    }
                    if reader.take(16)? != digest.as_slice() {
                        return Ok(Some(file_reply(id, expected, 1)));
                    }
                }
                Ok(Some(
                    if let Some((missing, _)) = files.get(count as usize) {
                        file_reply(id, missing, 3)
                    } else {
                        error("PacketFileChecksums: all checks passed when they shouldn't")
                    },
                ))
            }
            ChecksumKind::Error => Ok(None),
        }
    }
}

fn group_reply(index: i16, ok: bool) -> Vec<u8> {
    let [a, b] = index.to_be_bytes();
    vec![0, 2, a, b, ok as u8]
}
fn file_reply(index: i16, path: &str, reason: u8) -> Vec<u8> {
    let [a, b] = index.to_be_bytes();
    let mut out = vec![0, 3, a, b];
    put_utf(&mut out, path);
    out.push(reason);
    out
}
fn error(message: &str) -> Vec<u8> {
    let mut out = vec![0, 4];
    put_utf(&mut out, message);
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn stock_totals_diagnose_each_category_and_reset_the_timeout() {
        let mut state = Comparison::default();
        let now = Instant::now();
        let total = |bad: usize| {
            let mut out = vec![0, 1];
            for (i, s) in [
                "627d9fdbfd96b82847913f914783f385",
                "02b3ce785bb718235b2f003d4bc82189",
                "3acd2dc5ad200abfed648ac685638066",
            ]
            .iter()
            .enumerate()
            {
                put_utf(&mut out, if i == bad { "different" } else { s });
            }
            out
        };
        for bad in 0..3 {
            let mut expected = vec![0, 1, 1, 1, 1];
            expected[bad + 2] = 0;
            assert_eq!(
                state.reply(index(), &total(bad), false, now).unwrap(),
                Some(expected)
            );
            assert!(!state.expired(now + Duration::from_secs(60)));
            assert!(state.expired(now + Duration::from_secs(61)));
            assert!(!state.expired(now + Duration::from_secs(62)));
        }
        state.reply(index(), &total(0), false, now).unwrap();
        for (i, staff) in [(3, false), (0, true)] {
            assert_eq!(
                state.reply(index(), &total(i), staff, now).unwrap(),
                Some(vec![0, 1, 1, 1, 1])
            );
            assert!(!state.expired(now + Duration::from_secs(61)));
        }
    }

    #[test]
    fn stock_final_group_and_missing_extra_or_changed_files() {
        let db = index();
        assert_eq!(db.groups.len(), 432);
        let mut state = Comparison::default();
        let mut send = |data: &[u8]| {
            state
                .reply(db, data, false, Instant::now())
                .unwrap()
                .unwrap()
        };
        let mut request = vec![0, 2, 1, 174, 1, 175];
        for g in &db.groups[430..] {
            request.extend([0, 16]);
            request.extend(g.digest);
        }
        assert_eq!(send(&request), group_reply(430, true));
        *request.last_mut().unwrap() ^= 1;
        assert_eq!(send(&request), group_reply(431, false));
        let files = &db.groups[431].files;
        assert_eq!(files.len(), 18);
        let mut query = vec![0, 3, 1, 175, 0, 17];
        for (path, digest) in files {
            put_utf(&mut query, path);
            query.push(16);
            query.extend(digest);
        }
        assert_eq!(send(&query), file_reply(431, &files[17].0, 3));
        query[5] = 18;
        let mut changed = query.clone();
        *changed.last_mut().unwrap() ^= 1;
        assert_eq!(send(&changed), file_reply(431, &files[17].0, 1));
        query[5] = 19;
        let extra = "media/lua/server/ctmpreparedfixture.lua";
        put_utf(&mut query, extra);
        query.push(16);
        query.extend([0; 16]);
        assert_eq!(send(&query), file_reply(431, extra, 2));
        assert!(send(&[0, 2, 0, 0, 0, 10]).starts_with(&[0, 4]));
        assert!(state
            .reply(db, &[0, 2, 0, 0, 0, 0, 0, 16], false, Instant::now())
            .is_err());
    }
}
