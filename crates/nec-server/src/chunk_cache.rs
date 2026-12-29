//! Cache only the final serialization, including client-specific overlays.
use flate2::{write::ZlibEncoder, Compression, Crc};
use std::io::{self, Write};

struct Entry {
    blob: Box<[u8]>,
    stream: Box<[u8]>,
}

pub(crate) struct ChunkCache {
    slots: Vec<Option<Entry>>,
    encoder: ZlibEncoder<Vec<u8>>,
    oversized: Vec<u8>,
}

impl Default for ChunkCache {
    fn default() -> Self {
        Self {
            slots: (0..1024).map(|_| None).collect(),
            encoder: ZlibEncoder::new(Vec::new(), Compression::fast()),
            oversized: Vec::new(),
        }
    }
}

impl ChunkCache {
    /// Stock compares the whole file, including its embedded payload checksum.
    /// None means the client already has it. Still run chunk activation.
    pub fn encode(&mut self, blob: Vec<u8>, client_crc: i64) -> io::Result<Option<&[u8]>> {
        let mut crc = Crc::new();
        crc.update(&blob);
        if client_crc != 0 && client_crc == i64::from(crc.sum()) {
            return Ok(None);
        }
        let index = crc.sum() as usize % self.slots.len();
        let slot = &mut self.slots[index];
        // Collisions must never expose another player's view of storage.
        if !slot.as_ref().is_some_and(|entry| *entry.blob == blob) {
            self.encoder.write_all(&blob)?;
            let stream = self.encoder.reset(Vec::new())?;
            // At most 16 MiB of cached data. Don't evict for large custom chunks.
            if blob.len() + stream.len() > 16384 {
                self.oversized = stream;
                return Ok(Some(&self.oversized));
            }
            *slot = Some(Entry {
                blob: blob.into_boxed_slice(),
                stream: stream.into_boxed_slice(),
            });
        }
        Ok(slot.as_ref().map(|entry| entry.stream.as_ref()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Read;

    #[test]
    fn chunk_cache_checks_bytes_and_only_skips_matching_full_file_crc() {
        let mut cache = ChunkCache::default();
        cache.slots.truncate(1);
        let blob = vec![3; 4096];
        let first = cache.encode(blob.clone(), 0).unwrap().unwrap();
        assert!(first.len() < 100);
        let addr = first.as_ptr();
        assert_eq!(
            cache.encode(blob.clone(), 0).unwrap().unwrap().as_ptr(),
            addr
        );
        let crc = i64::from(nec_proto::chunk::crc32(&blob));
        assert!(cache.encode(blob.clone(), crc).unwrap().is_none());
        for data in [vec![4; 4096], vec![7; 70000], blob] {
            let stream = cache.encode(data.clone(), 0).unwrap().unwrap();
            let mut out = Vec::new();
            flate2::read::ZlibDecoder::new(stream)
                .read_to_end(&mut out)
                .unwrap();
            assert_eq!(out, data);
        }
    }
}
