//! Packed-read replay bench against a real L2 ring store (`ark-stream-l2.bin` + `.idx`),
//! opened READ-ONLY. Times each stage of the warm read path `OriginFileHandle::read` ->
//! `BlockLruCache::get` (lookup, disk read, decompress, copy to caller buffer) in the
//! current shape (one global cache lock held across seek+read+decompress, single thread)
//! and in the redesigned shape (entry snapshot under a brief lock, `pread` + decompress
//! outside the lock, blocks decoded in parallel).
//!
//! Run: `ark-stream read-bench --cache-dir <dir with ark-stream-l2.bin/.idx> [--blocks N] [--threads N] [--jsonl PATH]`
//! Emits one JSONL `StageMetric` per stage plus a human table. Blocks are replayed in L2
//! ring (insertion) order, stride-sampled to `--blocks` when the store is larger.
//!
//! Assumption ledger (law = external truth, requirement = Jon/product, choice = ours):
//! - law: NVMe sequential read ~3-7 GB/s, random 64 KiB `pread` queue-depth-1 latency ~10-30 us.
//! - law: native LZ4 block decompress ~3-5 GB/s/core, native Zstd ~1-1.5 GB/s/core (levels 1-3);
//!   pure-Rust `lz4_flex` / `ruzstd` are far below that (measured here, per stage).
//! - law: memcpy in RAM ~10-20 GB/s/core.
//! - requirement: warm Tiny load serves ~12.3 GiB from L2 with 0 network bytes (2026-12-13 log).
//! - choice: 64 KiB origin blocks; L2 stores LZ4 (Steam path) or Raw; Zstd appears in the
//!   catalog/Steam-chunk legs, not in the warm L2 ring (308,720 entries checked 2026-12-13).
//! - choice: decompression happens on the reading thread today; the redesign parallelizes
//!   across blocks of one read and never holds the cache lock across IO/decode.

use std::collections::HashMap;
use std::fs::{File, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::Path;
use std::time::Instant;

use crate::texwire_meta::{decompress_block_with, WireCodec};
use crate::StageMetric;

const IDX_MAGIC: &[u8; 8] = b"ARKL2IDX";
const IDX_HEADER_LEN: usize = 88;
const IDX_ENTRY_LEN: usize = 28;

#[derive(Clone, Copy)]
struct Entry {
    key: u64,
    offset: u64,
    wire_len: u32,
    raw_len: u32,
    codec: WireCodec,
}

/// Platform `pread`: one syscall, no shared cursor (thread-safe on a cloned handle).
pub(crate) fn read_at_exact(file: &File, offset: u64, buf: &mut [u8]) -> io::Result<()> {
    #[cfg(windows)]
    {
        use std::os::windows::fs::FileExt;
        let mut done = 0;
        while done < buf.len() {
            let n = file.seek_read(&mut buf[done..], offset + done as u64)?;
            if n == 0 {
                return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "short pread"));
            }
            done += n;
        }
        Ok(())
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::FileExt;
        let mut done = 0;
        while done < buf.len() {
            let n = file.read_at(&mut buf[done..], offset + done as u64)?;
            if n == 0 {
                return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "short pread"));
            }
            done += n;
        }
        Ok(())
    }
    #[cfg(not(any(windows, unix)))]
    {
        let _ = (file, offset, buf);
        Err(io::Error::new(io::ErrorKind::Unsupported, "pread unsupported on this target"))
    }
}

/// Decompresses one L2 block with no lock held. `Raw` reuses the wire buffer (no extra copy).
pub(crate) fn decode_wire(wire: Vec<u8>, raw_len: usize, codec: WireCodec) -> io::Result<Vec<u8>> {
    match codec {
        WireCodec::Raw => {
            if wire.len() != raw_len {
                return Err(io::Error::new(io::ErrorKind::InvalidData, "raw len mismatch"));
            }
            Ok(wire)
        }
        other => decompress_block_with(&wire, raw_len, other),
    }
}

fn load_entries(idx_path: &Path, blocks: usize) -> io::Result<Vec<Entry>> {
    let bytes = std::fs::read(idx_path)?;
    if bytes.len() < IDX_HEADER_LEN || &bytes[0..8] != IDX_MAGIC {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "bad L2 index magic"));
    }
    let count = u32::from_le_bytes(bytes[48..52].try_into().unwrap()) as usize;
    let body = &bytes[IDX_HEADER_LEN..];
    if body.len() != count * IDX_ENTRY_LEN {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "L2 index truncated"));
    }
    // Stride-sample in ring order so a capped bench still spans the whole store.
    let stride = if blocks == 0 || count <= blocks { 1 } else { count / blocks.max(1) };
    let mut out = Vec::with_capacity((count / stride).min(blocks.max(1)));
    let mut i = 0;
    while i < count {
        let o = i * IDX_ENTRY_LEN;
        let key = u64::from_le_bytes(body[o..o + 8].try_into().unwrap());
        let offset = u64::from_le_bytes(body[o + 8..o + 16].try_into().unwrap());
        let wire_len = u32::from_le_bytes(body[o + 16..o + 20].try_into().unwrap());
        let raw_len = u32::from_le_bytes(body[o + 20..o + 24].try_into().unwrap());
        let codec = WireCodec::from_byte(body[o + 24])
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e.to_string()))?;
        if !codec.is_texwire() {
            out.push(Entry { key, offset, wire_len, raw_len, codec });
        }
        i += stride;
    }
    Ok(out)
}

fn mbps(bytes: u64, ms: f64) -> f64 {
    if ms <= 0.0 { 0.0 } else { bytes as f64 / (ms / 1000.0) / 1e6 }
}

pub struct ReadBenchReport {
    pub metrics: Vec<StageMetric>,
    pub blocks: usize,
    pub raw_bytes: u64,
    pub wire_bytes: u64,
    pub checksum: u64,
}

fn run_pass(
    file: &File,
    entries: &[Entry],
    current_path: bool,
) -> io::Result<(Vec<StageMetric>, u64)> {
    // Stage timers accumulated across the pass (current shape) or wall breakdown (new shape).
    let (mut t_lookup, mut t_read, mut t_decode, mut t_copy) = (0.0f64, 0.0f64, 0.0f64, 0.0f64);
    let map: HashMap<u64, Entry> = entries.iter().map(|e| (e.key, *e)).collect();
    let mut checksum: u64 = 0;
    let mut dst = vec![0u8; 64 * 1024];
    let mut shared = if current_path { Some(file.try_clone()?) } else { None };
    let wall = Instant::now();
    for e in entries {
        let t = Instant::now();
        let hit = map.get(&e.key).copied();
        t_lookup += t.elapsed().as_secs_f64() * 1000.0;
        let Some(e) = hit else { continue };
        let t = Instant::now();
        let mut wire = vec![0u8; e.wire_len as usize];
        if let Some(f) = shared.as_mut() {
            f.seek(SeekFrom::Start(e.offset))?;
            f.read_exact(&mut wire)?;
        } else {
            read_at_exact(file, e.offset, &mut wire)?;
        }
        t_read += t.elapsed().as_secs_f64() * 1000.0;
        let t = Instant::now();
        let raw = decode_wire(wire, e.raw_len as usize, e.codec)?;
        t_decode += t.elapsed().as_secs_f64() * 1000.0;
        let t = Instant::now();
        let n = raw.len().min(dst.len());
        dst[..n].copy_from_slice(&raw[..n]);
        checksum = checksum.wrapping_add(dst[0] as u64 ^ ((dst[n - 1] as u64) << 8) ^ (n as u64));
        t_copy += t.elapsed().as_secs_f64() * 1000.0;
    }
    let wall_ms = wall.elapsed().as_secs_f64() * 1000.0;
    let raw_bytes: u64 = entries.iter().map(|e| e.raw_len as u64).sum();
    let wire_bytes: u64 = entries.iter().map(|e| e.wire_len as u64).sum();
    let n = entries.len() as u64;
    let mk = |stage: &str, ms: f64, bin: u64, bout: u64| StageMetric {
        run: "read-bench".into(),
        stage: stage.into(),
        ms,
        bytes_in: bin,
        bytes_out: bout,
        items: n,
    };
    let stages = if current_path {
        vec![
            mk("lookup", t_lookup, 0, 0),
            mk("disk_seek_read", t_read, 0, wire_bytes),
            mk("decompress", t_decode, wire_bytes, raw_bytes),
            mk("copy_to_dst", t_copy, raw_bytes, raw_bytes),
            mk("total_current_single", wall_ms, wire_bytes, raw_bytes),
        ]
    } else {
        vec![
            mk("lookup", t_lookup, 0, 0),
            mk("disk_pread", t_read, 0, wire_bytes),
            mk("decompress", t_decode, wire_bytes, raw_bytes),
            mk("copy_to_dst", t_copy, raw_bytes, raw_bytes),
            mk("total_new_single", wall_ms, wire_bytes, raw_bytes),
        ]
    };
    Ok((stages, checksum))
}

fn run_parallel(
    bin_path: &Path,
    entries: &[Entry],
    threads: usize,
) -> io::Result<(f64, u64)> {
    let base = File::open(bin_path)?;
    let wall = Instant::now();
    let (tx, rx) = std::sync::mpsc::channel::<u64>();
    let chunks: Vec<&[Entry]> = entries.chunks(entries.len().div_ceil(threads.max(1))).collect();
    let handles_res: io::Result<Vec<File>> = chunks.iter().map(|_| base.try_clone()).collect();
    let handles = handles_res?;
    std::thread::scope(|scope| {
        for (chunk, file) in chunks.into_iter().zip(handles) {
            let tx = tx.clone();
            scope.spawn(move || {
                let mut sum: u64 = 0;
                let mut dst = vec![0u8; 64 * 1024];
                for e in chunk {
                    let mut wire = vec![0u8; e.wire_len as usize];
                    if read_at_exact(&file, e.offset, &mut wire).is_err() {
                        continue;
                    }
                    if let Ok(raw) = decode_wire(wire, e.raw_len as usize, e.codec) {
                        let n = raw.len().min(dst.len());
                        dst[..n].copy_from_slice(&raw[..n]);
                        sum = sum.wrapping_add(dst[0] as u64 ^ ((dst[n - 1] as u64) << 8) ^ (n as u64));
                    }
                }
                let _ = tx.send(sum);
            });
        }
    });
    drop(tx);
    let mut checksum = 0u64;
    while let Ok(v) = rx.recv() {
        checksum = checksum.wrapping_add(v);
    }
    Ok((wall.elapsed().as_secs_f64() * 1000.0, checksum))
}

struct SimCache {
    disk: HashMap<u64, Entry>,
    ram: HashMap<u64, std::sync::Arc<Vec<u8>>>,
    ram_order: std::collections::VecDeque<u64>,
    ram_bytes: usize,
}

impl SimCache {
    fn insert_ram(&mut self, key: u64, data: std::sync::Arc<Vec<u8>>) {
        let len = data.len();
        if len > 512 * 1024 * 1024 {
            return;
        }
        if let Some(prev) = self.ram.remove(&key) {
            self.ram_bytes = self.ram_bytes.saturating_sub(prev.len());
        }
        while self.ram_bytes + len > 512 * 1024 * 1024 {
            let Some(old) = self.ram_order.pop_front() else { break };
            if let Some(removed) = self.ram.remove(&old) {
                self.ram_bytes = self.ram_bytes.saturating_sub(removed.len());
            }
        }
        self.ram_bytes += len;
        self.ram.insert(key, data);
        self.ram_order.push_back(key);
    }
}

/// Multi-reader replay of the two lock shapes. `current`: one Mutex held across
/// seek+read+decompress+L1-promotion per block (today's `BlockLruCache::get` under
/// `OriginClient.cache.lock()`). `new`: brief lock for the entry snapshot and the
/// promotion only; `pread` + decompress happen lock-free on a per-thread handle.
fn run_contended(
    bin_path: &Path,
    entries: &[Entry],
    threads: usize,
    current: bool,
    hog_threads: usize,
) -> io::Result<(f64, u64)> {
    use std::sync::Mutex;
    let file0 = File::open(bin_path)?;
    let sim = std::sync::Arc::new(Mutex::new(SimCache {
        disk: entries.iter().map(|e| (e.key, *e)).collect(),
        ram: HashMap::new(),
        ram_order: std::collections::VecDeque::new(),
        ram_bytes: 0,
    }));
    // Optional CPU hogs saturate every core with unrelated work (the game cooking
    // packages while reads happen). A lock held across IO+decode collapses under
    // preemption: the holder loses whole scheduler quanta with the lock held.
    let hog_stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let mut hog_handles = Vec::new();
    for _ in 0..hog_threads {
        let stop = std::sync::Arc::clone(&hog_stop);
        hog_handles.push(std::thread::spawn(move || {
            let mut x: u64 = 0x9e37_79b9;
            while !stop.load(std::sync::atomic::Ordering::Relaxed) {
                for _ in 0..1024 {
                    x ^= x << 13;
                    x ^= x >> 7;
                    x ^= x << 17;
                }
            }
            x
        }));
    }
    let wall = Instant::now();
    let (tx, rx) = std::sync::mpsc::channel::<u64>();
    let mut files: Vec<File> = Vec::with_capacity(threads);
    for _ in 0..threads {
        files.push(file0.try_clone()?);
    }
    std::thread::scope(|scope| {
        let mut handles = Vec::new();
        for (t, mut file) in (0..threads).zip(files) {
            let sim = std::sync::Arc::clone(&sim);
            let tx = tx.clone();
            // Interleaved slices: each reader walks its own strided sub-stream, like
            // concurrent UE package loaders touching disjoint files.
            let mine: Vec<Entry> = entries.iter().skip(t).step_by(threads).copied().collect();
            handles.push(scope.spawn(move || {
                let mut sum: u64 = 0;
                let mut dst = vec![0u8; 64 * 1024];
                for e in &mine {
                    let raw_arc: Option<std::sync::Arc<Vec<u8>>> = if current {
                        let mut c = sim.lock().unwrap();
                        match c.ram.get(&e.key).map(std::sync::Arc::clone) {
                            Some(hit) => Some(hit),
                            None => {
                                let meta = c.disk.get(&e.key).copied();
                                meta.and_then(|m| {
                                    let mut wire = vec![0u8; m.wire_len as usize];
                                    file.seek(SeekFrom::Start(m.offset)).ok()?;
                                    file.read_exact(&mut wire).ok()?;
                                    let raw = decode_wire(wire, m.raw_len as usize, m.codec).ok()?;
                                    let arc = std::sync::Arc::new(raw);
                                    c.insert_ram(m.key, std::sync::Arc::clone(&arc));
                                    Some(arc)
                                })
                            }
                        }
                    } else {
                        let (ram_hit, meta) = {
                            let c = sim.lock().unwrap();
                            (c.ram.get(&e.key).map(std::sync::Arc::clone), c.disk.get(&e.key).copied())
                        };
                        match (ram_hit, meta) {
                            (Some(hit), _) => Some(hit),
                            (None, Some(m)) => {
                                let mut wire = vec![0u8; m.wire_len as usize];
                                read_at_exact(&file, m.offset, &mut wire).ok().and_then(|()| {
                                    let raw = decode_wire(wire, m.raw_len as usize, m.codec).ok()?;
                                    let arc = std::sync::Arc::new(raw);
                                    sim.lock().unwrap().insert_ram(m.key, std::sync::Arc::clone(&arc));
                                    Some(arc)
                                })
                            }
                            _ => None,
                        }
                    };
                    if let Some(raw) = raw_arc {
                        let n = raw.len().min(dst.len());
                        dst[..n].copy_from_slice(&raw[..n]);
                        sum = sum.wrapping_add(dst[0] as u64 ^ ((dst[n - 1] as u64) << 8) ^ (n as u64));
                    }
                }
                let _ = tx.send(sum);
            }));
        }
        for h in handles {
            let _ = h.join();
        }
    });
    drop(tx);
    let mut checksum = 0u64;
    while let Ok(v) = rx.recv() {
        checksum = checksum.wrapping_add(v);
    }
    let elapsed = wall.elapsed().as_secs_f64() * 1000.0;
    hog_stop.store(true, std::sync::atomic::Ordering::Relaxed);
    for h in hog_handles {
        let _ = h.join();
    }
    Ok((elapsed, checksum))
}

/// Times the REAL `BlockLruCache::get` (the shipped code, lock held by caller across the
/// whole get) on a throwaway copy of the store. The copy is mandatory: opening a cache
/// whose index fails validation truncates the ring file, so the real store is never opened.
/// Zstd leg (catalog / Steam-chunk / texwire decode): compress a sample with the shipped
/// `compress_chunk`, then time shipped `decompress_chunk` over it. Before/after across
/// codec-backend changes shows up here directly.
fn zstd_leg(file: &File, entries: &[Entry]) -> io::Result<StageMetric> {
    let sample = &entries[..entries.len().min(4000)];
    let mut wires: Vec<(Vec<u8>, usize)> = Vec::with_capacity(sample.len());
    let mut raw_total: u64 = 0;
    for e in sample {
        let mut wire = vec![0u8; e.wire_len as usize];
        read_at_exact(file, e.offset, &mut wire)?;
        let raw = decode_wire(wire, e.raw_len as usize, e.codec)?;
        raw_total += raw.len() as u64;
        let (zwire, is_zstd) = crate::chunker::compress_chunk(&raw, crate::chunker::DEFAULT_ZSTD_LEVEL)?;
        if !is_zstd {
            continue;
        }
        wires.push((zwire, raw.len()));
    }
    let t0 = Instant::now();
    let mut checksum: u64 = 0;
    for (w, raw_len) in &wires {
        let raw = crate::chunker::decompress_chunk(w, *raw_len, true)?;
        checksum = checksum.wrapping_add(raw.first().copied().unwrap_or(0) as u64 ^ (raw.len() as u64) << 8);
    }
    let ms = t0.elapsed().as_secs_f64() * 1000.0;
    let _ = checksum;
    Ok(StageMetric {
        run: "read-bench".into(),
        stage: "zstd_leg_decode".into(),
        ms,
        bytes_in: wires.iter().map(|(w, _)| w.len() as u64).sum(),
        bytes_out: raw_total,
        items: wires.len() as u64,
    })
}

fn run_real_current(
    cache_dir: &Path,
    entries: &[Entry],
    threads: usize,
) -> io::Result<Vec<StageMetric>> {
    use crate::origin::{BlockLruCache, BlockSnapshot};
    use std::sync::Mutex;
    let tmp = std::env::temp_dir().join(format!("ark-stream-read-bench-real-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&tmp);
    std::fs::create_dir_all(&tmp)?;
    std::fs::copy(cache_dir.join("ark-stream-l2.bin"), tmp.join("ark-stream-l2.bin"))?;
    std::fs::copy(cache_dir.join("ark-stream-l2.idx"), tmp.join("ark-stream-l2.idx"))?;
    let result = (|| -> io::Result<Vec<StageMetric>> {
        let cache = BlockLruCache::open_with_fingerprint(
            Some(tmp.clone()),
            512 * 1024 * 1024,
            usize::MAX,
            0,
        )?;
        let raw_bytes: u64 = entries.iter().map(|e| e.raw_len as u64).sum();
        let wire_bytes: u64 = entries.iter().map(|e| e.wire_len as u64).sum();
        let mk = |stage: &str, ms: f64| StageMetric {
            run: "read-bench".into(),
            stage: stage.into(),
            ms,
            bytes_in: wire_bytes,
            bytes_out: raw_bytes,
            items: entries.len() as u64,
        };
        // Single-threaded, exact current shape: caller holds the cache Mutex across get().
        let cache = std::sync::Arc::new(Mutex::new(cache));
        let t0 = Instant::now();
        let mut hits = 0u64;
        let mut checksum: u64 = 0;
        for e in entries {
            let mut c = cache.lock().unwrap();
            if let Ok(Some(data)) = c.get(e.key) {
                hits += 1;
                checksum = checksum.wrapping_add(data.first().copied().unwrap_or(0) as u64 ^ (data.len() as u64) << 8);
            }
        }
        let single_ms = t0.elapsed().as_secs_f64() * 1000.0;
        // Second single pass on a fresh cache over the same copy (first-touch control).
        let cache_b = std::sync::Arc::new(Mutex::new(BlockLruCache::open_with_fingerprint(
            Some(tmp.clone()),
            512 * 1024 * 1024,
            usize::MAX,
            0,
        )?));
        let t0 = Instant::now();
        for e in entries {
            let mut c = cache_b.lock().unwrap();
            let _ = c.get(e.key);
        }
        let single2_ms = t0.elapsed().as_secs_f64() * 1000.0;
        // No-eviction control: L1 cap far above the sampled working set.
        let cache_c = std::sync::Arc::new(Mutex::new(BlockLruCache::open_with_fingerprint(
            Some(tmp.clone()),
            8 * 1024 * 1024 * 1024,
            usize::MAX,
            0,
        )?));
        let t0 = Instant::now();
        for e in entries {
            let mut c = cache_c.lock().unwrap();
            let _ = c.get(e.key);
        }
        let bigram_ms = t0.elapsed().as_secs_f64() * 1000.0;
        if hits != entries.len() as u64 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("real cache answered {hits}/{} sampled blocks", entries.len()),
            ));
        }
        // Contended: N reader threads, same per-get lock shape, interleaved keys.
        // Fresh cache so every sampled block is an L2 hit again (not L1-promoted).
        let cache2 = std::sync::Arc::new(Mutex::new(BlockLruCache::open_with_fingerprint(
            Some(tmp.clone()),
            512 * 1024 * 1024,
            usize::MAX,
            0,
        )?));
        let t0 = Instant::now();
        std::thread::scope(|scope| {
            for t in 0..threads {
                let cache2 = std::sync::Arc::clone(&cache2);
                let mine: Vec<Entry> = entries.iter().skip(t).step_by(threads).copied().collect();
                scope.spawn(move || {
                    for e in &mine {
                        let mut c = cache2.lock().unwrap();
                        let _ = c.get(e.key);
                    }
                });
            }
        });
        let cont_ms = t0.elapsed().as_secs_f64() * 1000.0;
        // NEW shape on shipped code: brief lock for snapshot_block, lock-free
        // load_disk_snapshot (pread+decode), brief lock for finish_disk_hit.
        // This is exactly what OriginFileHandle::read now does per block.
        fn get_new(cache: &Mutex<BlockLruCache>, key: u64) -> Option<std::sync::Arc<Vec<u8>>> {
            let snap = {
                let mut c = cache.lock().unwrap();
                c.snapshot_block(key)
            };
            match snap {
                Some(BlockSnapshot::Ram(d)) => Some(d),
                Some(BlockSnapshot::Disk { file, offset, wire_len, raw_len, codec, was_prefetch }) => {
                    let raw = BlockLruCache::load_disk_snapshot(&file, offset, wire_len, raw_len, codec).ok()?;
                    let arc = std::sync::Arc::new(raw);
                    cache.lock().unwrap().finish_disk_hit(key, std::sync::Arc::clone(&arc), was_prefetch);
                    Some(arc)
                }
                None => None,
            }
        }
        let cache_d = std::sync::Arc::new(Mutex::new(BlockLruCache::open_with_fingerprint(
            Some(tmp.clone()),
            512 * 1024 * 1024,
            usize::MAX,
            0,
        )?));
        let t0 = Instant::now();
        let mut hits_new = 0u64;
        for e in entries {
            if get_new(&cache_d, e.key).is_some() {
                hits_new += 1;
            }
        }
        let new_single_ms = t0.elapsed().as_secs_f64() * 1000.0;
        if hits_new != entries.len() as u64 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("new-shape cache answered {hits_new}/{} sampled blocks", entries.len()),
            ));
        }
        let cache_e = std::sync::Arc::new(Mutex::new(BlockLruCache::open_with_fingerprint(
            Some(tmp.clone()),
            512 * 1024 * 1024,
            usize::MAX,
            0,
        )?));
        let t0 = Instant::now();
        std::thread::scope(|scope| {
            for t in 0..threads {
                let cache_e = std::sync::Arc::clone(&cache_e);
                let mine: Vec<Entry> = entries.iter().skip(t).step_by(threads).copied().collect();
                scope.spawn(move || {
                    for e in &mine {
                        let _ = get_new(&cache_e, e.key);
                    }
                });
            }
        });
        let new_cont_ms = t0.elapsed().as_secs_f64() * 1000.0;
        let _ = checksum;
        Ok(vec![
            mk("real_get_current_single", single_ms),
            mk("real_get_current_single2", single2_ms),
            mk("real_get_bigram_single", bigram_ms),
            mk(&format!("real_get_current_x{threads}"), cont_ms),
            mk("real_get_new_single", new_single_ms),
            mk(&format!("real_get_new_x{threads}"), new_cont_ms),
        ])
    })();
    let _ = std::fs::remove_dir_all(&tmp);
    result
}

pub fn run(cache_dir: &Path, blocks: usize, threads: usize) -> io::Result<ReadBenchReport> {
    let idx_path = cache_dir.join("ark-stream-l2.idx");
    let bin_path = cache_dir.join("ark-stream-l2.bin");
    let entries = load_entries(&idx_path, blocks)?;
    if entries.is_empty() {
        return Err(io::Error::new(io::ErrorKind::NotFound, "no readable L2 entries"));
    }
    // Warm-up pass over a slice (page cache + allocator), untimed.
    let warm = &entries[..entries.len().min(256)];
    let warm_file = OpenOptions::new().read(true).open(&bin_path)?;
    let _ = run_pass(&warm_file, warm, true);

    let file = OpenOptions::new().read(true).open(&bin_path)?;
    let (mut metrics, seed) = run_pass(&file, &entries, true)?;
    let (new_metrics, checksum_new) = run_pass(&file, &entries, false)?;
    metrics.extend(new_metrics);
    let threads = if threads == 0 {
        std::thread::available_parallelism().map(|n| n.get()).unwrap_or(4)
    } else {
        threads
    };
    let (par_ms, checksum_par) = run_parallel(&bin_path, &entries, threads)?;
    let raw_bytes: u64 = entries.iter().map(|e| e.raw_len as u64).sum();
    let wire_bytes: u64 = entries.iter().map(|e| e.wire_len as u64).sum();
    metrics.push(StageMetric {
        run: "read-bench".into(),
        stage: format!("total_new_parallel_x{threads}"),
        ms: par_ms,
        bytes_in: wire_bytes,
        bytes_out: raw_bytes,
        items: entries.len() as u64,
    });
    let hog: usize = std::env::var("ARK_STREAM_READ_BENCH_HOG").ok().and_then(|v| v.parse().ok()).unwrap_or(0);
    let mut extra_checksums = vec![seed];
    let (cont_cur_ms, checksum_cur) = run_contended(&bin_path, &entries, threads, true, 0)?;
    metrics.push(StageMetric {
        run: "read-bench".into(),
        stage: format!("contended_current_x{threads}"),
        ms: cont_cur_ms,
        bytes_in: wire_bytes,
        bytes_out: raw_bytes,
        items: entries.len() as u64,
    });
    let (cont_new_ms, checksum_cont_new) = run_contended(&bin_path, &entries, threads, false, 0)?;
    metrics.push(StageMetric {
        run: "read-bench".into(),
        stage: format!("contended_new_x{threads}"),
        ms: cont_new_ms,
        bytes_in: wire_bytes,
        bytes_out: raw_bytes,
        items: entries.len() as u64,
    });
    metrics.push(zstd_leg(&file, &entries)?);
    metrics.extend(run_real_current(cache_dir, &entries, threads)?);
    if hog > 0 {
        let (ms, cs) = run_contended(&bin_path, &entries, threads, true, hog)?;
        extra_checksums.push(cs);
        metrics.push(StageMetric {
            run: "read-bench".into(),
            stage: format!("contended_current_hog{hog}_x{threads}"),
            ms,
            bytes_in: wire_bytes,
            bytes_out: raw_bytes,
            items: entries.len() as u64,
        });
        let (ms, cs) = run_contended(&bin_path, &entries, threads, false, hog)?;
        extra_checksums.push(cs);
        metrics.push(StageMetric {
            run: "read-bench".into(),
            stage: format!("contended_new_hog{hog}_x{threads}"),
            ms,
            bytes_in: wire_bytes,
            bytes_out: raw_bytes,
            items: entries.len() as u64,
        });
    }
    // All passes decode identical bytes; checksums must agree (Raw may differ only if a
    // codec path changes bytes, which would be a correctness bug).
    if seed != checksum_new || seed != checksum_par || seed != checksum_cur || seed != checksum_cont_new || extra_checksums.iter().any(|&c| c != seed) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("checksum mismatch across passes: {seed} {checksum_new} {checksum_par}"),
        ));
    }
    Ok(ReadBenchReport { metrics, blocks: entries.len(), raw_bytes, wire_bytes, checksum: seed })
}

pub fn format_report(r: &ReadBenchReport) -> String {
    let mut s = String::new();
    s.push_str(&format!(
        "read-bench: {} blocks | raw {:.2} GiB | wire {:.2} GiB | checksum {:#x}\n",
        r.blocks,
        r.raw_bytes as f64 / (1024.0 * 1024.0 * 1024.0),
        r.wire_bytes as f64 / (1024.0 * 1024.0 * 1024.0),
        r.checksum
    ));
    s.push_str(&format!("{:<26} {:>10} {:>12} {:>12} {}\n", "stage", "ms", "MB/s(in)", "MB/s(out)", "items"));
    for m in &r.metrics {
        s.push_str(&format!(
            "{:<26} {:>10.1} {:>12.1} {:>12.1} {}\n",
            m.stage,
            m.ms,
            mbps(m.bytes_in, m.ms),
            mbps(m.bytes_out, m.ms),
            m.items
        ));
    }
    s
}

/// CLI entry (`ark-stream read-bench` in `main.rs`): bench, print table, optional JSONL.
pub fn run_cli(cache_dir: &Path, blocks: usize, threads: usize, jsonl: Option<&Path>) {
    match run(cache_dir, blocks, threads) {
        Ok(r) => {
            print!("{}", format_report(&r));
            if let Some(p) = jsonl {
                if let Err(e) = write_jsonl(p, &r) {
                    eprintln!("read-bench: jsonl write failed: {e}");
                    std::process::exit(1);
                }
            }
        }
        Err(e) => {
            eprintln!("read-bench: {e}");
            std::process::exit(1);
        }
    }
}

pub fn write_jsonl(path: &Path, r: &ReadBenchReport) -> io::Result<()> {
    let mut f = std::fs::File::create(path)?;
    for m in &r.metrics {
        writeln!(f, "{}", m.to_jsonl())?;
    }
    Ok(())
}
