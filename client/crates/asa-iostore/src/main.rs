// main.rs — CLI for asa-iostore: inspect, extract-ini, benchmark-codecs, and strip-repack real UE 5.8.3 .utoc/.ucas/.pak files.

use std::collections::HashMap;
use std::fs::File;
use std::path::{Path, PathBuf};
use std::time::Instant;

use asa_iostore::codec::{Codec, compress_block};
use asa_iostore::pak::PakArchive;
use asa_iostore::strip::{StripPolicy, repack_container};
use asa_iostore::utoc::Utoc;

fn main() {
    let args: Vec<String> = std::env::args().collect();
    if args.len() < 2 {
        usage();
        std::process::exit(1);
    }
    let res = match args[1].as_str() {
        "inspect-dir" => {
            let dir = args.get(2).map(PathBuf::from).expect("missing paks dir");
            cmd_inspect_dir(&dir)
        }
        "bench-codecs" => {
            let utoc = args.get(2).map(PathBuf::from).expect("missing utoc path");
            let max_chunks = args
                .get(3)
                .and_then(|s| s.parse::<usize>().ok())
                .unwrap_or(1200);
            cmd_bench_codecs(&utoc, max_chunks)
        }
        "extract-ini" => {
            let pak = args.get(2).map(PathBuf::from).expect("missing pak path");
            let filter = args.get(3).map(String::as_str).unwrap_or("Scalability");
            cmd_extract_ini(&pak, filter)
        }
        "analyze-strip" => {
            let dir = args.get(2).map(PathBuf::from).expect("missing paks dir");
            cmd_analyze_strip(&dir)
        }
        "repack" => {
            let in_utoc = args.get(2).map(PathBuf::from).expect("missing in.utoc");
            let out_dir = args.get(3).map(PathBuf::from).expect("missing out dir");
            let codec_s = args.get(4).map(String::as_str).unwrap_or("zstd");
            let level = args
                .get(5)
                .and_then(|s| s.parse::<i32>().ok())
                .unwrap_or(9);
            cmd_repack(&in_utoc, &out_dir, codec_s, level)
        }
        _ => {
            usage();
            Err("unknown subcommand".into())
        }
    };
    if let Err(e) = res {
        eprintln!("error: {e}");
        std::process::exit(1);
    }
}

fn usage() {
    eprintln!(
        "Usage:
  asa-iostore inspect-dir <PaksDir>
  asa-iostore analyze-strip <PaksDir>
  asa-iostore bench-codecs <container.utoc> [max_chunks]
  asa-iostore extract-ini <archive.pak> <substr>
  asa-iostore repack <container.utoc> <out_dir> [zstd|zlib|lz4|none] [level]"
    );
}

fn cmd_inspect_dir(dir: &Path) -> Result<(), String> {
    let t0 = Instant::now();
    let mut entries: Vec<PathBuf> = std::fs::read_dir(dir)
        .map_err(|e| e.to_string())?
        .filter_map(|e| e.ok().map(|x| x.path()))
        .filter(|p| p.extension().and_then(|s| s.to_str()) == Some("utoc"))
        .collect();
    entries.sort();

    let mut grand_chunks = 0usize;
    let mut grand_uncomp = 0u64;
    let mut grand_comp = 0u64;
    let mut grand_ucas_disk = 0u64;
    let mut grand_utoc_disk = 0u64;
    let mut by_type: HashMap<&'static str, (usize, u64)> = HashMap::new();

    for p in &entries {
        let utoc = Utoc::from_file(p)?;
        let ucas_p = p.with_extension("ucas");
        let ucas_disk = std::fs::metadata(&ucas_p).map(|m| m.len()).unwrap_or(0);
        let utoc_disk = std::fs::metadata(p).map(|m| m.len()).unwrap_or(0);
        let blk_comp: u64 = utoc
            .compression_blocks
            .iter()
            .map(|b| b.compressed_size as u64)
            .sum();
        let blk_uncomp: u64 = utoc
            .compression_blocks
            .iter()
            .map(|b| b.uncompressed_size as u64)
            .sum();

        for (id, ol) in utoc.chunk_ids.iter().zip(utoc.offset_lengths.iter()) {
            let e = by_type.entry(id.chunk_type().name()).or_insert((0, 0));
            e.0 += 1;
            e.1 += ol.length;
        }

        grand_chunks += utoc.chunk_ids.len();
        grand_uncomp += blk_uncomp;
        grand_comp += blk_comp;
        grand_ucas_disk += ucas_disk;
        grand_utoc_disk += utoc_disk;

        let name = p.file_name().unwrap().to_string_lossy();
        println!(
            "{:<30} v{} enc={} sig={} codecs={:?} chunks={:>6} blocks={:>6} uncomp={:>7.1}MB comp={:>6.1}MB ratio={:.2}x disk={:>6.1}MB",
            name,
            utoc.header.version,
            utoc.header.is_encrypted(),
            utoc.header.is_signed(),
            utoc.compression_methods,
            utoc.chunk_ids.len(),
            utoc.compression_blocks.len(),
            blk_uncomp as f64 / 1e6,
            blk_comp as f64 / 1e6,
            blk_uncomp as f64 / blk_comp.max(1) as f64,
            (ucas_disk + utoc_disk) as f64 / 1e6,
        );
    }

    println!(
        "\nTOTAL: {} containers, {} chunks, uncomp={:.2} GB, comp_blocks={:.2} GB ({:.2}x), disk_ucas+utoc={:.2} GB, elapsed={} ms",
        entries.len(),
        grand_chunks,
        grand_uncomp as f64 / 1e9,
        grand_comp as f64 / 1e9,
        grand_uncomp as f64 / grand_comp.max(1) as f64,
        (grand_ucas_disk + grand_utoc_disk) as f64 / 1e9,
        t0.elapsed().as_millis()
    );
    let mut tv: Vec<_> = by_type.into_iter().collect();
    tv.sort_by(|a, b| b.1.1.cmp(&a.1.1));
    println!("Chunk types:");
    for (k, (n, bytes)) in tv {
        println!("  {k:<22} count={n:>7} uncomp={:.2} MB", bytes as f64 / 1e6);
    }
    Ok(())
}

fn cmd_bench_codecs(utoc_path: &Path, max_chunks: usize) -> Result<(), String> {
    let utoc = Utoc::from_file(utoc_path)?;
    let ucas_path = utoc_path.with_extension("ucas");
    let mut ucas = File::open(&ucas_path).map_err(|e| e.to_string())?;

    let limit = utoc.chunk_ids.len().min(max_chunks);
    let mut raw_blocks: Vec<Vec<u8>> = Vec::new();
    let mut orig_oodle_bytes = 0u64;
    let mut raw_total_bytes = 0u64;
    let mut verified_hashes = 0usize;

    let bs = utoc.header.compression_block_size as usize;
    let t_dec = Instant::now();
    for i in 0..limit {
        let data = utoc.read_chunk(&mut ucas, i)?;
        let ol = utoc.offset_lengths[i];
        let fb = (ol.offset / bs as u64) as usize;
        let lb = if ol.length == 0 {
            fb
        } else {
            ((ol.offset + ol.length - 1) / bs as u64) as usize
        };
        for bi in fb..=lb {
            if let Some(b) = utoc.compression_blocks.get(bi) {
                orig_oodle_bytes += b.compressed_size as u64;
            }
        }
        if utoc.metas.get(i).map(|m| m.io_hash) == Some(asa_iostore::codec::io_hash_blake3_160(&data))
        {
            verified_hashes += 1;
        }
        for chunk in data.chunks(bs) {
            raw_total_bytes += chunk.len() as u64;
            raw_blocks.push(chunk.to_vec());
        }
    }
    let dec_ms = t_dec.elapsed().as_millis();
    println!(
        "Decoded {limit} chunks ({} 64KiB blocks, {:.2} MB raw) in {dec_ms} ms | BLAKE3-160 verified: {verified_hashes}/{limit}",
        raw_blocks.len(),
        raw_total_bytes as f64 / 1e6
    );
    println!(
        "  Oodle Kraken (shipped): {:>8.2} MB ({:.2}x)",
        orig_oodle_bytes as f64 / 1e6,
        raw_total_bytes as f64 / orig_oodle_bytes.max(1) as f64
    );

    for (label, codec, level) in [
        ("LZ4 (UE5 native)     ", Codec::Lz4, 0),
        ("Zlib-6 (UE5 native)  ", Codec::Zlib, 6),
        ("Zstd-3 (hook/remote) ", Codec::Zstd, 3),
        ("Zstd-9 (hook/remote) ", Codec::Zstd, 9),
        ("Zstd-19 (cold store) ", Codec::Zstd, 19),
    ] {
        let t = Instant::now();
        let mut comp_bytes = 0u64;
        for blk in &raw_blocks {
            let c = compress_block(codec, blk, level)?;
            comp_bytes += c.len().min(blk.len()) as u64;
        }
        let ms = t.elapsed().as_millis();
        let delta_vs_oodle =
            ((comp_bytes as f64 - orig_oodle_bytes as f64) / orig_oodle_bytes.max(1) as f64)
                * 100.0;
        println!(
            "  {label}: {:>8.2} MB ({:.2}x, {:+.1}% vs Oodle) in {} ms ({:.1} MB/s)",
            comp_bytes as f64 / 1e6,
            raw_total_bytes as f64 / comp_bytes.max(1) as f64,
            delta_vs_oodle,
            ms,
            (raw_total_bytes as f64 / 1e6) / (ms.max(1) as f64 / 1000.0)
        );
    }
    Ok(())
}

fn cmd_extract_ini(pak_path: &Path, filter: &str) -> Result<(), String> {
    let (pak, mut f) = PakArchive::open(pak_path)?;
    let filter_low = filter.to_ascii_lowercase();
    for e in &pak.entries {
        if e.path.to_ascii_lowercase().contains(&filter_low) && e.path.ends_with(".ini") {
            let bytes = pak.read_entry(&mut f, e)?;
            println!("=== {} ({} bytes) ===", e.path, bytes.len());
            println!("{}", String::from_utf8_lossy(&bytes));
        }
    }
    Ok(())
}

fn cmd_analyze_strip(dir: &Path) -> Result<(), String> {
    let policy = StripPolicy::private_island_profile();
    let mut entries: Vec<PathBuf> = std::fs::read_dir(dir)
        .map_err(|e| e.to_string())?
        .filter_map(|e| e.ok().map(|x| x.path()))
        .filter(|p| p.extension().and_then(|s| s.to_str()) == Some("utoc"))
        .collect();
    entries.sort();

    let mut total_chunks = 0usize;
    let mut total_kept_chunks = 0usize;
    let mut total_uncomp = 0u64;
    let mut total_kept_uncomp = 0u64;
    let mut total_est_comp = 0u64;
    let mut total_kept_est_comp = 0u64;

    for p in &entries {
        let utoc = Utoc::from_file(p)?;
        let mut idx_to_paths: HashMap<u32, Vec<&str>> = HashMap::new();
        for f in &utoc.files {
            idx_to_paths
                .entry(f.toc_entry_index)
                .or_default()
                .push(f.path.as_str());
        }
        let blk_comp: u64 = utoc
            .compression_blocks
            .iter()
            .map(|b| b.compressed_size as u64)
            .sum();
        let blk_uncomp: u64 = utoc
            .compression_blocks
            .iter()
            .map(|b| b.uncompressed_size as u64)
            .sum();
        let comp_ratio = if blk_uncomp > 0 {
            blk_comp as f64 / blk_uncomp as f64
        } else {
            1.0
        };

        let mut kept_c = 0usize;
        let mut c_uncomp = 0u64;
        let mut k_uncomp = 0u64;
        for (i, (id, ol)) in utoc
            .chunk_ids
            .iter()
            .zip(utoc.offset_lengths.iter())
            .enumerate()
        {
            c_uncomp += ol.length;
            let keep = match idx_to_paths.get(&(i as u32)) {
                Some(paths) => paths.iter().any(|path| policy.should_keep_path(path, id.chunk_type())),
                None => policy.preserve_structural_chunks,
            };
            if keep {
                kept_c += 1;
                k_uncomp += ol.length;
            }
        }
        let est_comp = (c_uncomp as f64 * comp_ratio) as u64;
        let est_kept = (k_uncomp as f64 * comp_ratio) as u64;
        total_chunks += utoc.chunk_ids.len();
        total_kept_chunks += kept_c;
        total_uncomp += c_uncomp;
        total_kept_uncomp += k_uncomp;
        total_est_comp += est_comp;
        total_kept_est_comp += est_kept;

        let name = p.file_name().unwrap().to_string_lossy();
        println!(
            "{:<30} kept={:>6}/{:<6} ({:>5.1}%)  uncomp={:>7.1}MB -> {:>6.1}MB  est_disk={:>6.1}MB -> {:>6.1}MB",
            name,
            kept_c,
            utoc.chunk_ids.len(),
            (kept_c as f64 / utoc.chunk_ids.len().max(1) as f64) * 100.0,
            c_uncomp as f64 / 1e6,
            k_uncomp as f64 / 1e6,
            est_comp as f64 / 1e6,
            est_kept as f64 / 1e6,
        );
    }
    println!(
        "\nSTRIP TOTAL (private_island_profile): kept {total_kept_chunks}/{total_chunks} chunks ({:.1}%), uncomp {:.2} GB -> {:.2} GB ({:.2}x smaller), est_disk {:.2} GB -> {:.2} GB ({:.2}x smaller)",
        (total_kept_chunks as f64 / total_chunks.max(1) as f64) * 100.0,
        total_uncomp as f64 / 1e9,
        total_kept_uncomp as f64 / 1e9,
        total_uncomp as f64 / total_kept_uncomp.max(1) as f64,
        total_est_comp as f64 / 1e9,
        total_kept_est_comp as f64 / 1e9,
        total_est_comp as f64 / total_kept_est_comp.max(1) as f64,
    );
    Ok(())
}

fn cmd_repack(in_utoc: &Path, out_dir: &Path, codec_s: &str, level: i32) -> Result<(), String> {
    let codec = Codec::from_ue_name(codec_s)?;
    std::fs::create_dir_all(out_dir).map_err(|e| e.to_string())?;
    let stem = in_utoc.file_stem().unwrap().to_string_lossy();
    let out_utoc = out_dir.join(format!("{stem}.utoc"));
    let out_ucas = out_dir.join(format!("{stem}.ucas"));
    let cold_manifest = out_dir.join(format!("{stem}.cold-blocks.jsonl"));
    let policy = StripPolicy::private_island_profile();
    let stats = repack_container(
        in_utoc,
        &in_utoc.with_extension("ucas"),
        &out_utoc,
        &out_ucas,
        &policy,
        codec,
        level,
        Some(&cold_manifest),
        true,
    )?;
    println!("{stats:#?}");
    Ok(())
}
