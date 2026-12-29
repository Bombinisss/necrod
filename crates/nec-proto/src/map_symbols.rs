//! Build 42 WorldMap (119) and RequestData (4), symbol save version 2.
use crate::{
    services::{put_i32, put_utf},
    Reader,
};
use std::collections::BTreeMap;

const MAX_BYTES: usize = 1 << 20; // WorldMapServer.BYTE_BUFFER

#[derive(Clone, Default)]
pub struct Symbols {
    last: i32,
    rows: BTreeMap<i32, Symbol>,
}

#[derive(Clone)]
struct Symbol {
    author: String,
    sharing: Vec<u8>,
    kind: u8,
    font: Option<String>,
    // Geometry, style, text/texture and optional translated flag. The final
    // font index depends on the enclosing list, so it is serialized separately.
    body: Vec<u8>,
}

fn string(r: &mut Reader<'_>) -> Option<String> {
    let len = usize::try_from(r.i16().ok()?).ok()?;
    Some(std::str::from_utf8(r.take(len).ok()?).ok()?.to_owned())
}

fn fonts(r: &mut Reader<'_>) -> Option<Vec<String>> {
    (0..r.u8().ok()?).map(|_| string(r)).collect()
}

fn info(r: &mut Reader<'_>) -> Option<(i32, String, Vec<u8>)> {
    let id = r.i32().ok()?;
    let author = string(r)?;
    let flags = r.u8().ok()?;
    if author.trim().is_empty() || flags & !15 != 0 {
        return None;
    }
    let mut sharing = vec![flags];
    if flags & 8 != 0 {
        let n = r.u8().ok()?;
        if n > 127 {
            return None;
        }
        sharing.push(n);
        for _ in 0..n {
            put_utf(&mut sharing, &string(r)?);
        }
    }
    Some((id, author, sharing))
}

impl Symbol {
    fn read(r: &mut Reader<'_>, fonts: &[String]) -> Option<(i32, Self)> {
        let (id, author, sharing) = info(r)?;
        let kind = r.u8().ok()?;
        let mut row = Self {
            author,
            sharing,
            kind,
            font: None,
            body: Vec::new(),
        };
        row.read_body(r, fonts)?;
        Some((id, row))
    }

    fn read_body(&mut self, r: &mut Reader<'_>, fonts: &[String]) -> Option<()> {
        if self.kind > 1 {
            return None;
        }
        let mut body = Vec::new();
        let float = |r: &mut Reader<'_>, dst: &mut Vec<u8>| {
            let value = r.f32().ok()?;
            if !value.is_finite() {
                return None;
            }
            dst.extend(value.to_be_bytes());
            Some(())
        };
        for _ in 0..6 {
            float(r, &mut body)?;
        }
        body.extend(r.take(5).ok()?); // RGBA and collide
        let flags = r.u8().ok()?;
        if flags & !15 != 0 {
            return None;
        }
        body.push(flags);
        for bit in [4, 8] {
            if flags & bit != 0 {
                float(r, &mut body)?;
            }
        }
        put_utf(&mut body, &string(r)?);
        if self.kind == 0 {
            body.push(r.u8().ok()?);
            self.font = Some(fonts.get(r.u8().ok()? as usize)?.clone());
        }
        self.body = body;
        Some(())
    }

    fn write(&self, out: &mut Vec<u8>, id: i32, add: bool, fonts: &[&str]) {
        if !add {
            put_i32(out, id);
        }
        put_i32(out, id);
        put_utf(out, &self.author);
        out.extend(&self.sharing);
        if add {
            out.push(self.kind);
        }
        out.extend(&self.body);
        if let Some(font) = self.font.as_deref() {
            out.push(
                fonts
                    .iter()
                    .position(|&f| f == font)
                    .expect("font table includes this row") as u8,
            );
        }
    }

    fn event(&self, id: i32, add: bool) -> Vec<u8> {
        let mut out = vec![if add { 3 } else { 5 }, u8::from(self.font.is_some())];
        let fonts = self.font.as_deref().into_iter().collect::<Vec<_>>();
        for font in &fonts {
            put_utf(&mut out, font);
        }
        self.write(&mut out, id, add, &fonts);
        out
    }
}

fn removal(action: u8, id: i32) -> Vec<u8> {
    let mut out = vec![action];
    put_i32(&mut out, id);
    out
}

impl Symbols {
    pub fn snapshot(&self) -> Vec<u8> {
        let mut fonts = Vec::new();
        for font in self.rows.values().filter_map(|s| s.font.as_deref()) {
            if !fonts.contains(&font) {
                fonts.push(font);
            }
        }
        let mut out = vec![fonts.len() as u8];
        for font in &fonts {
            put_utf(&mut out, font);
        }
        put_i32(&mut out, self.rows.len() as i32);
        for (&id, row) in &self.rows {
            row.write(&mut out, id, true, &fonts);
        }
        out
    }

    pub fn restore(bytes: &[u8]) -> Option<Self> {
        if bytes.len() > MAX_BYTES {
            return None;
        }
        let mut r = Reader::new(bytes);
        let fonts = fonts(&mut r)?;
        let count = r.i32().ok()?;
        if count < 0 {
            return None;
        }
        let mut result = Self::default();
        // Stock assigns fresh session IDs in saved order on startup.
        for id in 1..=count {
            let (_, row) = Symbol::read(&mut r, &fonts)?;
            result.rows.insert(id, row);
        }
        result.last = count;
        r.finish().ok()?;
        Some(result)
    }

    pub fn change(&self, author: &str, bytes: &[u8]) -> Option<(Self, Vec<u8>)> {
        if bytes.len() > MAX_BYTES {
            return None;
        }
        let mut r = Reader::new(bytes);
        let action = r.u8().ok()?;
        let fonts = if matches!(action, 3 | 5) {
            fonts(&mut r)?
        } else {
            Vec::new()
        };
        let (id, updated) = if action == 3 {
            let (_, row) = Symbol::read(&mut r, &fonts)?;
            if row.author != author {
                return None;
            }
            (self.last.checked_add(1)?, Some(row))
        } else {
            let id = r.i32().ok()?;
            let old = self.rows.get(&id)?;
            if old.author != author {
                return None;
            }
            let updated = match action {
                4 | 6 => None,
                5 => {
                    let mut row = old.clone();
                    row.read_body(&mut r, &fonts)?;
                    Some(row)
                }
                7 => {
                    let (target, owner, sharing) = info(&mut r)?;
                    if target != id || owner != author {
                        return None;
                    }
                    Some(Symbol {
                        sharing,
                        ..old.clone()
                    })
                }
                _ => return None,
            };
            (id, updated)
        };
        r.finish().ok()?;
        let mut next = self.clone();
        let event = if let Some(row) = updated {
            let packet = row.event(id, action == 3);
            next.rows.insert(id, row);
            next.last = next.last.max(id);
            if next
                .rows
                .values()
                .filter_map(|s| s.font.as_deref())
                .collect::<std::collections::BTreeSet<_>>()
                .len()
                > 255
            {
                return None;
            }
            if next.snapshot().len() > MAX_BYTES {
                return None;
            }
            packet
        } else {
            next.rows.remove(&id);
            removal(action, id)
        };
        Some((next, event))
    }

    pub fn remove_author(&self, author: &str) -> (Self, Vec<Vec<u8>>) {
        let mut next = self.clone();
        let mut packets = Vec::new();
        next.rows.retain(|&id, row| {
            if row.author == author {
                packets.push(removal(4, id));
                false
            } else {
                true
            }
        });
        (next, packets)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stock_4223_shared_note_and_texture_keep_color_after_reload() {
        // servermap_symbols.bin after WMSY, world version 253 and symbol version 2.
        let saved = b"\x01\x00\x09text-note\x00\x00\x00\x02\
            \x00\x00\x00\x01\x00\x04peer\x01\x00\
            E\xf0\xb8\x00F\x1e\x8c\x00\x00\x00\x00\x00\x00\x00\x00\x00?*~\xfa\x00\x00\x00\x00\
            \x3f\x7f\xbf\xff\x00\x02\x00\x09Map check\x01\x00\
            \x00\x00\x00\x02\x00\x04peer\x01\x01\
            E\xf0\xa0\x00F\x1e\x98\x00\x00\x00\x00\x00\x00\x00\x00\x00?*~\xfa\x00\x00\x00\x00\
            \xff\xbf\x3f\x7f\x00\x02\x00\x04Star";
        let loaded = Symbols::restore(saved).unwrap();
        assert_eq!(&loaded.rows[&1].body[24..28], &[63, 127, 191, 255]);
        assert_eq!(&loaded.rows[&2].body[24..28], &[255, 191, 63, 127]);
        assert_eq!(loaded.snapshot(), saved);
    }

    #[test]
    fn stock_shared_annotation_edits_and_relay_bytes() {
        // 42.22.2 stock-p19-mapcmd. Each request and first recipient's response.
        let cases: &[(&str, u32, &[u8], &[u8])] = &[
            ("runner", 2053, b"\x03\x01\x00\ttext-note\x00\x00\x00\x00\x00\x06runner\x01\x00F((\x00F\x13@\x00\x00\x00\x00\x00\x00\x00\x00\x00?*~\xfa\x00\x00\x00\x00\xff\xff\xff\xff\x00\x02\x00\x05north\x01\x00", b"\x03\x01\x00\ttext-note\x00\x00\x00\x01\x00\x06runner\x01\x00F((\x00F\x13@\x00\x00\x00\x00\x00\x00\x00\x00\x00?*~\xfa\x00\x00\x00\x00\xff\xff\xff\xff\x00\x02\x00\x05north\x01\x00"),
            ("runner", 2101, b"\x03\x00\x00\x00\x00\x00\x00\x06runner\x01\x01F(,\x00F\x13@\x00\x00\x00\x00\x00\x00\x00\x00\x00?*~\xfa\x00\x00\x00\x00\xff\xff\xff\xff\x00\x02\x00\tArrowEast", b"\x03\x00\x00\x00\x00\x02\x00\x06runner\x01\x01F(,\x00F\x13@\x00\x00\x00\x00\x00\x00\x00\x00\x00?*~\xfa\x00\x00\x00\x00\xff\xff\xff\xff\x00\x02\x00\tArrowEast"),
            ("porter", 2114, b"\x03\x01\x00\ttext-note\x00\x00\x00\x00\x00\x06porter\x01\x00F(0\x00F\x13@\x00\x00\x00\x00\x00\x00\x00\x00\x00?*~\xfa\x00\x00\x00\x00\xff\xff\xff\xff\x00\x02\x00\x04port\x01\x00", b"\x03\x01\x00\ttext-note\x00\x00\x00\x03\x00\x06porter\x01\x00F(0\x00F\x13@\x00\x00\x00\x00\x00\x00\x00\x00\x00?*~\xfa\x00\x00\x00\x00\xff\xff\xff\xff\x00\x02\x00\x04port\x01\x00"),
            ("runner", 2631, b"\x05\x01\x00\ttext-note\x00\x00\x00\x01F(8\x00F\x13@\x00\x00\x00\x00\x00\x00\x00\x00\x00?*~\xfa\x00\x00\x00\x00\xff\xff\xff\xff\x00\x02\x00\x04east\x01\x00", b"\x05\x01\x00\ttext-note\x00\x00\x00\x01\x00\x00\x00\x01\x00\x06runner\x01F(8\x00F\x13@\x00\x00\x00\x00\x00\x00\x00\x00\x00?*~\xfa\x00\x00\x00\x00\xff\xff\xff\xff\x00\x02\x00\x04east\x01\x00"),
            ("runner", 2675, b"\x07\x00\x00\x00\x01\x00\x00\x00\x01\x00\x06runner\x08\x01\x00\x06porter", b"\x05\x01\x00\ttext-note\x00\x00\x00\x01\x00\x00\x00\x01\x00\x06runner\x08\x01\x00\x06porterF(8\x00F\x13@\x00\x00\x00\x00\x00\x00\x00\x00\x00?*~\xfa\x00\x00\x00\x00\xff\xff\xff\xff\x00\x02\x00\x04east\x01\x00"),
            ("runner", 2738, b"\x06\x00\x00\x00\x02", b"\x06\x00\x00\x00\x02"),
            ("runner", 2792, b"\x03\x00\x00\x00\x00\x00\x00\x06runner\x01\x01F(,\x00F\x13@\x00\x00\x00\x00\x00\x00\x00\x00\x00?*~\xfa\x00\x00\x00\x00\xff\xff\xff\xff\x00\x02\x00\tArrowEast", b"\x03\x00\x00\x00\x00\x04\x00\x06runner\x01\x01F(,\x00F\x13@\x00\x00\x00\x00\x00\x00\x00\x00\x00?*~\xfa\x00\x00\x00\x00\xff\xff\xff\xff\x00\x02\x00\tArrowEast"),
            ("runner", 2843, b"\x04\x00\x00\x00\x04", b"\x04\x00\x00\x00\x04"),
            ("runner", 2947, b"\x03\x00\x00\x00\x00\x00\x00\x06runner\x01\x01F(<\x00F\x13@\x00\x00\x00\x00\x00\x00\x00\x00\x00?*~\xfa\x00\x00\x00\x00\xff\xff\xff\xff\x00\x02\x00\tArrowEast", b"\x03\x00\x00\x00\x00\x05\x00\x06runner\x01\x01F(<\x00F\x13@\x00\x00\x00\x00\x00\x00\x00\x00\x00?*~\xfa\x00\x00\x00\x00\xff\xff\xff\xff\x00\x02\x00\tArrowEast"),
        ];
        let mut state = Symbols::default();
        for &(name, frame, input, expected) in cases {
            assert!(state.change("other", input).is_none());
            for n in 0..input.len() {
                assert!(state.change(name, &input[..n]).is_none());
            }
            let mut trailing = input.to_vec();
            trailing.push(0);
            assert!(state.change(name, &trailing).is_none());
            let (next, packet) = state.change(name, input).unwrap();
            assert_eq!(packet, expected, "frame {frame}");
            state = next;
        }
        let (remaining, removed) = state.remove_author("runner");
        assert_eq!(removed, [removal(4, 1), removal(4, 5)]);
        let snapshot = remaining.snapshot();
        assert_eq!(snapshot[0], 1);
        assert!(snapshot.windows(6).any(|s| s == b"porter"));
        let loaded = Symbols::restore(&snapshot).unwrap();
        assert_eq!(loaded.rows.len(), 1);
        assert_eq!(loaded.rows[&1].author, "porter");
        assert_eq!(loaded.rows[&1].font.as_deref(), Some("text-note"));
        assert_eq!(loaded.remove_author("porter").0.snapshot(), [0; 5]);
    }
}
