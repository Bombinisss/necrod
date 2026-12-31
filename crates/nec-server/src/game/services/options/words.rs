//! The dedicated server's WordsFilter. The client's localized profanity
//! dictionaries are independent of these two operator-supplied lists.
use super::{invalid, Options};
use std::{collections::BTreeMap, fs, io, path::Path};

#[derive(Default)]
struct Node {
    children: BTreeMap<u16, usize>,
    bad: Option<bool>,
}

#[derive(Default)]
pub(in crate::game::services) struct Words(Vec<Node>);

impl Words {
    pub(super) fn load(options: &Options) -> io::Result<Self> {
        let mut words = Self::default();
        for (key, bad) in [("GoodWordListFile", false), ("BadWordListFile", true)] {
            let name = options.value(key);
            if name.is_empty() {
                continue;
            }
            // Keep both relative paths and symlink targets inside this server.
            let parent = options
                .path
                .as_deref()
                .and_then(Path::parent)
                .filter(|p| !p.as_os_str().is_empty())
                .unwrap_or(Path::new("."));
            let root = parent.canonicalize()?;
            // A Windows verbatim root can normalize parent components on join.
            // Inspect the supplied path first, even for a missing list.
            let file = Path::new(name);
            if file
                .components()
                .any(|c| c == std::path::Component::ParentDir)
            {
                return Err(invalid("word list must stay within the server directory"));
            }
            let file = match root.join(file).canonicalize() {
                Ok(file) if file.starts_with(&root) => file,
                Ok(_) => return Err(invalid("word list outside the server directory")),
                Err(e) => {
                    eprintln!("options: cannot open {key}: {e}");
                    continue;
                }
            };
            if !file.is_file() {
                eprintln!("options: {key} must name a regular file");
                continue;
            }
            match fs::read_to_string(file) {
                Ok(lines) => words.insert(&lines, bad),
                Err(e) => eprintln!("options: cannot read {key}: {e}"),
            }
        }
        Ok(words)
    }

    fn insert(&mut self, lines: &str, bad: bool) {
        if self.0.is_empty() {
            self.0.push(Node::default());
        }
        for word in lines
            .split(['\r', '\n'])
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            let mut node = 0;
            for unit in word.to_lowercase().encode_utf16() {
                let index = self.0.len();
                node = *self.0[node].children.entry(unit).or_insert(index);
                if node == index {
                    self.0.push(Node::default());
                } else if self.0[node].bad == Some(true) {
                    break;
                }
            }
            self.0[node].bad = Some(bad);
        }
    }

    // Positions are inclusive Java char offsets. A good match can only
    // protect bad spans starting at or after its own start, so the furthest
    // good end seen so far suffices. Name checks don't skip matched spans.
    fn matches(&self, text: &str, name: bool) -> Vec<(usize, usize)> {
        let mut hits = Vec::new();
        if self.0.is_empty() {
            return hits;
        }
        let units: Vec<_> = text.to_lowercase().encode_utf16().collect();
        let mut stack = Vec::new();
        let mut good_end = None;
        let mut start = 0;
        while start < units.len() {
            let first = units[start];
            if first < 128 && b"* .,!@$#%&~".contains(&(first as u8)) {
                start += 1;
                continue;
            }
            let before = hits.len();
            stack.push((0usize, start, 0));
            while let Some((node, at, wild)) = stack.pop() {
                let Some(&unit) = units.get(at) else { continue };
                let children = &self.0[node].children;
                if let Some(&child) = children.get(&unit) {
                    match self.0[child].bad {
                        Some(true) => hits.push((start, at)),
                        Some(false) => good_end = good_end.max(Some(at)),
                        None => {}
                    }
                    stack.push((child, at + 1, wild));
                } else if at > start && wild < 3 && unit < 128 && b"*@#$%&!".contains(&(unit as u8))
                {
                    // A wildcard continues the search, but cannot end a match.
                    stack.extend(
                        children
                            .values()
                            .rev()
                            .map(|&child| (child, at + 1, wild + 1)),
                    );
                }
            }
            if !name && hits.len() > before {
                start = hits.last().unwrap().1;
            }
            let mut end = before;
            for i in before..hits.len() {
                if Some(hits[i].1) > good_end {
                    hits[end] = hits[i];
                    end += 1;
                }
            }
            hits.truncate(end);
            if name && !hits.is_empty() {
                break;
            }
            start += 1;
        }
        hits
    }

    pub(in crate::game::services) fn detect(&self, text: &str) -> bool {
        !self.matches(text, true).is_empty()
    }

    pub(in crate::game::services) fn filter(
        &self,
        text: &str,
        replacement: &str,
    ) -> Option<String> {
        let hits = self.matches(text, false);
        if hits.is_empty() {
            return None;
        }
        let mut units: Vec<_> = text.encode_utf16().collect();
        let mask: Vec<_> = replacement.encode_utf16().collect();
        let space = |c: u16| matches!(c, 9..=13 | 28..=32 | 0x1680 | 0x2000..=0x2006 | 0x2008..=0x200a | 0x2028 | 0x2029 | 0x205f | 0x3000);
        for (mut left, mut right) in hits.into_iter().rev() {
            if right > units.len() {
                continue;
            }
            while left > 0 && !space(units[left - 1]) {
                left -= 1;
            }
            while right < units.len() && !space(units[right]) {
                right += 1;
            }
            if let [unit] = mask.as_slice() {
                units[left..right].fill(*unit);
            } else {
                units.splice(left..right, mask.iter().copied());
            }
        }
        Some(String::from_utf16_lossy(&units))
    }
}
