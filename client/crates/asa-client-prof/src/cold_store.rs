// cold_store.rs — On-demand .ucas cold-block streaming skeleton (maps virtual block offsets -> remote Zstd range fetch).

use std::collections::HashMap;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ColdBlockDesc {
    pub chunk_id_hex: String,
    pub logical_offset: u64,
    pub uncompressed_len: u32,
    pub remote_offset: u64,
    pub remote_compressed_len: u32,
    pub is_zstd: bool,
}

/// Pure routing table used by the `VERSION.dll` `FIoStoreReader` / `ReadFile` hook.
/// Local hot blocks (active map + core assets) pass directly to NVMe; cold blocks (unused DLC
/// creatures/cosmetics) are fetched on demand via HTTP byte-range and decompressed with Zstd.
#[derive(Debug, Default)]
pub struct ColdBlockRouter {
    /// Sorted by `logical_offset` for O(log N) lookup on every virtual `.ucas` read.
    blocks: Vec<ColdBlockDesc>,
    by_chunk_id: HashMap<String, usize>,
    pub local_hits: u64,
    pub remote_fetches: u64,
    pub remote_bytes_fetched: u64,
}

impl ColdBlockRouter {
    pub fn from_entries(mut entries: Vec<ColdBlockDesc>) -> Self {
        entries.sort_by_key(|e| e.logical_offset);
        let mut by_chunk_id = HashMap::with_capacity(entries.len());
        for (i, e) in entries.iter().enumerate() {
            by_chunk_id.insert(e.chunk_id_hex.clone(), i);
        }
        Self {
            blocks: entries,
            by_chunk_id,
            local_hits: 0,
            remote_fetches: 0,
            remote_bytes_fetched: 0,
        }
    }

    pub fn lookup_offset(&self, offset: u64) -> Option<&ColdBlockDesc> {
        let idx = self
            .blocks
            .binary_search_by_key(&offset, |b| b.logical_offset)
            .ok()?;
        Some(&self.blocks[idx])
    }

    pub fn lookup_chunk(&self, chunk_id_hex: &str) -> Option<&ColdBlockDesc> {
        self.by_chunk_id.get(chunk_id_hex).map(|&i| &self.blocks[i])
    }

    /// Resolve a virtual `.ucas` block read using a pluggable remote range fetcher `fetch(remote_off, len)`.
    pub fn serve_block<F>(&mut self, offset: u64, fetch: F) -> Result<Option<Vec<u8>>, String>
    where
        F: FnOnce(u64, u32) -> Result<Vec<u8>, String>,
    {
        let Some(desc) = self.lookup_offset(offset).cloned() else {
            self.local_hits += 1;
            return Ok(None); // Not a cold block -> pass straight through to local NVMe `.ucas`
        };
        let wire = fetch(desc.remote_offset, desc.remote_compressed_len)?;
        self.remote_fetches += 1;
        self.remote_bytes_fetched += wire.len() as u64;
        if desc.is_zstd {
            use std::io::Read;
            let mut dec = ruzstd::decoding::StreamingDecoder::new(wire.as_slice())
                .map_err(|e| format!("cold zstd init failed: {e}"))?;
            let mut decoded = Vec::with_capacity(desc.uncompressed_len as usize);
            dec.read_to_end(&mut decoded)
                .map_err(|e| format!("cold zstd decode failed: {e}"))?;
            Ok(Some(decoded))
        } else {
            Ok(Some(wire))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn routes_local_passthrough_and_decodes_remote_zstd_cold_block() {
        let payload = vec![0x5Au8; 65_536];
        let zstd_wire = ruzstd::encoding::compress_to_vec(
            payload.as_slice(),
            ruzstd::encoding::CompressionLevel::Fastest,
        );
        let desc = ColdBlockDesc {
            chunk_id_hex: "010203040506070800000001".into(),
            logical_offset: 0x1000_0000,
            uncompressed_len: payload.len() as u32,
            remote_offset: 4096,
            remote_compressed_len: zstd_wire.len() as u32,
            is_zstd: true,
        };
        let mut router = ColdBlockRouter::from_entries(vec![desc]);

        // Hot local offset passes straight through (None)
        let hot = router
            .serve_block(0x0000_0000, |_, _| panic!("must not fetch local block"))
            .unwrap();
        assert!(hot.is_none());
        assert_eq!(router.local_hits, 1);

        // Cold offset fetches remote Zstd range and returns exact 64 KiB decompressed bytes
        let cold = router
            .serve_block(0x1000_0000, |off, len| {
                assert_eq!(off, 4096);
                assert_eq!(len as usize, zstd_wire.len());
                Ok(zstd_wire.clone())
            })
            .unwrap()
            .expect("cold block bytes");
        assert_eq!(cold, payload);
        assert_eq!(router.remote_fetches, 1);
        assert_eq!(router.remote_bytes_fetched, zstd_wire.len() as u64);
    }
}
