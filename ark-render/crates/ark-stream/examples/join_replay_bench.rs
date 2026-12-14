//! Offline replay bench (an example, not a test: it asserts nothing and writes ~1.3 GiB):
//! `cargo run --example join_replay_bench --profile fast -p ark-stream`. Measures the streamed-read costs of a cold
//! Tiny join on this PC (zstd block decompress + L2 ring-cache get), the two
//! per-block costs a Game-Thread synchronous package load pays serially.
//! Real cold-join aggregates (ark-stream world_spawn milestones): 210,843 L2
//! hits serving 12.0 GiB in 111,650 reads. Extrapolate the measured per-block
//! cost to those counts.

use std::io::{Read, Seek, SeekFrom};
use std::sync::Arc;
use std::time::Instant;

use ark_stream::chunker::{compress_chunk, decompress_chunk};
use ark_stream::origin::BlockLruCache;
use ark_stream::texwire_meta::{decompress_block_with, WireCodec};

fn game_like_block(seed: u64) -> Vec<u8> {
    // Semi-compressible 64 KiB: structured repeats with per-block noise, like
    // UE4 package text/binary exports.
    let mut v = Vec::with_capacity(64 * 1024);
    let mut s = seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1;
    let mut rnd = move || {
        s ^= s << 13;
        s ^= s >> 7;
        s ^= s << 17;
        s
    };
    while v.len() < 64 * 1024 {
        let kind = rnd() % 4;
        let n = 256 + (rnd() % 4096) as usize;
        match kind {
            0 => {
                let b = (rnd() & 0xff) as u8;
                v.extend(std::iter::repeat(b).take(n));
            }
            1 => {
                let base = rnd();
                for i in 0..n {
                    v.push(((base.wrapping_add(i as u64)) & 0xff) as u8);
                }
            }
            2 => {
                for _ in 0..n {
                    v.push((rnd() & 0xff) as u8);
                }
            }
            _ => {
                let word = rnd().to_le_bytes();
                for _ in 0..(n / 8 + 1) {
                    v.extend_from_slice(&word);
                }
            }
        }
    }
    v.truncate(64 * 1024);
    v
}

fn bench_zstd_decompress_and_l2_get() {
    // --- decompress-only ---
    let blocks: Vec<(Vec<u8>, usize, bool)> = (0..512u64)
        .map(|i| {
            let raw = game_like_block(i + 1);
            let (wire, is_zstd) = compress_chunk(&raw, 3).unwrap();
            (wire, raw.len(), is_zstd)
        })
        .collect();
    let raw_bytes: usize = blocks.iter().map(|b| b.1).sum();
    let rounds = 4;
    let t0 = Instant::now();
    let mut sink = 0u64;
    for _ in 0..rounds {
        for (wire, raw_len, is_zstd) in &blocks {
            let out = decompress_chunk(wire, *raw_len, *is_zstd).unwrap();
            sink = sink.wrapping_add(out[12345] as u64);
        }
    }
    let dec_s = t0.elapsed().as_secs_f64();
    let dec_mb = (raw_bytes * rounds) as f64 / 1_048_576.0;
    eprintln!(
        "DECOMPRESS sink={sink}: {:.1} MiB in {dec_s:.2} s = {:.1} MiB/s ({:.0} us per 64KiB block)",
        dec_mb,
        dec_mb / dec_s,
        dec_s * 1e6 / (blocks.len() * rounds) as f64
    );

    // --- L2 cache get (seek+read+decompress+promote), L1 64 MiB vs 20k blocks ---
    let dir = std::env::temp_dir().join(format!("ark-join-bench-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let mut cache = BlockLruCache::new(Some(dir.clone()), 64 * 1024 * 1024, usize::MAX / 2).unwrap();
    let n_blocks = 20_000u64;
    let t_put = Instant::now();
    for i in 0..n_blocks {
        let raw = game_like_block(i + 7);
        let (wire, is_zstd) = compress_chunk(&raw, 3).unwrap();
        let codec = if is_zstd { WireCodec::Zstd } else { WireCodec::Raw };
        cache
            .put_decompressed(i, Arc::new(raw), &wire, codec, false)
            .unwrap();
    }
    eprintln!("PUT {n_blocks} blocks in {:.2} s", t_put.elapsed().as_secs_f64());
    // Random-order first-touch reads (linker-style), then a second pass.
    let mut order: Vec<u64> = (0..n_blocks).collect();
    let mut s: u64 = 0x1234_5678_9abc_def0;
    for i in (1..order.len()).rev() {
        s ^= s << 13;
        s ^= s >> 7;
        s ^= s << 17;
        let j = (s % (i as u64 + 1)) as usize;
        order.swap(i, j);
    }
    for pass in 0..2 {
        let l2_before = cache.l2_disk_hits;
        let l1_before = cache.l1_ram_hits;
        let t0 = Instant::now();
        let mut sink2 = 0u64;
        for &k in &order {
            let got = cache.get(k).unwrap().expect("block present");
            sink2 = sink2.wrapping_add(got[999] as u64);
        }
        let el = t0.elapsed().as_secs_f64();
        let l2 = cache.l2_disk_hits - l2_before;
        let l1 = cache.l1_ram_hits - l1_before;
        eprintln!(
            "GET pass{pass} sink={sink2}: {el:.2} s for {n_blocks} gets (L1={l1} L2={l2}) = {:.0} us/get avg, L2-only ~{:.0} us/block",
            el * 1e6 / n_blocks as f64,
            el * 1e6 / l2.max(1) as f64
        );
        eprintln!(
            "  extrapolated to a real cold join (210,843 L2 hits): {:.1} s of pure L2-get time",
            el * 1e6 / l2.max(1) as f64 * 210_843.0 / 1e6
        );
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// Real-block bench against a COPY of Jon's Tiny L2 ring cache:
/// `OPENARK_JOIN_BENCH_DIR` = dir holding ark-stream-l2.bin/.idx.
/// Samples 4,000 blocks uniformly from the index, then times (a) seek+read of
/// the wire bytes and (b) decompress, split by codec.
fn bench_real_cache_blocks() {
    let Ok(dir_s) = std::env::var("OPENARK_JOIN_BENCH_DIR") else {
        eprintln!("skip: OPENARK_JOIN_BENCH_DIR unset (dir holding ark-stream-l2.bin/.idx)");
        return;
    };
    let dir = std::path::PathBuf::from(dir_s);
    let idx = std::fs::read(dir.join("ark-stream-l2.idx")).unwrap();
    let count = ((idx.len() - 88) / 28).min(u32::from_le_bytes(idx[48..52].try_into().unwrap()) as usize);
    eprintln!("index entries={count}");
    let mut entries: Vec<(u64, u64, usize, usize, u8)> = Vec::with_capacity(count);
    for i in 0..count {
        let b = 88 + i * 28;
        let key = u64::from_le_bytes(idx[b..b + 8].try_into().unwrap());
        let off = u64::from_le_bytes(idx[b + 8..b + 16].try_into().unwrap());
        let wlen = u32::from_le_bytes(idx[b + 16..b + 20].try_into().unwrap()) as usize;
        let rlen = u32::from_le_bytes(idx[b + 20..b + 24].try_into().unwrap()) as usize;
        let codec = idx[b + 24];
        entries.push((key, off, wlen, rlen, codec));
    }
    let mut codec_counts = [0usize; 8];
    let mut ratio_sum = 0f64;
    for e in &entries {
        codec_counts[(e.4 as usize).min(7)] += 1;
        if e.2 > 0 {
            ratio_sum += e.3 as f64 / e.2 as f64;
        }
    }
    eprintln!(
        "codec mix (byte: 0=Raw? see WireCodec): {codec_counts:?}; mean raw/wire ratio = {:.2}",
        ratio_sum / entries.len().max(1) as f64
    );
    // Uniform sample of 4,000.
    let mut s: u64 = 0x2545_F491_4F6C_DD1D;
    let mut next = move || {
        s ^= s << 13;
        s ^= s >> 7;
        s ^= s << 17;
        s
    };
    let sample: Vec<(u64, u64, usize, usize, u8)> = (0..4000)
        .map(|_| entries[(next() % entries.len() as u64) as usize].clone())
        .collect();
    let mut f = std::fs::File::open(dir.join("ark-stream-l2.bin")).unwrap();
    let (mut t_read, mut t_dec, mut ok, mut bad) = (0f64, 0f64, 0usize, 0usize);
    let mut by_codec: std::collections::HashMap<u8, (usize, f64, f64)> = Default::default();
    let mut raw_total = 0usize;
    for (_key, off, wlen, rlen, codec_b) in &sample {
        let codec = WireCodec::from_byte(*codec_b).unwrap();
        let mut wire = vec![0u8; *wlen];
        let t0 = Instant::now();
        let r = f.seek(SeekFrom::Start(*off)).and_then(|_| f.read_exact(&mut wire));
        t_read += t0.elapsed().as_secs_f64();
        if r.is_err() {
            bad += 1;
            continue;
        }
        let t1 = Instant::now();
        let dec = decompress_block_with(&wire, *rlen, codec);
        t_dec += t1.elapsed().as_secs_f64();
        match dec {
            Ok(out) => {
                ok += 1;
                raw_total += out.len();
                let e = by_codec.entry(*codec_b).or_default();
                e.0 += 1;
                e.2 += t1.elapsed().as_secs_f64();
            }
            Err(_) => bad += 1,
        }
    }
    eprintln!(
        "REAL sample: ok={ok} bad={bad} raw={:.1} MiB | seek+read {:.2} s ({:.1} us/blk) | decompress {:.2} s ({:.1} us/blk, {:.0} MiB/s)",
        raw_total as f64 / 1048576.0,
        t_read,
        t_read * 1e6 / sample.len() as f64,
        t_dec,
        t_dec * 1e6 / ok.max(1) as f64,
        raw_total as f64 / 1048576.0 / t_dec.max(1e-9)
    );
    for (c, (n, _r, d)) in &by_codec {
        eprintln!("  codec byte {c}: n={n} decompress {:.1} us/blk", d * 1e6 / *n as f64);
    }
    eprintln!(
        "extrapolated decompress for 210,843 L2-hit blocks: {:.1} s",
        t_dec * 1e6 / ok.max(1) as f64 * 210_843.0 / 1e6
    );
}

/// First-join (streamed) vs repeat-join (materialized unpacked) read cost on the SAME
/// sampled real blocks. Streamed: seek+read wire bytes from the L2 ring + decompress,
/// exactly what `BlockLruCache::get` does under the cache lock. Materialized: the raw
/// blocks written unpacked into one file at a 64 KiB stride, then random 64 KiB reads
/// straight from that file — the repeat-join path once UE4 opens the real local file.
fn bench_materialized_vs_streamed() {
    use std::io::Write;
    let Ok(dir_s) = std::env::var("OPENARK_JOIN_BENCH_DIR") else {
        eprintln!("skip: OPENARK_JOIN_BENCH_DIR unset (dir holding ark-stream-l2.bin/.idx)");
        return;
    };
    let dir = std::path::PathBuf::from(dir_s);
    let idx = std::fs::read(dir.join("ark-stream-l2.idx")).unwrap();
    let count = ((idx.len() - 88) / 28).min(u32::from_le_bytes(idx[48..52].try_into().unwrap()) as usize);
    let mut entries: Vec<(u64, u64, usize, usize, u8)> = Vec::with_capacity(count);
    for i in 0..count {
        let b = 88 + i * 28;
        entries.push((
            u64::from_le_bytes(idx[b..b + 8].try_into().unwrap()),
            u64::from_le_bytes(idx[b + 8..b + 16].try_into().unwrap()),
            u32::from_le_bytes(idx[b + 16..b + 20].try_into().unwrap()) as usize,
            u32::from_le_bytes(idx[b + 20..b + 24].try_into().unwrap()) as usize,
            idx[b + 24],
        ));
    }
    let mut s: u64 = 0x2545_F491_4F6C_DD1D;
    let mut next = move || {
        s ^= s << 13;
        s ^= s >> 7;
        s ^= s << 17;
        s
    };
    let sample: Vec<(u64, u64, usize, usize, u8)> = (0..4000)
        .map(|_| entries[(next() % entries.len() as u64) as usize].clone())
        .collect();

    // Build the materialized file: raw block i at offset i*64KiB.
    let mat_path = std::env::temp_dir().join(format!("ark-join-materialized-{}", std::process::id()));
    let mut bin = std::fs::File::open(dir.join("ark-stream-l2.bin")).unwrap();
    let mut raws: Vec<Vec<u8>> = Vec::with_capacity(sample.len());
    for (_k, off, wlen, rlen, codec_b) in &sample {
        let codec = WireCodec::from_byte(*codec_b).unwrap();
        let mut wire = vec![0u8; *wlen];
        bin.seek(SeekFrom::Start(*off)).unwrap();
        bin.read_exact(&mut wire).unwrap();
        raws.push(decompress_block_with(&wire, *rlen, codec).unwrap());
    }
    {
        let mut f = std::fs::File::create(&mat_path).unwrap();
        for raw in &raws {
            f.write_all(raw).unwrap();
            for _ in raw.len()..64 * 1024 {
                f.write_all(&[0]).unwrap();
            }
        }
    }
    let mut mat = std::fs::File::open(&mat_path).unwrap();

    // Streamed path (repeat the sample twice: second pass is pagecache-warm like a
    // repeat join after the first streamed them).
    let (mut t_str, mut sink) = (0f64, 0u64);
    for _pass in 0..2 {
        for (_k, off, wlen, rlen, codec_b) in &sample {
            let codec = WireCodec::from_byte(*codec_b).unwrap();
            let mut wire = vec![0u8; *wlen];
            let t0 = Instant::now();
            bin.seek(SeekFrom::Start(*off)).unwrap();
            bin.read_exact(&mut wire).unwrap();
            let raw = decompress_block_with(&wire, *rlen, codec).unwrap();
            t_str += t0.elapsed().as_secs_f64();
            sink = sink.wrapping_add(raw.first().copied().unwrap_or(0) as u64);
        }
    }
    // Materialized path: random-order 64 KiB reads at stride offsets.
    let (mut t_mat, mut sink2) = (0f64, 0u64);
    let mut buf = vec![0u8; 64 * 1024];
    for _pass in 0..2 {
        for (i, raw) in raws.iter().enumerate() {
            let t0 = Instant::now();
            mat.seek(SeekFrom::Start((i as u64) * 64 * 1024)).unwrap();
            mat.read_exact(&mut buf[..raw.len()]).unwrap();
            t_mat += t0.elapsed().as_secs_f64();
            sink2 = sink2.wrapping_add(buf[0] as u64);
        }
    }
    let n = (sample.len() * 2) as f64;
    let us_str = t_str * 1e6 / n;
    let us_mat = t_mat * 1e6 / n;
    eprintln!("sink={sink} sink2={sink2}");
    eprintln!(
        "STREAMED     {us_str:.1} us/block -> {:.1} s per 210,843-block join read set",
        us_str * 210_843.0 / 1e6
    );
    eprintln!(
        "MATERIALIZED {us_mat:.1} us/block -> {:.1} s per 210,843-block join read set ({:.1}x faster reads)",
        us_mat * 210_843.0 / 1e6,
        us_str / us_mat.max(0.001)
    );
    let _ = std::fs::remove_file(&mat_path);
}

fn main() {
    bench_zstd_decompress_and_l2_get();
    bench_real_cache_blocks();
    bench_materialized_vs_streamed();
}
