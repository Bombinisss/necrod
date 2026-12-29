//! `RequestData` bodies the client asks for once it is on the loading screen.
//!
//! One function per `RequestID` row of `docs/request-data-payloads.md`
//! ("`RequestID` kinds and their payloads").

use crate::writer::{put_i16, put_i32, put_i64};

/// `FILE_MAGIC` — four bytes, `PSTZ` (`request-data-payloads.md`, "Zombie
/// outfit descriptors"). Written as a byte array, not a single `u8`.
const PERSISTENT_OUTFITS_MAGIC: [u8; 4] = *b"PSTZ";

/// Number of seeds the table carries (row 3, `i16 count`).
const PERSISTENT_OUTFIT_COUNT: i16 = 500;

/// `PersistentOutfits.save` — `RequestID.ZombieOutfitDescriptors` (1).
///
/// `4 bytes magic`, `i32 version = 1`, `i16 count = 500`, then `count` x `i64`
/// seeds. The seeds are a deterministic SplitMix64 sequence: the client only
/// needs the structure, and a fixed sequence keeps the payload reproducible.
pub fn persistent_outfits() -> Vec<u8> {
    let mut state = 0x9E37_79B9_7F4A_7C15u64;
    let seeds: Vec<i64> = (0..PERSISTENT_OUTFIT_COUNT)
        .map(|_| {
            state = state.wrapping_add(0x9E37_79B9_7F4A_7C15);
            let mut z = state;
            z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
            z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
            (z ^ (z >> 31)) as i64
        })
        .collect();
    persistent_outfits_from(&seeds)
}

/// The same body with the save's own seeds (`z_outfits.bin` is this exact layout).
pub fn persistent_outfits_from(seeds: &[i64]) -> Vec<u8> {
    let mut out = Vec::with_capacity(4 + 4 + 2 + 8 * seeds.len());
    out.extend_from_slice(&PERSISTENT_OUTFITS_MAGIC); // 1
    put_i32(&mut out, 1); // 2  version
    put_i16(&mut out, seeds.len() as i16); // 3  count
    for seed in seeds {
        put_i64(&mut out, *seed); // 4  seeds[]
    }
    out
}

/// `SharedDescriptors` — `RequestID.PlayerZombieDescriptors` (2): `i16 count`
/// followed by `count` descriptors. No descriptors exist yet, so the body is a
/// bare zero count, which is valid.
pub fn player_zombie_descriptors() -> Vec<u8> {
    let mut out = Vec::with_capacity(2);
    put_i16(&mut out, 0);
    out
}

/// RadioData (3) assigns zero-based media indexes in wire order.
pub fn radio_data<'a>(ids: impl ExactSizeIterator<Item = &'a str>) -> Vec<u8> {
    let mut out = Vec::new();
    put_i32(&mut out, ids.len() as i32);
    for id in ids {
        crate::services::put_utf(&mut out, id);
    }
    out
}

/// Empty WorldMap request data (id 4): zero font names and zero shared symbols.
pub fn world_map() -> Vec<u8> {
    crate::map_symbols::Symbols::default().snapshot()
}

/// Side of the visited-cell grid, in cells. The capture's inflated body is
/// `2004 * 2004 = 4,016,016` bytes; what fixes 2004 (the world's cell bounds,
/// presumably) is not documented, so it is reproduced, not derived.
const VISITED_GRID_SIDE: usize = 2004;

/// `PlayerVisited` (5): `i32 inflatedLength`, `i32 compressedLength`, then a
/// zlib stream of the visited grid. Nothing has been visited, so the grid is
/// all zero bytes.
///
/// **Taken from the reference capture, not from the specification.**
/// `request-data-payloads.md` describes this body only as a "visited cell
/// grid", and the seven-`i32` header an earlier version of this function wrote
/// is not what the official server sends: its body (frames 311-316) is these
/// two lengths and a zlib stream that inflates to 4,016,016 zero bytes, and the
/// stock client rejects an uncompressed body with `unknown compression method`.
pub fn player_visited() -> Vec<u8> {
    let inflated = VISITED_GRID_SIDE * VISITED_GRID_SIDE;
    let stream = zlib_zeros(inflated);
    let mut out = Vec::with_capacity(8 + stream.len());
    put_i32(&mut out, inflated as i32);
    put_i32(&mut out, stream.len() as i32);
    out.extend_from_slice(&stream);
    out
}

/// A zlib stream (RFC 1950) that inflates to `count` zero bytes: one fixed-
/// Huffman block of a literal `0`, then length-258 / distance-1 matches, then
/// literals for the remainder. Compresses 4 MB of zeros to about 25 KB (a real
/// zlib gets 3.9 KB with dynamic codes) without needing a compression library.
fn zlib_zeros(count: usize) -> Vec<u8> {
    struct Bits {
        bytes: Vec<u8>,
        used: u32,
    }
    impl Bits {
        /// Pack `count` bits of `value`, least significant bit first.
        fn put(&mut self, value: u32, count: u32) {
            for bit in 0..count {
                if self.used == 0 {
                    self.bytes.push(0);
                }
                let last = self.bytes.len() - 1;
                self.bytes[last] |= (((value >> bit) & 1) as u8) << self.used;
                self.used = (self.used + 1) % 8;
            }
        }
        /// Huffman codes are packed most significant bit first.
        fn code(&mut self, code: u32, length: u32) {
            for bit in (0..length).rev() {
                self.put((code >> bit) & 1, 1);
            }
        }
    }
    let literal_zero = |bits: &mut Bits| bits.code(0b0011_0000, 8); // symbol 0
    let mut bits = Bits {
        bytes: vec![0x78, 0x9c], // zlib header: deflate, 32 KiB window, default level
        used: 0,
    };
    bits.put(1, 1); // BFINAL
    bits.put(1, 2); // BTYPE = 01, fixed Huffman
    let mut remaining = count;
    if remaining > 0 {
        literal_zero(&mut bits);
        remaining -= 1;
    }
    while remaining >= 258 {
        bits.code(0b1100_0101, 8); // length symbol 285 = 258, no extra bits
        bits.code(0, 5); // distance symbol 0 = 1
        remaining -= 258;
    }
    for _ in 0..remaining {
        literal_zero(&mut bits);
    }
    bits.code(0, 7); // end of block, symbol 256
    let mut out = bits.bytes;
    // Adler-32 of `count` zero bytes: a stays 1, b accumulates `count`.
    let adler = ((count as u32 % 65_521) << 16) | 1;
    out.extend_from_slice(&adler.to_be_bytes());
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn world_map_matches_the_captured_reply_body() {
        assert_eq!(world_map(), [0, 0, 0, 0, 0]);
    }

    #[test]
    fn persistent_outfits_has_a_four_byte_magic_and_500_seeds() {
        let body = persistent_outfits();
        assert_eq!(&body[..4], &[0x50, 0x53, 0x54, 0x5A]);
        assert_eq!(&body[4..8], &1i32.to_be_bytes());
        assert_eq!(&body[8..10], &500i16.to_be_bytes());
        assert_eq!(body.len(), 10 + 500 * 8);
    }

    #[test]
    fn persistent_outfit_seeds_are_deterministic_and_distinct() {
        let first = persistent_outfits();
        assert_eq!(first, persistent_outfits());
        assert_ne!(&first[10..18], &first[18..26]);
    }

    #[test]
    fn empty_descriptor_list_is_a_zero_count() {
        assert_eq!(player_zombie_descriptors(), vec![0, 0]);
    }

    #[test]
    fn visited_body_is_two_lengths_and_a_zlib_stream() {
        let body = player_visited();
        assert_eq!(&body[..4], &4_016_016i32.to_be_bytes(), "inflated length");
        let compressed = i32::from_be_bytes(body[4..8].try_into().unwrap()) as usize;
        assert_eq!(body.len(), 8 + compressed);
        assert_eq!(&body[8..10], &[0x78, 0x9c], "zlib header");
        assert!(
            compressed < 30_000,
            "4 MB of zeros must compress, got {compressed}"
        );
        // Adler-32 of N zero bytes is ((N mod 65521) << 16) | 1.
        let adler = u32::from_be_bytes(body[body.len() - 4..].try_into().unwrap());
        assert_eq!(adler, ((4_016_016u32 % 65_521) << 16) | 1);
    }

    #[test]
    fn radio_data_encodes_count_and_ordered_ids() {
        assert_eq!(radio_data(["x"].into_iter()), vec![0, 0, 0, 1, 0, 1, b'x']);
    }
}
