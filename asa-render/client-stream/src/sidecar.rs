//! Verified read-only synthetic header sidecar loader (`.header-blocks.{json,bin}`) for multi-container
//! virtual `.ucas` streaming. Serves patched/synthetic blocks (e.g. `FIoContainerHeader` for
//! `pakchunk0-Windows`, `pakchunk98-Windows`, `pakchunk99-Windows`) directly from verified RAM
//! with 0 upstream origin round trips and 0 L2 disk cache pressure.

use crate::utoc::IoStoreContainer;
use serde::Deserialize;
use std::collections::HashMap;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

#[derive(Debug, Deserialize)]
struct SidecarManifest {
    version: u32,
    #[serde(default)]
    container: String,
    #[serde(default)]
    entries: Vec<SidecarEntry>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct SidecarEntry {
    block_idx: usize,
    offset: u64,
    compressed_size: u32,
    bin_offset: usize,
    sha256: String,
}

/// Verified in-memory synthetic block store for a single IoStore container.
#[derive(Debug, Clone)]
pub struct ContainerSidecar {
    pub container_name: String,
    pub json_path: PathBuf,
    blocks: HashMap<usize, Vec<u8>>,
    total_bytes: u64,
}

impl ContainerSidecar {
    /// Load and SHA-256 verify `<stem>.header-blocks.{json,bin}` for `container`.
    /// Searches `sidecar_dir` first (if provided), then sibling to `container.utoc_path`.
    /// Returns `Ok(None)` if no sidecar exists; fails closed on corrupt/mismatched SHA-256.
    pub fn load_for_container(container: &IoStoreContainer, sidecar_dir: Option<&Path>) -> io::Result<Option<Self>> {
        let json_name = format!("{}.header-blocks.json", container.name);
        let mut candidates = Vec::new();
        if let Some(dir) = sidecar_dir {
            candidates.push(dir.join(&json_name));
        }
        if let Some(parent) = container.utoc_path.parent() {
            let sib = parent.join(&json_name);
            if !candidates.contains(&sib) {
                candidates.push(sib);
            }
        }
        for json_path in candidates {
            if json_path.is_file() {
                return Self::load_from_json(container, &json_path).map(Some);
            }
        }
        Ok(None)
    }

    /// Load and strictly SHA-256 verify a sidecar manifest + binary payload against `container`'s `.utoc` table.
    pub fn load_from_json(container: &IoStoreContainer, json_path: &Path) -> io::Result<Self> {
        let raw_json = fs::read_to_string(json_path)?;
        let manifest: SidecarManifest = serde_json::from_str(&raw_json).map_err(|e| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                format!("malformed sidecar {}: {e}", json_path.display()),
            )
        })?;
        if manifest.version != 1 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!(
                    "unsupported sidecar version {} in {}",
                    manifest.version,
                    json_path.display()
                ),
            ));
        }
        let bin_path = json_path.with_extension("bin");
        let bin_buf = fs::read(&bin_path).map_err(|e| {
            io::Error::new(
                e.kind(),
                format!("failed reading sidecar payload {}: {e}", bin_path.display()),
            )
        })?;

        let mut blocks = HashMap::with_capacity(manifest.entries.len());
        let mut total_bytes = 0u64;
        for ent in manifest.entries {
            let Some(utoc_blk) = container.compression_blocks.get(ent.block_idx) else {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!(
                        "sidecar {} references out-of-range block_idx {} (max {})",
                        json_path.display(),
                        ent.block_idx,
                        container.compression_blocks.len()
                    ),
                ));
            };
            if utoc_blk.offset != ent.offset || utoc_blk.compressed_size != ent.compressed_size {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!(
                        "sidecar {} block {} metadata mismatch vs .utoc (off={} vs {}, size={} vs {})",
                        json_path.display(),
                        ent.block_idx,
                        ent.offset,
                        utoc_blk.offset,
                        ent.compressed_size,
                        utoc_blk.compressed_size
                    ),
                ));
            }
            let end = ent
                .bin_offset
                .checked_add(ent.compressed_size as usize)
                .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "sidecar bin_offset overflow"))?;
            let Some(slice) = bin_buf.get(ent.bin_offset..end) else {
                return Err(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    format!(
                        "sidecar {} block {} truncated in {}",
                        json_path.display(),
                        ent.block_idx,
                        bin_path.display()
                    ),
                ));
            };
            let actual_sha = sha256_hex(slice);
            if !actual_sha.eq_ignore_ascii_case(&ent.sha256) {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!(
                        "sidecar {} block {} SHA-256 mismatch: got {actual_sha}, expected {}",
                        json_path.display(),
                        ent.block_idx,
                        ent.sha256
                    ),
                ));
            }
            // Store padded to the 16-byte aligned slot length so range reads preserve exact zero padding.
            let slot_len = container.block_slot_len(ent.block_idx) as usize;
            let mut slot = vec![0u8; slot_len.max(slice.len())];
            slot[..slice.len()].copy_from_slice(slice);
            total_bytes += slice.len() as u64;
            blocks.insert(ent.block_idx, slot);
        }

        let name = if manifest.container.is_empty() {
            container.name.clone()
        } else {
            manifest.container
        };
        Ok(Self {
            container_name: name,
            json_path: json_path.to_path_buf(),
            blocks,
            total_bytes,
        })
    }

    #[inline]
    pub fn get_slot(&self, block_idx: usize) -> Option<&[u8]> {
        self.blocks.get(&block_idx).map(|v| v.as_slice())
    }

    #[inline]
    pub fn block_count(&self) -> usize {
        self.blocks.len()
    }

    #[inline]
    pub fn total_bytes(&self) -> u64 {
        self.total_bytes
    }
}

/// Zero-dependency FIPS 180-4 SHA-256 for verifying `.header-blocks.json` integrity on load.
pub fn sha256(data: &[u8]) -> [u8; 32] {
    const K: [u32; 64] = [
        0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4, 0xab1c5ed5, 0xd807aa98,
        0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe, 0x9bdc06a7, 0xc19bf174, 0xe49b69c1, 0xefbe4786,
        0x0fc19dc6, 0x240ca1cc, 0x2de92c6f, 0x4a7484aa, 0x5cb0a9dc, 0x76f988da, 0x983e5152, 0xa831c66d, 0xb00327c8,
        0xbf597fc7, 0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967, 0x27b70a85, 0x2e1b2138, 0x4d2c6dfc, 0x53380d13,
        0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85, 0xa2bfe8a1, 0xa81a664b, 0xc24b8b70, 0xc76c51a3, 0xd192e819,
        0xd6990624, 0xf40e3585, 0x106aa070, 0x19a4c116, 0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a,
        0x5b9cca4f, 0x682e6ff3, 0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7,
        0xc67178f2,
    ];
    let mut h: [u32; 8] = [
        0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab, 0x5be0cd19,
    ];
    let bit_len = (data.len() as u64).wrapping_mul(8);
    let mut msg = Vec::with_capacity(((data.len() + 9 + 63) / 64) * 64);
    msg.extend_from_slice(data);
    msg.push(0x80);
    while (msg.len() % 64) != 56 {
        msg.push(0);
    }
    msg.extend_from_slice(&bit_len.to_be_bytes());

    let mut w = [0u32; 64];
    for chunk in msg.chunks_exact(64) {
        for i in 0..16 {
            w[i] = u32::from_be_bytes(chunk[i * 4..i * 4 + 4].try_into().unwrap());
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16].wrapping_add(s0).wrapping_add(w[i - 7]).wrapping_add(s1);
        }
        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut hh] = h;
        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let t1 = hh
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(K[i])
                .wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let t2 = s0.wrapping_add(maj);
            hh = g;
            g = f;
            f = e;
            e = d.wrapping_add(t1);
            d = c;
            c = b;
            b = a;
            a = t1.wrapping_add(t2);
        }
        h[0] = h[0].wrapping_add(a);
        h[1] = h[1].wrapping_add(b);
        h[2] = h[2].wrapping_add(c);
        h[3] = h[3].wrapping_add(d);
        h[4] = h[4].wrapping_add(e);
        h[5] = h[5].wrapping_add(f);
        h[6] = h[6].wrapping_add(g);
        h[7] = h[7].wrapping_add(hh);
    }

    let mut out = [0u8; 32];
    for (i, word) in h.iter().enumerate() {
        out[i * 4..i * 4 + 4].copy_from_slice(&word.to_be_bytes());
    }
    out
}

pub fn sha256_hex(data: &[u8]) -> String {
    let digest = sha256(data);
    let mut s = String::with_capacity(64);
    for b in digest {
        use std::fmt::Write as _;
        let _ = write!(&mut s, "{b:02x}");
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::utoc::{CompressionBlockEntry, TocHeader};

    #[test]
    fn sha256_matches_nist_vectors() {
        assert_eq!(
            sha256_hex(b""),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
        assert_eq!(
            sha256_hex(b"abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }

    fn dummy_container(dir: &Path, name: &str, blocks: Vec<CompressionBlockEntry>) -> IoStoreContainer {
        let max_end = blocks
            .iter()
            .map(|b| b.offset + b.compressed_size as u64)
            .max()
            .unwrap_or(0);
        IoStoreContainer {
            name: name.to_string(),
            utoc_path: dir.join(format!("{name}.utoc")),
            ucas_path: dir.join(format!("{name}.ucas")),
            utoc_size: 144,
            ucas_size: 0,
            virtual_ucas_size: (max_end + 15) & !15,
            header: TocHeader {
                version: 8,
                header_size: 144,
                entry_count: 1,
                compressed_block_entry_count: blocks.len() as u32,
                compressed_block_entry_size: 12,
                compression_method_name_count: 0,
                compression_method_name_length: 0,
                compression_block_size: 65536,
                directory_index_size: 0,
                partition_count: 1,
                container_id: 1,
                container_flags: 0,
                chunk_perfect_hash_seeds_count: 0,
                partition_size: 0,
                chunks_without_perfect_hash_count: 0,
            },
            chunk_ids: Vec::new(),
            offset_lengths: Vec::new(),
            compression_blocks: blocks,
            compression_methods: Vec::new(),
            mount_point: String::new(),
            files: Vec::new(),
            chunk_metas: Vec::new(),
        }
    }

    #[test]
    fn sidecar_loads_verifies_sha256_and_rejects_corruption() {
        let dir = std::env::temp_dir().join(format!("asa_sidecar_test_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();

        let container = dummy_container(
            &dir,
            "pakchunk0-Windows",
            vec![
                CompressionBlockEntry {
                    offset: 0,
                    compressed_size: 64,
                    uncompressed_size: 64,
                    compression_method_index: 0,
                },
                CompressionBlockEntry {
                    offset: 64,
                    compressed_size: 19,
                    uncompressed_size: 19,
                    compression_method_index: 0,
                },
            ],
        );

        let payload = vec![0x5Au8; 19];
        let sha = sha256_hex(&payload);
        fs::write(dir.join("pakchunk0-Windows.header-blocks.bin"), &payload).unwrap();
        let json = serde_json::json!({
            "version": 1,
            "container": "pakchunk0-Windows",
            "blockCount": 1,
            "entries": [{
                "blockIdx": 1,
                "offset": 64,
                "compressedSize": 19,
                "binOffset": 0,
                "sha256": sha,
            }]
        });
        fs::write(
            dir.join("pakchunk0-Windows.header-blocks.json"),
            serde_json::to_vec(&json).unwrap(),
        )
        .unwrap();

        let loaded = ContainerSidecar::load_for_container(&container, None)
            .unwrap()
            .expect("sidecar loaded");
        assert_eq!(loaded.block_count(), 1);
        assert_eq!(loaded.total_bytes(), 19);
        let slot = loaded.get_slot(1).expect("block 1 present");
        assert_eq!(slot.len(), 32); // 16-byte aligned slot!
        assert_eq!(&slot[..19], &payload[..]);
        assert!(slot[19..].iter().all(|&b| b == 0));

        // Tamper 1 byte in .bin -> fail closed on SHA-256 mismatch!
        let mut bad = payload.clone();
        bad[0] ^= 0xff;
        fs::write(dir.join("pakchunk0-Windows.header-blocks.bin"), &bad).unwrap();
        let err = ContainerSidecar::load_for_container(&container, None).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidData);
        assert!(err.to_string().contains("SHA-256 mismatch"), "{err}");

        let _ = fs::remove_dir_all(&dir);
    }
}
