//! `PersistentOutfits` (`M5-ZOMBIES.md` 6c): the outfit list an `outfitId` indexes, and the
//! per-save variant seeds (`z_outfits.bin`).
//!
//! ```text
//! bit 31      female
//! bit 15      no-hat flag (set by getOutfit, never by pickOutfit)
//! bits 16-30  outfit index into the name-sorted list
//! bits 0-14   variant 1..500, or 0 when the outfit does not use a seed
//! ```

use std::path::Path;

use crate::loot::Rng;

/// Seeds in `z_outfits.bin`.
pub const SEED_COUNT: usize = 500;

/// The outfit names of `media/clothing/clothing.xml`, each list sorted by name.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct OutfitTable {
    pub male: Vec<String>,
    pub female: Vec<String>,
    pub(crate) zone_registrations: Option<usize>,
}

impl OutfitTable {
    pub fn parse(xml: &str) -> Self {
        let names = |tag: &str| {
            let open = format!("<{tag}>");
            let close = format!("</{tag}>");
            let mut out = Vec::new();
            let mut rest = xml;
            while let Some(at) = rest.find(&open) {
                let after = &rest[at + open.len()..];
                let Some(end) = after.find(&close) else { break };
                let block = &after[..end];
                if let Some(start) = block.find("<m_Name>") {
                    let name = &block[start + "<m_Name>".len()..];
                    if let Some(stop) = name.find("</m_Name>") {
                        out.push(name[..stop].trim().to_owned());
                    }
                }
                rest = &after[end + close.len()..];
            }
            out.sort();
            out
        };
        Self {
            male: names("m_MaleOutfits"),
            female: names("m_FemaleOutfits"),
            zone_registrations: None,
        }
    }

    pub fn load(media: &Path) -> Self {
        std::fs::read_to_string(media.join("clothing").join("clothing.xml"))
            .map(|text| Self::parse(text.trim_start_matches('\u{feff}')))
            .unwrap_or_default()
    }

    pub fn len(&self) -> usize {
        self.male.len() + self.female.len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// The index of `name`, the same for both sexes: **the female list, sorted by name,
    /// then the names only the male list has, sorted**.
    ///
    /// Not what `M5-ZOMBIES.md` 6c says in so many words ("sorts each by name") and not
    /// derivable from it: it is what the stock client's own `outfitId`s fit. Live, the
    /// client's zombies carried indices 64 to 69 for both sexes (`Generic01` to
    /// `Generic_Skirt` are 64 to 69 in this list and 103 to 108 in the male one), and the
    /// rest (`Detective` 50, `Farmer` 57, `Golfer` 71, `PoliceState` 101, `Varsity` 153,
    /// `Young` 165, `Foreman` 213 among them) are all ordinary zombie outfits only here.
    pub fn index(&self, name: &str) -> Option<usize> {
        if let Ok(at) = self.female.binary_search_by(|n| n.as_str().cmp(name)) {
            return Some(at);
        }
        let only_male: Vec<&String> = self
            .male
            .iter()
            .filter(|n| self.female.binary_search(n).is_err())
            .collect();
        let at = only_male.binary_search_by(|n| n.as_str().cmp(name)).ok()?;
        Some(self.female.len() + at)
    }

    /// The outfit name at `index` (the inverse of [`index`](Self::index)).
    pub fn name_at(&self, index: usize) -> Option<&str> {
        if let Some(name) = self.female.get(index) {
            return Some(name);
        }
        self.male
            .iter()
            .filter(|n| self.female.binary_search(n).is_err())
            .nth(index.checked_sub(self.female.len())?)
            .map(String::as_str)
    }

    /// The packed `outfitId` of `name` for a zombie of this sex with this variant.
    pub fn id(&self, name: &str, female: bool, variant: u16) -> Option<i32> {
        let index = self.index(name)?;
        Some(pack(index as u32, female, variant))
    }

    /// Build 42.22.2 registers this after the clothing XML and zone outfit
    /// definitions. Its vehicle-story registry contributes no outfits.
    pub fn reanimated_player_id(&self, female: bool, slot: u16) -> Option<i32> {
        if self.is_empty() {
            return None;
        }
        let index = self
            .male
            .iter()
            .chain(&self.female)
            .map(|name| name.to_ascii_lowercase())
            .collect::<std::collections::HashSet<_>>()
            .len()
            + self.zone_registrations?;
        Some(pack(index as u32, female, slot))
    }
}

/// `PersistentOutfits.pickOutfit`'s packing.
pub fn pack(index: u32, female: bool, variant: u16) -> i32 {
    ((u32::from(female) << 31) | ((index & 0x7FFF) << 16) | u32::from(variant & 0x7FFF)) as i32
}

/// `(female, index, variant)` of a packed id.
pub fn unpack(id: i32) -> (bool, u32, u16) {
    let v = id as u32;
    (v >> 31 != 0, (v & 0x7FFF_0000) >> 16, (v & 0x7FFF) as u16)
}

/// The 500 variant seeds, written to `z_outfits.bin` when the world is created so that a
/// variant means the same appearance after a restart.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OutfitSeeds(pub Vec<i64>);

pub(crate) fn splitmix64(state: &mut u64) -> u64 {
    *state = state.wrapping_add(0x9E37_79B9_7F4A_7C15);
    let mut z = *state;
    z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    z ^ (z >> 31)
}

impl OutfitSeeds {
    /// New seeds from the world seed (SplitMix64).
    pub fn generate(world_seed: u64) -> Self {
        let mut state = world_seed ^ 0x5053_545a;
        let seeds = (0..SEED_COUNT)
            .map(|_| splitmix64(&mut state) as i64)
            .collect();
        Self(seeds)
    }

    pub fn get(&self, variant: u16) -> Option<u64> {
        self.0
            .get(usize::from(variant.checked_sub(1)?))
            .map(|&seed| seed as u64)
    }

    /// `PSTZ`, `i32` version 1, `i16` count, then the `i64` seeds.
    pub fn encode(&self) -> Vec<u8> {
        nec_proto::world_data::persistent_outfits_from(&self.0)
    }

    pub fn decode(bytes: &[u8]) -> Option<Self> {
        if bytes.get(..4)? != b"PSTZ" || i32::from_be_bytes(bytes.get(4..8)?.try_into().ok()?) != 1
        {
            return None;
        }
        let count = i16::from_be_bytes(bytes.get(8..10)?.try_into().ok()?);
        let count = usize::try_from(count).ok()?;
        let body = bytes.get(10..)?;
        if body.len() != count * 8 {
            return None;
        }
        Some(Self(
            body.chunks_exact(8)
                .map(|c| i64::from_be_bytes(c.try_into().expect("8 bytes")))
                .collect(),
        ))
    }
}

/// The save's name for the seed file, in the store's world-level values.
pub const SEEDS_NAME: &str = "z_outfits.bin";

/// The save's seeds: read from `z_outfits.bin`, or **made and written now** when the world
/// is new, so a variant means the same appearance after a restart. An unreadable file is
/// replaced the same way (the old one cannot be trusted to mean anything).
pub fn load_or_create(
    store: &mut dyn nec_persist::Store,
    world_seed: u64,
) -> std::io::Result<OutfitSeeds> {
    if let Some(seeds) = store
        .meta(SEEDS_NAME)
        .and_then(|bytes| OutfitSeeds::decode(&bytes))
    {
        return Ok(seeds);
    }
    let seeds = OutfitSeeds::generate(world_seed);
    store.set_meta(SEEDS_NAME, &seeds.encode())?;
    Ok(seeds)
}

/// A random variant for a new zombie: 1 to 500.
pub fn pick_variant(rng: &mut Rng) -> u16 {
    1 + rng.below(SEED_COUNT as u32) as u16
}

#[cfg(test)]
mod tests {
    use super::*;

    const XML: &str = "<outfitManager>
<m_FemaleOutfits><m_Name>Zed</m_Name><m_items><itemGUID>x</itemGUID></m_items></m_FemaleOutfits>
<m_FemaleOutfits><m_Name>Amy</m_Name></m_FemaleOutfits>
<m_MaleOutfits><m_Name>Bob</m_Name></m_MaleOutfits>
<m_MaleOutfits><m_Name>Abe</m_Name></m_MaleOutfits>
</outfitManager>";

    #[test]
    fn the_index_is_the_female_list_then_the_names_only_males_have() {
        let table = OutfitTable::parse(XML);
        assert_eq!(table.male, ["Abe", "Bob"]);
        assert_eq!(table.female, ["Amy", "Zed"]);
        // The female list first (Amy, Zed), then the names only the male list has.
        assert_eq!(table.index("Amy"), Some(0));
        assert_eq!(table.index("Zed"), Some(1));
        assert_eq!(table.index("Abe"), Some(2));
        assert_eq!(table.index("Bob"), Some(3));
        assert_eq!(table.index("Nobody"), None);
    }

    #[test]
    fn the_id_packs_female_index_and_variant() {
        // 0x0043000f: male, index 67, variant 15 (`M5-ZOMBIES.md` 6c).
        assert_eq!(pack(67, false, 15), 0x0043_000f);
        assert_eq!(unpack(0x0043_000f), (false, 67, 15));
        assert_eq!(unpack(pack(3, true, 500)), (true, 3, 500));
        assert!(pack(3, true, 1) < 0, "the female bit is the sign bit");
    }

    #[test]
    fn the_seeds_are_written_at_creation_and_read_back_after_a_restart() {
        use nec_persist::Store;
        let mut store = nec_persist::MemoryStore::new();
        let first = load_or_create(&mut store, 1).unwrap();
        assert!(
            store.meta(SEEDS_NAME).is_some(),
            "written when the world is created"
        );
        // A different world seed on the next run does not change a saved world's seeds.
        assert_eq!(load_or_create(&mut store, 99).unwrap(), first);
    }

    #[test]
    fn the_seed_file_round_trips_and_is_reproducible() {
        let seeds = OutfitSeeds::generate(42);
        assert_eq!(seeds.0.len(), SEED_COUNT);
        let bytes = seeds.encode();
        assert_eq!(&bytes[..4], b"PSTZ");
        assert_eq!(bytes.len(), 4 + 4 + 2 + 8 * SEED_COUNT);
        assert_eq!(OutfitSeeds::decode(&bytes), Some(seeds.clone()));
        assert_eq!(OutfitSeeds::generate(42), seeds);
        assert_ne!(OutfitSeeds::generate(43), seeds);
        assert_eq!(OutfitSeeds::decode(&bytes[..bytes.len() - 1]), None);
    }
}
