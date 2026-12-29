//! The 42.22.2 IsoRegionWorker chunk update on packet 193.
use crate::services::put_i32;

pub struct Chunk {
    pub x: i32,
    pub y: i32,
    /// One byte per square in z/y/x order, starting at level zero.
    pub flags: Vec<u8>,
}

pub fn encode(stamp: i64, chunks: &[Chunk]) -> Vec<u8> {
    let size = 8 + chunks
        .iter()
        .map(|chunk| 28 + chunk.flags.len())
        .sum::<usize>();
    let mut out = Vec::with_capacity(8 + size);
    out.extend(stamp.to_be_bytes());
    put_i32(&mut out, size as i32);
    put_i32(&mut out, chunks.len() as i32);
    for chunk in chunks {
        put_i32(&mut out, (28 + chunk.flags.len()) as i32);
        put_i32(&mut out, crate::WORLD_VERSION);
        put_i32(&mut out, chunk.x);
        put_i32(&mut out, chunk.y);
        put_i32(&mut out, (12 + chunk.flags.len()) as i32);
        put_i32(&mut out, (chunk.flags.len() / 64) as i32 - 1);
        put_i32(&mut out, chunk.flags.len() as i32);
        out.extend(&chunk.flags);
    }
    out
}
