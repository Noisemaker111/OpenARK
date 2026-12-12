//! `asatool utoc` commands: summary/find formatting over `crate::utoc::UtocView`.

use std::collections::BTreeMap;
use std::path::Path;
use std::time::Instant;

use crate::mmap::MmapFile;

use super::{chunk_type_label, UtocView};

#[derive(Debug, Default, Clone)]
pub struct DirStats {
    pub files: u64,
    pub compressed_bytes: u64,
    pub uncompressed_bytes: u64,
}

#[derive(Debug, Clone)]
pub struct FindMatch {
    pub path: String,
    pub toc_index: u32,
    pub chunk_id_u64: u64,
    pub chunk_type: &'static str,
    pub offset: u64,
    pub compressed_bytes: u64,
    pub uncompressed_bytes: u64,
}

#[inline]
fn contains_ascii_ci(hay: &str, needle_lower: &[u8]) -> bool {
    needle_lower.is_empty()
        || (needle_lower.len() <= hay.len()
            && hay
                .as_bytes()
                .windows(needle_lower.len())
                .any(|w| w.eq_ignore_ascii_case(needle_lower)))
}

/// Top-level breakdown key: 3 segments under `ShooterGame/Content/` or `Engine/Content/`, else first 2.
fn top_dir_bucket(p: &str) -> &str {
    let target = if p.starts_with("ShooterGame/Content/") || p.starts_with("Engine/Content/") {
        3
    } else {
        2
    };
    let mut slashes = 0usize;
    let mut last = None;
    for (idx, b) in p.bytes().enumerate() {
        if b == b'/' {
            slashes += 1;
            last = Some(idx);
            if slashes == target {
                return &p[..idx];
            }
        }
    }
    last.map_or("<root>", |s| &p[..s])
}

pub fn search_utoc(view: &UtocView<'_>, patterns: &[String], limit: usize) -> Result<(usize, Vec<FindMatch>), String> {
    let dir = view.parse_directory()?;
    let lowered: Vec<Vec<u8>> = patterns
        .iter()
        .map(|p| p.as_bytes().iter().map(|b| b.to_ascii_lowercase()).collect())
        .collect();
    let (mut total, mut results) = (0usize, Vec::new());
    dir.for_each_file(|full_path, toc_idx| {
        if lowered.iter().all(|pat| contains_ascii_ci(full_path, pat)) {
            total += 1;
            if results.len() < limit {
                let (chunk_id_u64, chunk_type) = view
                    .chunk_id(toc_idx as usize)
                    .map_or((0, "Unknown"), |c| (c.id_u64(), chunk_type_label(&c)));
                let (offset, uncomp, comp) = view
                    .offset_length(toc_idx as usize)
                    .map_or((0, 0, 0), |o| (o.offset, o.length, view.chunk_compressed_bytes(o)));
                results.push(FindMatch {
                    path: full_path.to_string(),
                    toc_index: toc_idx,
                    chunk_id_u64,
                    chunk_type,
                    offset,
                    compressed_bytes: comp,
                    uncompressed_bytes: uncomp,
                });
            }
        }
    });
    Ok((total, results))
}

fn fmt_bytes_human(b: u64) -> String {
    const GIB: f64 = 1024.0 * 1024.0 * 1024.0;
    if b as f64 >= GIB {
        format!("{:.2} GB", b as f64 / GIB)
    } else if b as f64 >= 1024.0 * 1024.0 {
        format!("{:.2} MB", b as f64 / (1024.0 * 1024.0))
    } else if b as f64 >= 1024.0 {
        format!("{:.1} KB", b as f64 / 1024.0)
    } else {
        format!("{b} B")
    }
}

pub fn run_utoc_summary(path: &Path) -> Result<(), String> {
    let t0 = Instant::now();
    let mmap = MmapFile::open(path)?;
    let view = UtocView::parse(mmap.as_slice())?;
    let h = &view.header;
    let mut type_counts: BTreeMap<&'static str, u64> = BTreeMap::new();
    for i in 0..h.entry_count as usize {
        if let Some(cid) = view.chunk_id(i) {
            *type_counts.entry(chunk_type_label(&cid)).or_insert(0) += 1;
        }
    }
    let mut dir_buckets: BTreeMap<String, DirStats> = BTreeMap::new();
    let (mut indexed_files, mut mount_point) = (0usize, String::new());
    if h.directory_index_size > 0 {
        let dir = view.parse_directory()?;
        indexed_files = dir.file_count();
        mount_point = dir.mount_point.to_string();
        dir.for_each_file(|full_path, toc_idx| {
            let entry = dir_buckets.entry(top_dir_bucket(full_path).to_string()).or_default();
            entry.files += 1;
            if let Some(ol) = view.offset_length(toc_idx as usize) {
                entry.uncompressed_bytes += ol.length;
                entry.compressed_bytes += view.chunk_compressed_bytes(ol);
            }
        });
    }
    let elapsed_ms = t0.elapsed().as_secs_f64() * 1000.0;
    let ratio = if view.total_uncompressed_bytes > 0 {
        view.total_compressed_bytes as f64 / view.total_uncompressed_bytes as f64 * 100.0
    } else {
        0.0
    };
    let mut codec_parts = Vec::new();
    if let Some(&n) = view.codec_block_counts.first() {
        if n > 0 {
            codec_parts.push(format!("None({n})"));
        }
    }
    for (i, m) in view.compression_methods.iter().enumerate() {
        codec_parts.push(format!(
            "{m}({})",
            view.codec_block_counts.get(i + 1).copied().unwrap_or(0)
        ));
    }
    if codec_parts.is_empty() {
        codec_parts.push("None".into());
    }
    let part_sz = if h.partition_size >= (1u64 << 60) {
        "unbounded".into()
    } else {
        fmt_bytes_human(h.partition_size)
    };
    println!("=== UTOC SUMMARY: {} ({:.1} ms) ===", path.display(), elapsed_ms);
    println!(
        "  version=v{}  container_id=0x{:016X}  toc_size={}  partitions={} (part_sz={})",
        h.version,
        h.container_id,
        fmt_bytes_human(mmap.as_slice().len() as u64),
        h.partition_count,
        part_sz
    );
    println!(
        "  chunks={}  blocks={} (blk_sz={} KB)  indexed_files={}  mount=\"{}\"",
        h.entry_count,
        h.compressed_block_count,
        h.compression_block_size / 1024,
        indexed_files,
        mount_point
    );
    println!(
        "  flags: compressed={} encrypted={} signed={} indexed={} (0x{:02X})",
        h.is_compressed(),
        h.is_encrypted(),
        h.is_signed(),
        h.is_indexed(),
        h.container_flags
    );
    println!("  codecs: {}", codec_parts.join(", "));
    println!(
        "  payload: compressed={} ({:.3} GB)  uncompressed={} ({:.3} GB)  ratio={:.1}%",
        fmt_bytes_human(view.total_compressed_bytes),
        view.total_compressed_bytes as f64 / 1073741824.0,
        fmt_bytes_human(view.total_uncompressed_bytes),
        view.total_uncompressed_bytes as f64 / 1073741824.0,
        ratio
    );
    let mut types_sorted: Vec<(&str, u64)> = type_counts.into_iter().collect();
    types_sorted.sort_by(|a, b| b.1.cmp(&a.1));
    println!(
        "  chunk_types: {}",
        types_sorted
            .iter()
            .map(|(t, c)| format!("{t}={c}"))
            .collect::<Vec<_>>()
            .join("  ")
    );
    if !dir_buckets.is_empty() {
        let mut dirs_sorted: Vec<(String, DirStats)> = dir_buckets.into_iter().collect();
        dirs_sorted.sort_by(|a, b| b.1.compressed_bytes.cmp(&a.1.compressed_bytes));
        println!("  top_dirs ({} buckets, top 15 by compressed size):", dirs_sorted.len());
        for (name, st) in dirs_sorted.iter().take(15) {
            println!(
                "    {:<38} files={:<7} comp={:<10} uncomp={}",
                name,
                st.files,
                fmt_bytes_human(st.compressed_bytes),
                fmt_bytes_human(st.uncompressed_bytes)
            );
        }
    } else if h.is_encrypted() {
        println!("  top_dirs: (directory index encrypted)");
    }
    Ok(())
}

pub fn run_utoc_find(path: &Path, patterns: &[String], limit: usize) -> Result<(), String> {
    let t0 = Instant::now();
    let mmap = MmapFile::open(path)?;
    let view = UtocView::parse(mmap.as_slice())?;
    let (total, matches) = search_utoc(&view, patterns, limit)?;
    println!(
        "=== UTOC FIND [{}] in {} ({} matches, showing {}, {:.1} ms) ===",
        patterns.join(" "),
        path.file_name().and_then(|s| s.to_str()).unwrap_or("utoc"),
        total,
        matches.len(),
        t0.elapsed().as_secs_f64() * 1000.0
    );
    for m in &matches {
        println!(
            "  id=0x{:016X} idx={:<6} off=0x{:010X} comp={:<10} uncomp={:<10} {:<16} {}",
            m.chunk_id_u64, m.toc_index, m.offset, m.compressed_bytes, m.uncompressed_bytes, m.chunk_type, m.path
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use iostore::utoc::{
        CompressedBlockEntry, DirectoryFile, IoChunkId, OffsetAndLength, TocEntryMeta, UtocHeader,
        COMPRESSED_BLOCK_ENTRY_SIZE, COMPRESSION_METHOD_NAME_LEN, CONTAINER_FLAG_COMPRESSED, CONTAINER_FLAG_INDEXED,
        DEFAULT_COMPRESSION_BLOCK_SIZE, UTOC_HEADER_SIZE, UTOC_VERSION_V8,
    };

    fn build_synthetic_utoc() -> Vec<u8> {
        let mut id0 = [0u8; 12];
        id0[0..8].copy_from_slice(&0xAAAABBBBCCCCDDDDu64.to_le_bytes());
        id0[11] = 1;
        let mut id1 = [0u8; 12];
        id1[0..8].copy_from_slice(&0x1111222233334444u64.to_le_bytes());
        id1[11] = 2;
        let blk = |off: u64, comp: u32, uncomp: u32| CompressedBlockEntry {
            offset: off,
            compressed_size: comp,
            uncompressed_size: uncomp,
            compression_method_index: 1,
        };
        iostore::utoc::Utoc {
            header: UtocHeader {
                version: UTOC_VERSION_V8,
                header_size: UTOC_HEADER_SIZE,
                entry_count: 2,
                compressed_block_count: 2,
                compressed_block_entry_size: COMPRESSED_BLOCK_ENTRY_SIZE,
                compression_method_count: 1,
                compression_method_name_len: COMPRESSION_METHOD_NAME_LEN,
                compression_block_size: DEFAULT_COMPRESSION_BLOCK_SIZE,
                directory_index_size: 0,
                partition_count: 1,
                container_id: 0x1122334455667788,
                encryption_key_guid: [0u8; 16],
                container_flags: CONTAINER_FLAG_COMPRESSED | CONTAINER_FLAG_INDEXED,
                perfect_hash_seeds_count: 0,
                partition_size: 1_000_000,
                overflow_count: 0,
            },
            chunk_ids: vec![IoChunkId { raw: id0 }, IoChunkId { raw: id1 }],
            offset_lengths: vec![
                OffsetAndLength {
                    offset: 0,
                    length: 65536,
                },
                OffsetAndLength {
                    offset: 65536,
                    length: 40000,
                },
            ],
            perfect_hash_seeds: vec![0],
            overflow_indices: vec![],
            compression_blocks: vec![blk(0, 20000, 65536), blk(20000, 15000, 40000)],
            compression_methods: vec!["Oodle".into()],
            mount_point: "../../../".into(),
            files: vec![
                DirectoryFile {
                    path: "ShooterGame/Content/TheIsland_WP.umap".into(),
                    toc_entry_index: 0,
                },
                DirectoryFile {
                    path: "ShooterGame/Content/Rex.uasset".into(),
                    toc_entry_index: 1,
                },
            ],
            metas: vec![
                TocEntryMeta {
                    io_hash: [0u8; 20],
                    flags: 0
                };
                2
            ],
        }
        .encode()
    }

    #[test]
    fn parses_utoc_v8_and_searches_directory() {
        let raw = build_synthetic_utoc();
        let view = UtocView::parse(&raw).expect("parse utoc");
        assert_eq!(view.header.version, 8);
        assert_eq!(view.header.entry_count, 2);
        assert_eq!(view.header.compressed_block_count, 2);
        assert_eq!(view.compression_methods, vec!["Oodle"]);
        assert_eq!(view.total_compressed_bytes, 35_000);
        assert_eq!(view.total_uncompressed_bytes, 105_536);
        let (total, hits) = search_utoc(&view, &["theisland".into()], 10).expect("search");
        assert_eq!(total, 1);
        assert_eq!(hits[0].path, "ShooterGame/Content/TheIsland_WP.umap");
        assert_eq!(hits[0].chunk_id_u64, 0xAAAABBBBCCCCDDDD);
        assert_eq!(hits[0].chunk_type, "ExportBundleData");
        assert_eq!(hits[0].compressed_bytes, 20_000);
        assert_eq!(hits[0].uncompressed_bytes, 65_536);
        // Shallow: fork-era totals stay zero and compressed size falls back to length.
        let shallow = UtocView::parse_shallow(&raw).expect("parse shallow");
        assert_eq!(shallow.total_compressed_bytes, 0);
        assert_eq!(
            shallow.chunk_compressed_bytes(OffsetAndLength {
                offset: 0,
                length: 65536
            }),
            65536
        );
    }

    #[test]
    fn encrypted_and_bad_stride_fail_closed() {
        let mut raw = build_synthetic_utoc();
        raw[0x50] |= 0x02; // CONTAINER_FLAG_ENCRYPTED: helpers rejects (fork allowed a view).
        let err = UtocView::parse(&raw).err().expect("encrypted must fail");
        assert!(err.contains("encrypted"), "{err}");
        let mut raw = build_synthetic_utoc();
        raw[0x20..0x24].copy_from_slice(&11u32.to_le_bytes()); // block entry size < 12 with 2 blocks (helpers also rejects)
        assert!(UtocView::parse(&raw).is_err());
    }
}
