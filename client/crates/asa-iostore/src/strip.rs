// strip.rs — IoStore v8 path stripper, texture mip-0/mip-0+1 stripper, full .utoc/.ucas repacker, and remote cold-block manifest builder.

use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::io::Write;
use std::path::Path;
use std::time::Instant;

use crate::codec::{Codec, compress_block, io_hash_blake3_160};
use crate::utoc::{
    COMPRESSED_BLOCK_ENTRY_SIZE, COMPRESSION_METHOD_NAME_LEN, CONTAINER_FLAG_COMPRESSED,
    CONTAINER_FLAG_INDEXED, ChunkType, CompressedBlockEntry, DEFAULT_COMPRESSION_BLOCK_SIZE,
    DirectoryFile, IoChunkId, OffsetAndLength, TocEntryMeta, UTOC_HEADER_SIZE, UTOC_VERSION_V8,
    Utoc, UtocHeader, build_perfect_hash_reordered,
};

/// Declarative filter rules for shrinking an ASA IoStore container.
#[derive(Debug, Clone, Default)]
pub struct StripPolicy {
    /// Lowercase path prefixes to drop (e.g., unused DLC maps, non-English localization, movies).
    pub drop_prefixes: Vec<String>,
    /// Lowercase substrings to drop (e.g., `"_localization/"`, `"movies/"`).
    pub drop_contains: Vec<String>,
    /// Keep ONLY chunks whose path matches at least one prefix if non-empty (plus ContainerHeader).
    pub keep_only_prefixes: Vec<String>,
    /// Always keep ContainerHeader (type 6) and ScriptObjects (type 5) so UE5 mounts cleanly.
    pub preserve_structural_chunks: bool,
    /// Strip top N mip levels from texture BulkData (0 = keep all, 1 = drop Mip 0 [75%], 2 = drop Mip 0+1 [93.75%]).
    pub drop_top_mips: u8,
}

impl StripPolicy {
    /// Default single-map private-server profile: keep only `TheIsland` + core `PrimalEarth`/`ASA`/`Engine`,
    /// drop other maps' content, movies, non-English localization, and known duplicated test assets.
    pub fn private_island_profile() -> Self {
        Self {
            drop_prefixes: vec![
                "shootergame/content/maps/aberration/".into(),
                "shootergame/content/maps/extinction/".into(),
                "shootergame/content/maps/scorchedearth/".into(),
                "shootergame/content/maps/genesis/".into(),
                "shootergame/content/maps/lostcolony/".into(),
                "shootergame/content/mods/astraeos/".into(),
                "shootergame/content/mods/thecenter/".into(),
                "shootergame/content/mods/ragnarok/".into(),
                "shootergame/content/mods/valguero/".into(),
                "shootergame/content/aberration/".into(),
                "shootergame/content/extinction/".into(),
                "shootergame/content/genesis/".into(),
                "shootergame/content/genesis2/".into(),
                "shootergame/content/lostcolony/".into(),
                "shootergame/content/scorchedearth/".into(),
                "shootergame/content/packs/".into(),
                "shootergame/content/dragontopia/".into(),
                "shootergame/content/lostisland/".into(),
                "shootergame/content/fjordur/".into(),
                "shootergame/content/movies/".into(),
                "shootergame/content/waterline/asa_test_assets/".into(),
                // Also handle mount="../../../ShooterGame/Content/" relative paths (pakchunk5..7, 11)
                "maps/aberration/".into(),
                "maps/extinction/".into(),
                "maps/scorchedearth/".into(),
                "maps/genesis/".into(),
                "maps/lostcolony/".into(),
                "mods/astraeos/".into(),
                "mods/thecenter/".into(),
                "mods/ragnarok/".into(),
                "mods/valguero/".into(),
                "lostcolony/".into(),
                "aberration/".into(),
                "extinction/".into(),
                "genesis/".into(),
                "genesis2/".into(),
                "scorchedearth/".into(),
                "packs/".into(),
            ],
            drop_contains: vec![
                "/localization/game/zh-".into(),
                "/localization/game/ja/".into(),
                "/localization/game/ko/".into(),
                "/localization/game/ru/".into(),
                "/localization/game/fr/".into(),
                "/localization/game/de/".into(),
                "/localization/game/es".into(),
                "/localization/game/pt-".into(),
                "/localization/game/it/".into(),
                "/localization/game/pl/".into(),
                "/localization/game/tr/".into(),
                "/localization/game/th/".into(),
            ],
            keep_only_prefixes: Vec::new(),
            preserve_structural_chunks: true,
            drop_top_mips: 1,
        }
    }

    pub fn should_keep_path(&self, path: &str, chunk_type: ChunkType) -> bool {
        if self.preserve_structural_chunks
            && matches!(
                chunk_type,
                ChunkType::ContainerHeader | ChunkType::ScriptObjects | ChunkType::ShaderCodeLibrary
            )
        {
            return true;
        }
        let lower = path.to_ascii_lowercase();
        if !self.keep_only_prefixes.is_empty()
            && !self.keep_only_prefixes.iter().any(|p| lower.starts_with(p))
        {
            return false;
        }
        if self.drop_prefixes.iter().any(|p| lower.starts_with(p)) {
            return false;
        }
        if self.drop_contains.iter().any(|s| lower.contains(s)) {
            return false;
        }
        true
    }
}

/// Pure-function UE5 cooked texture mip-chain representation for Mip 0 / Mip 0+1 stripping.
///
/// In UE5 `FTexturePlatformData`, `Mips[0]` is highest resolution (`SizeX x SizeY`), `Mips[1]` is
/// `SizeX/2 x SizeY/2`, etc. For block-compressed GPU formats (BC7/BC3/BC5 = 16 B per 4x4 block;
/// BC1/BC4 = 8 B per 4x4 block), Mip 0 is exactly 75% of chain bytes and Mips 0+1 are 93.75%.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TextureMipLevel {
    pub width: u32,
    pub height: u32,
    pub bulk_offset: u64,
    pub bulk_size: u64,
    pub is_inline: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TextureMipChain {
    pub pixel_format: String,
    pub mips: Vec<TextureMipLevel>,
    pub first_mip_to_serialize: u32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MipStripResult {
    pub new_chain: TextureMipChain,
    pub dropped_mips: u32,
    pub original_bytes: u64,
    pub remaining_bytes: u64,
    pub saved_bytes: u64,
}

/// Build a canonical BC-compressed mip chain for `width x height` down to 4x4 blocks.
pub fn canonical_bc_mip_chain(
    width: u32,
    height: u32,
    pixel_format: &str,
    bytes_per_4x4_block: u64,
) -> TextureMipChain {
    let mut mips = Vec::new();
    let mut w = width;
    let mut h = height;
    let mut off = 0u64;
    while w >= 4 && h >= 4 {
        let bx = (w as u64).div_ceil(4);
        let by = (h as u64).div_ceil(4);
        let size = bx * by * bytes_per_4x4_block;
        let is_inline = w <= 64 && h <= 64;
        mips.push(TextureMipLevel {
            width: w,
            height: h,
            bulk_offset: off,
            bulk_size: size,
            is_inline,
        });
        off += size;
        if w == 4 && h == 4 {
            break;
        }
        w = (w / 2).max(4);
        h = (h / 2).max(4);
    }
    TextureMipChain {
        pixel_format: pixel_format.into(),
        mips,
        first_mip_to_serialize: 0,
    }
}

/// Strip top `drop_count` mips from a texture mip chain while respecting a minimum resolution floor
/// (`min_dim`, e.g., 512 or 1024 so small UI icons/LUTs are never degraded) and re-basing bulk offsets.
pub fn strip_top_mips(
    chain: &TextureMipChain,
    max_dim: u32,
    drop_count: u8,
) -> MipStripResult {
    let original_bytes: u64 = chain.mips.iter().map(|m| m.bulk_size).sum();
    let mut to_drop = 0usize;
    for (idx, mip) in chain.mips.iter().enumerate() {
        // Never drop the last remaining mip or any inline mip.
        if idx + 1 >= chain.mips.len() || mip.is_inline {
            break;
        }
        let exceeds_cap = mip.width > max_dim || mip.height > max_dim;
        let within_drop = to_drop < drop_count as usize;
        if exceeds_cap || within_drop {
            // Do not drop below 512x512 unless cap explicitly demands lower.
            let next = &chain.mips[idx + 1];
            if !exceeds_cap && next.width < 512 && next.height < 512 {
                break;
            }
            to_drop += 1;
        } else {
            break;
        }
    }

    let mut new_mips = Vec::with_capacity(chain.mips.len() - to_drop);
    let mut cur_off = 0u64;
    for m in &chain.mips[to_drop..] {
        let mut nm = m.clone();
        nm.bulk_offset = cur_off;
        cur_off += nm.bulk_size;
        new_mips.push(nm);
    }
    let remaining_bytes = cur_off;
    MipStripResult {
        new_chain: TextureMipChain {
            pixel_format: chain.pixel_format.clone(),
            mips: new_mips,
            first_mip_to_serialize: chain.first_mip_to_serialize + to_drop as u32,
        },
        dropped_mips: to_drop as u32,
        original_bytes,
        remaining_bytes,
        saved_bytes: original_bytes.saturating_sub(remaining_bytes),
    }
}

/// Remote cold-block manifest entry for on-demand `.ucas` streaming over HTTP range requests.
#[derive(Debug, Clone)]
pub struct RemoteColdBlock {
    pub chunk_id_hex: String,
    pub path: String,
    pub uncompressed_len: u64,
    pub io_hash_hex: String,
    pub remote_offset: u64,
    pub remote_compressed_len: u64,
}

#[derive(Debug, Clone)]
pub struct RepackStats {
    pub input_chunks: usize,
    pub kept_chunks: usize,
    pub dropped_chunks: usize,
    pub input_utoc_bytes: u64,
    pub input_ucas_bytes: u64,
    pub output_utoc_bytes: u64,
    pub output_ucas_bytes: u64,
    pub uncompressed_kept_bytes: u64,
    pub codec: Codec,
    pub level: i32,
    pub elapsed_ms: u128,
    pub verified_chunks: usize,
}

/// Full end-to-end UE 5.8.3 `.utoc` + `.ucas` stripper and repacker.
///
/// Decompresses every kept chunk (supporting Oodle Kraken input!), recompresses with `out_codec`,
/// recomputes BLAKE3-160 `FIoHash`, rebuilds a valid v8 `.utoc` with O(1) perfect hash & directory
/// index, writes `out_utoc` + `out_ucas`, and optionally emits a JSONL manifest of dropped/cold chunks
/// so our `VERSION.dll` on-demand streaming hook can fetch them remotely if ever requested.
pub fn repack_container(
    in_utoc_path: &Path,
    in_ucas_path: &Path,
    out_utoc_path: &Path,
    out_ucas_path: &Path,
    policy: &StripPolicy,
    out_codec: Codec,
    level: i32,
    cold_manifest_path: Option<&Path>,
    verify_roundtrip: bool,
) -> Result<RepackStats, String> {
    let t0 = Instant::now();
    let in_utoc = Utoc::from_file(in_utoc_path)?;
    let in_utoc_bytes = std::fs::metadata(in_utoc_path)
        .map_err(|e| e.to_string())?
        .len();
    let in_ucas_bytes = std::fs::metadata(in_ucas_path)
        .map_err(|e| e.to_string())?
        .len();
    let mut in_ucas = File::open(in_ucas_path).map_err(|e| e.to_string())?;

    // Map toc_entry_index -> file path(s) from DirectoryIndex.
    let mut idx_to_paths: HashMap<u32, Vec<String>> = HashMap::new();
    for f in &in_utoc.files {
        idx_to_paths
            .entry(f.toc_entry_index)
            .or_default()
            .push(f.path.clone());
    }

    let mut kept_orig_indices: Vec<usize> = Vec::new();
    let mut dropped_orig_indices: Vec<usize> = Vec::new();

    for i in 0..in_utoc.chunk_ids.len() {
        let ct = in_utoc.chunk_ids[i].chunk_type();
        let keep = match idx_to_paths.get(&(i as u32)) {
            Some(paths) => paths.iter().any(|p| policy.should_keep_path(p, ct)),
            None => policy.preserve_structural_chunks,
        };
        if keep {
            kept_orig_indices.push(i);
        } else {
            dropped_orig_indices.push(i);
        }
    }

    // Build reordered perfect hash for kept chunks so UE5 resolves every chunk in O(1).
    let kept_ids_raw: Vec<IoChunkId> = kept_orig_indices
        .iter()
        .map(|&i| in_utoc.chunk_ids[i])
        .collect();
    let (perm, seeds, overflow) = build_perfect_hash_reordered(&kept_ids_raw);
    let ordered_orig: Vec<usize> = perm.iter().map(|&p| kept_orig_indices[p]).collect();

    let block_size = in_utoc
        .header
        .compression_block_size
        .max(DEFAULT_COMPRESSION_BLOCK_SIZE);
    let mut out_ucas = File::create(out_ucas_path).map_err(|e| e.to_string())?;
    let mut out_blocks: Vec<CompressedBlockEntry> = Vec::new();
    let mut out_ids: Vec<IoChunkId> = Vec::with_capacity(ordered_orig.len());
    let mut out_ols: Vec<OffsetAndLength> = Vec::with_capacity(ordered_orig.len());
    let mut out_metas: Vec<TocEntryMeta> = Vec::with_capacity(ordered_orig.len());
    let mut out_files: Vec<DirectoryFile> = Vec::new();

    let mut logical_offset = 0u64;
    let mut physical_offset = 0u64;
    let mut uncompressed_kept_bytes = 0u64;

    let methods = if out_codec == Codec::None {
        Vec::new()
    } else {
        vec![out_codec.ue_name().to_string()]
    };

    for (new_idx, &orig_idx) in ordered_orig.iter().enumerate() {
        let data = in_utoc.read_chunk(&mut in_ucas, orig_idx)?;
        let chunk_len = data.len() as u64;
        uncompressed_kept_bytes += chunk_len;

        // Align logical offset to block_size boundary (standard UE5 IoStore chunk alignment).
        let chunk_logical_off = logical_offset;
        let bs = block_size as usize;
        let mut cursor = 0usize;
        if data.is_empty() {
            // Zero-length chunk takes 0 blocks.
        } else {
            while cursor < data.len() {
                let end = (cursor + bs).min(data.len());
                let slice = &data[cursor..end];
                let (payload, method_idx) = if out_codec == Codec::None {
                    (slice.to_vec(), 0u8)
                } else {
                    let comp = compress_block(out_codec, slice, level)?;
                    if comp.len() < slice.len() {
                        (comp, 1u8)
                    } else {
                        (slice.to_vec(), 0u8)
                    }
                };
                out_ucas.write_all(&payload).map_err(|e| e.to_string())?;
                out_blocks.push(CompressedBlockEntry {
                    offset: physical_offset,
                    compressed_size: payload.len() as u32,
                    uncompressed_size: slice.len() as u32,
                    compression_method_index: method_idx,
                });
                physical_offset += payload.len() as u64;
                logical_offset += block_size as u64;
                cursor = end;
            }
        }

        out_ids.push(in_utoc.chunk_ids[orig_idx]);
        out_ols.push(OffsetAndLength {
            offset: chunk_logical_off,
            length: chunk_len,
        });
        let flags = in_utoc
            .metas
            .get(orig_idx)
            .map(|m| m.flags)
            .unwrap_or(if out_codec == Codec::None { 0 } else { 1 });
        out_metas.push(TocEntryMeta {
            io_hash: io_hash_blake3_160(&data),
            flags,
        });
        if let Some(paths) = idx_to_paths.get(&(orig_idx as u32)) {
            for p in paths {
                out_files.push(DirectoryFile {
                    path: p.clone(),
                    toc_entry_index: new_idx as u32,
                });
            }
        }
    }
    out_ucas.flush().map_err(|e| e.to_string())?;

    // Emit cold-block manifest for dropped chunks if requested (for remote HTTP streaming hook).
    if let Some(manifest_path) = cold_manifest_path {
        let mut mf = File::create(manifest_path).map_err(|e| e.to_string())?;
        for &orig_idx in &dropped_orig_indices {
            let id = in_utoc.chunk_ids[orig_idx];
            let ol = in_utoc.offset_lengths[orig_idx];
            let hash = in_utoc
                .metas
                .get(orig_idx)
                .map(|m| hex_bytes(&m.io_hash))
                .unwrap_or_default();
            let path = idx_to_paths
                .get(&(orig_idx as u32))
                .and_then(|v| v.first())
                .map(String::as_str)
                .unwrap_or("");
            writeln!(
                mf,
                "{{\"chunk_id\":\"{}\",\"type\":\"{}\",\"len\":{},\"io_hash\":\"{}\",\"path\":\"{}\"}}",
                hex_bytes(&id.raw),
                id.chunk_type().name(),
                ol.length,
                hash,
                path.replace('\"', "\\\"")
            )
            .map_err(|e| e.to_string())?;
        }
    }

    let mut container_flags = 0u8;
    if !methods.is_empty() {
        container_flags |= CONTAINER_FLAG_COMPRESSED;
    }
    if !out_files.is_empty() {
        container_flags |= CONTAINER_FLAG_INDEXED;
    }

    let out_utoc = Utoc {
        header: UtocHeader {
            version: UTOC_VERSION_V8,
            header_size: UTOC_HEADER_SIZE,
            entry_count: out_ids.len() as u32,
            compressed_block_count: out_blocks.len() as u32,
            compressed_block_entry_size: COMPRESSED_BLOCK_ENTRY_SIZE,
            compression_method_count: methods.len() as u32,
            compression_method_name_len: COMPRESSION_METHOD_NAME_LEN,
            compression_block_size: block_size,
            directory_index_size: 0,
            partition_count: 1,
            container_id: in_utoc.header.container_id,
            encryption_key_guid: [0u8; 16],
            container_flags,
            perfect_hash_seeds_count: seeds.len() as u32,
            partition_size: u64::MAX,
            overflow_count: overflow.len() as u32,
        },
        chunk_ids: out_ids,
        offset_lengths: out_ols,
        perfect_hash_seeds: seeds,
        overflow_indices: overflow,
        compression_blocks: out_blocks,
        compression_methods: methods,
        mount_point: in_utoc.mount_point.clone(),
        files: out_files,
        metas: out_metas,
    };
    out_utoc.write_to_file(out_utoc_path)?;

    let output_utoc_bytes = std::fs::metadata(out_utoc_path)
        .map_err(|e| e.to_string())?
        .len();
    let output_ucas_bytes = std::fs::metadata(out_ucas_path)
        .map_err(|e| e.to_string())?
        .len();

    let mut verified_chunks = 0usize;
    if verify_roundtrip {
        let reparsed = Utoc::from_file(out_utoc_path)?;
        let mut r_ucas = File::open(out_ucas_path).map_err(|e| e.to_string())?;
        // Verify every single kept chunk's perfect-hash lookup + decompressed BLAKE3-160 hash!
        let mut seen = HashSet::new();
        for (i, id) in reparsed.chunk_ids.iter().enumerate() {
            if reparsed.lookup_chunk_index(id) != Some(i) {
                return Err(format!("perfect hash lookup failed on repacked chunk {i}"));
            }
            if !reparsed.verify_chunk_hash(&mut r_ucas, i)? {
                return Err(format!("BLAKE3-160 hash verification failed on repacked chunk {i}"));
            }
            seen.insert(i);
            verified_chunks += 1;
        }
    }

    Ok(RepackStats {
        input_chunks: in_utoc.chunk_ids.len(),
        kept_chunks: ordered_orig.len(),
        dropped_chunks: dropped_orig_indices.len(),
        input_utoc_bytes: in_utoc_bytes,
        input_ucas_bytes: in_ucas_bytes,
        output_utoc_bytes,
        output_ucas_bytes,
        uncompressed_kept_bytes,
        codec: out_codec,
        level,
        elapsed_ms: t0.elapsed().as_millis(),
        verified_chunks,
    })
}

fn hex_bytes(b: &[u8]) -> String {
    let mut s = String::with_capacity(b.len() * 2);
    for &byte in b {
        use std::fmt::Write;
        let _ = write!(&mut s, "{byte:02x}");
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mip_stripping_exact_math_4k_bc7() {
        let chain = canonical_bc_mip_chain(4096, 4096, "PF_BC7", 16);
        let total: u64 = chain.mips.iter().map(|m| m.bulk_size).sum();
        assert_eq!(chain.mips[0].bulk_size, 16 * 1024 * 1024); // 16 MiB
        assert_eq!(total, 22_369_616); // exact 4/3 geometric sum down to 4x4

        // Drop Mip 0 (cap 2048): ~75% byte savings!
        let r1 = strip_top_mips(&chain, 2048, 1);
        assert_eq!(r1.dropped_mips, 1);
        assert_eq!(r1.new_chain.mips[0].width, 2048);
        assert_eq!(r1.new_chain.first_mip_to_serialize, 1);
        let pct1 = (r1.saved_bytes as f64 / r1.original_bytes as f64) * 100.0;
        assert!((pct1 - 75.0).abs() < 0.01, "expected 75.0% saved, got {pct1:.4}%");

        // Drop Mip 0+1 (cap 1024): ~93.75% byte savings!
        let r2 = strip_top_mips(&chain, 1024, 2);
        assert_eq!(r2.dropped_mips, 2);
        assert_eq!(r2.new_chain.mips[0].width, 1024);
        let pct2 = (r2.saved_bytes as f64 / r2.original_bytes as f64) * 100.0;
        assert!((pct2 - 93.75).abs() < 0.01, "expected 93.75% saved, got {pct2:.4}%");
    }

    #[test]
    fn mip_stripping_preserves_small_ui_textures() {
        let ui = canonical_bc_mip_chain(512, 512, "PF_BC7", 16);
        let res = strip_top_mips(&ui, 2048, 1);
        assert_eq!(res.dropped_mips, 0);
        assert_eq!(res.saved_bytes, 0);
        assert_eq!(res.new_chain.mips[0].width, 512);
    }

    #[test]
    fn repack_real_ue583_pakchunk11_zstd_and_strip_roundtrip() {
        let in_utoc = Path::new(
            r"C:\Users\Jk101\asa-server\server\ShooterGame\Content\Paks\pakchunk11-WindowsServer.utoc",
        );
        let in_ucas = Path::new(
            r"C:\Users\Jk101\asa-server\server\ShooterGame\Content\Paks\pakchunk11-WindowsServer.ucas",
        );
        if !in_utoc.exists() {
            return;
        }
        let tmp = std::env::temp_dir().join("asa-iostore-test-repack");
        let _ = std::fs::create_dir_all(&tmp);
        let out_utoc = tmp.join("repacked.utoc");
        let out_ucas = tmp.join("repacked.ucas");
        let cold_manifest = tmp.join("cold-blocks.jsonl");

        // 1. Full lossless Zstd-9 repack of all 1,152 real UE 5.8.3 chunks + 100% BLAKE3-160 verification!
        let keep_all = StripPolicy {
            preserve_structural_chunks: true,
            ..Default::default()
        };
        let stats_all = repack_container(
            in_utoc,
            in_ucas,
            &out_utoc,
            &out_ucas,
            &keep_all,
            Codec::Zstd,
            9,
            None,
            true,
        )
        .expect("repack all real chunks with Zstd-9");
        assert_eq!(stats_all.kept_chunks, 1152);
        assert_eq!(stats_all.verified_chunks, 1152);
        assert!(stats_all.output_ucas_bytes < stats_all.uncompressed_kept_bytes);

        // 2. Strip LostColony/Environment/TwilightForest & Tundra -> prove dramatic shrink + valid cold manifest!
        let strip_some = StripPolicy {
            drop_prefixes: vec![
                "lostcolony/environment/twilightforest/".into(),
                "lostcolony/environment/tundra/".into(),
            ],
            preserve_structural_chunks: true,
            ..Default::default()
        };
        let stats_stripped = repack_container(
            in_utoc,
            in_ucas,
            &out_utoc,
            &out_ucas,
            &strip_some,
            Codec::Zlib,
            6,
            Some(&cold_manifest),
            true,
        )
        .expect("strip & repack with native UE 5.8.3 Zlib");
        assert!(stats_stripped.dropped_chunks > 100);
        assert_eq!(stats_stripped.verified_chunks, stats_stripped.kept_chunks);
        assert!(stats_stripped.output_ucas_bytes < stats_all.output_ucas_bytes);
        assert!(cold_manifest.exists());

        let _ = std::fs::remove_dir_all(&tmp);
    }
}
