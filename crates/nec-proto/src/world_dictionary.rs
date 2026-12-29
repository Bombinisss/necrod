//! `WorldDictionary.saveDataForClient` — the registry of item, entity and
//! script ids that closes `ConnectionDetails` (row 23 of
//! `request-data-payloads.md`).
//!
//! The layout follows `codec-spec.csv`: `DictionaryData.save`, the
//! `DictionaryInfo` rows (`ItemInfo.save` / `EntityInfo.save`) and
//! `StringDictionary` / `ScriptsDictionary`. Where the capture and those rows
//! differ the capture wins, and each difference is noted at the code it
//! affects:
//!
//! - **The info "bits" byte** (`ItemInfo.save` rows 5 and 13) is one byte, not
//!   two. Row 5 (`put 0`) reserves it right after the name and row 13 rewrites
//!   it once the flags are known, as `CompressIdenticalItems` does with its
//!   count. A vanilla, unmodded entry is `name`, then the single byte `0x02`.
//! - **Each register is length-prefixed** and carries its entries. The spec
//!   lists only `nextId` and the entry count for `StringRegister` /
//!   `ScriptRegister`; the capture shows `i32 bodyLength` before them and,
//!   after the count, one `u8 flags, i16 id, i64 value, UTF name` entry each.
//!
//! Mods are not supported: every entry is vanilla, so the conditional
//! `modIDs` / `modOverrides` rows (6-12) are never written.

use crate::writer::{put_i16, put_i32, put_i64, put_utf};

const VERSION: i32 = 1;
const SENTINEL: &str = "DICTIONARY_PACKET_END";
/// The info `bits` byte of a vanilla entry, as seen on every entry in the
/// capture (5,092 items and 219 entities).
const VANILLA_BITS: u8 = 2;
const REGISTER_NAME_IN_BASE_MODULE: u8 = 1;
const REGISTER_SCRIPT_LOADED: u8 = 2;
/// `ItemInfo.save` rows 2-3: the module index is a byte up to this many
/// modules and a short above it.
const MAX_BYTE_INDEX: usize = 127;

/// An `ItemInfo` / `EntityInfo`: a registry id and the script it names.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DictionaryInfo {
    pub id: i16,
    /// Index into [`WorldDictionary::modules`].
    pub module: usize,
    pub name: String,
}

/// One named script in a [`ScriptRegister`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RegisterEntry {
    pub id: i16,
    /// The 64-bit value the capture carries on every entry. Its derivation is
    /// not documented; see `nec-game`'s `dictionary` module for what is sent.
    pub value: i64,
    pub name: String,
}

/// `ScriptRegister`: a named group of script ids.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScriptRegister {
    pub name: String,
    pub entries: Vec<RegisterEntry>,
}

/// Everything `DictionaryData.save` writes.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct WorldDictionary {
    pub mod_ids: Vec<String>,
    pub modules: Vec<String>,
    pub items: Vec<DictionaryInfo>,
    pub entities: Vec<DictionaryInfo>,
    pub next_info_id: i16,
    pub object_names: Vec<(u8, String)>,
    pub next_object_name_id: u8,
    pub sprites: Vec<(i32, String)>,
    pub next_sprite_name_id: i32,
    /// `StringDictionary` registers: only empty registers are supported, so
    /// just their names.
    pub string_registers: Vec<String>,
    pub script_registers: Vec<ScriptRegister>,
}

impl WorldDictionary {
    /// `DictionaryData.save`: the blob that `saveDataForClient` wraps.
    pub fn encode_blob(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(256 * 1024);
        // 1-4  version, nextInfoId, nextObjectNameId, nextSpriteNameId
        put_i32(&mut out, VERSION);
        put_i16(&mut out, self.next_info_id);
        out.push(self.next_object_name_id);
        put_i32(&mut out, self.next_sprite_name_id);
        // 5-6  modIDs
        put_i32(&mut out, self.mod_ids.len() as i32);
        for id in &self.mod_ids {
            put_utf(&mut out, id);
        }
        // 7-8  modules
        put_i32(&mut out, self.modules.len() as i32);
        for module in &self.modules {
            put_utf(&mut out, module);
        }
        // 9-10  itemIdToInfoMap, 11-12 entityIdToInfoMap: both use `ItemInfo.save`
        // (`EntityInfo.save` has identical rows).
        self.encode_infos(&mut out, &self.items);
        self.encode_infos(&mut out, &self.entities);
        // 13-15  objectIdToNameMap
        put_i32(&mut out, self.object_names.len() as i32);
        for (id, name) in &self.object_names {
            out.push(*id);
            put_utf(&mut out, name);
        }
        // 16-18  spriteIdToNameMap
        put_i32(&mut out, self.sprites.len() as i32);
        for (id, name) in &self.sprites {
            put_i32(&mut out, *id);
            put_utf(&mut out, name);
        }
        // 19  StringDictionary.saveToByteBuffer
        put_i32(&mut out, self.string_registers.len() as i32);
        for name in &self.string_registers {
            put_utf(&mut out, name);
            put_register(&mut out, 0, &[]);
        }
        // 20  ScriptsDictionary.saveToByteBuffer
        put_i32(&mut out, self.script_registers.len() as i32);
        for register in &self.script_registers {
            put_utf(&mut out, &register.name);
            let next = register
                .entries
                .iter()
                .map(|entry| entry.id)
                .max()
                .map_or(0, |id| id.saturating_add(1));
            put_register(&mut out, next, &register.entries);
        }
        out
    }

    /// `WorldDictionary.saveDataForClient`: `i32 blobLength`, the blob, then the
    /// sentinel as a `UTF`. The length counts the bytes after the length field.
    pub fn encode_for_client(&self) -> Vec<u8> {
        frame_blob(&self.encode_blob())
    }

    fn encode_infos(&self, out: &mut Vec<u8>, infos: &[DictionaryInfo]) {
        put_i32(out, infos.len() as i32);
        for info in infos {
            // 1  registryId
            put_i16(out, info.id);
            // 2-3  modules.indexOf(moduleName): short above 127 modules
            if self.modules.len() > MAX_BYTE_INDEX {
                put_i16(out, info.module as i16);
            } else {
                out.push(info.module as u8);
            }
            // 4  name
            put_utf(out, &info.name);
            // 5 / 13  the reserved-then-rewritten bits byte
            out.push(VANILLA_BITS);
        }
    }
}

/// Wrap a blob the way `saveDataForClient` does.
pub fn frame_blob(blob: &[u8]) -> Vec<u8> {
    let mut tail = blob.to_vec();
    put_utf(&mut tail, SENTINEL);
    let mut out = Vec::with_capacity(tail.len() + 4);
    put_i32(&mut out, tail.len() as i32);
    out.extend_from_slice(&tail);
    out
}

/// A register as `register.save(bb)` writes it: `i32 bodyLength`, then
/// `i16 nextId`, `i32 count` and the entries.
fn put_register(out: &mut Vec<u8>, next_id: i16, entries: &[RegisterEntry]) {
    let mut body = Vec::new();
    put_i16(&mut body, next_id);
    put_i32(&mut body, entries.len() as i32);
    for entry in entries {
        let base_name = entry
            .name
            .strip_prefix("Base.")
            .filter(|name| !name.is_empty());
        let flags = REGISTER_SCRIPT_LOADED
            | if base_name.is_some() {
                REGISTER_NAME_IN_BASE_MODULE
            } else {
                0
            };
        body.push(flags);
        put_i16(&mut body, entry.id);
        put_i64(&mut body, entry.value);
        put_utf(&mut body, base_name.unwrap_or(&entry.name));
    }
    put_i32(out, body.len() as i32);
    out.extend_from_slice(&body);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> WorldDictionary {
        WorldDictionary {
            mod_ids: vec!["pz-vanilla".into()],
            modules: vec!["Base".into()],
            items: vec![
                DictionaryInfo {
                    id: 0,
                    module: 0,
                    name: "Bag_ClothSatchel_Denim".into(),
                },
                DictionaryInfo {
                    id: 1,
                    module: 0,
                    name: "LightBulbCyan".into(),
                },
            ],
            entities: vec![DictionaryInfo {
                id: 2,
                module: 0,
                name: "WoodSign".into(),
            }],
            next_info_id: 3,
            script_registers: vec![ScriptRegister {
                name: "SpriteConfigs".into(),
                entries: vec![RegisterEntry {
                    id: 0,
                    value: -5,
                    name: "WoodSign".into(),
                }],
            }],
            string_registers: vec!["Generic".into()],
            ..Default::default()
        }
    }

    #[test]
    fn header_matches_the_capture() {
        let blob = sample().encode_blob();
        assert_eq!(&blob[..4], &1i32.to_be_bytes(), "version");
        assert_eq!(&blob[4..6], &3i16.to_be_bytes(), "nextInfoId");
        assert_eq!(blob[6], 0, "nextObjectNameId");
        assert_eq!(&blob[7..11], &0i32.to_be_bytes(), "nextSpriteNameId");
        assert_eq!(&blob[11..15], &1i32.to_be_bytes(), "modIDs");
    }

    #[test]
    fn a_vanilla_info_is_id_module_name_and_one_byte() {
        let blob = sample().encode_blob();
        // captured first entry: `0000 00 0016 Bag_ClothSatchel_Denim 02`
        let mut expected = vec![0, 0, 0];
        expected.extend_from_slice(&22i16.to_be_bytes());
        expected.extend_from_slice(b"Bag_ClothSatchel_Denim");
        expected.push(2);
        assert!(blob
            .windows(expected.len())
            .any(|window| window == expected.as_slice()));
    }

    #[test]
    fn an_empty_register_is_ten_bytes() {
        // the capture's empty `Generic` / `ContextMenuConfigs` registers:
        // `00 00 00 06` length, `00 00` nextId, `00 00 00 00` count
        let mut out = Vec::new();
        put_register(&mut out, 0, &[]);
        assert_eq!(out, [0, 0, 0, 6, 0, 0, 0, 0, 0, 0]);
    }

    #[test]
    fn stock_register_reader_resolves_base_and_qualified_script_names() {
        let mut out = Vec::new();
        let expected = [
            (150, -1_123_713_896_786_974_564, "Base.Drying_Rack"),
            (198, 7_007_406_664_567_320_815, "Base.Simple_Drying_Rack"),
            (199, 7, "Example.CustomRack"),
        ];
        let entries = expected.map(|(id, value, name)| RegisterEntry {
            id,
            value,
            name: name.into(),
        });
        put_register(&mut out, 200, &entries);
        let mut reader = crate::Reader::new(&out);
        assert_eq!(reader.i32().unwrap() as usize, out.len() - 4);
        assert_eq!(reader.i16().unwrap(), 200);
        assert_eq!(reader.i32().unwrap(), 3);
        for (id, value, full_name) in expected {
            let flags = reader.u8().unwrap();
            assert_ne!(flags & 2, 0);
            assert_eq!(reader.i16().unwrap(), id);
            assert_eq!(reader.i64().unwrap(), value);
            let name = reader.utf().unwrap();
            let client_name = if flags & 1 != 0 {
                format!("Base.{name}")
            } else {
                name
            };
            assert_eq!(client_name, full_name);
        }
        reader.finish().unwrap();
    }

    #[test]
    fn framing_counts_the_blob_and_the_sentinel() {
        let framed = sample().encode_for_client();
        let blob = sample().encode_blob();
        assert_eq!(
            &framed[..4],
            &((blob.len() + 2 + SENTINEL.len()) as i32).to_be_bytes()
        );
        assert!(framed.ends_with(SENTINEL.as_bytes()));
    }
}
