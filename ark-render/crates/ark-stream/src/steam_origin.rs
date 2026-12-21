//! Steam's CDN as Tiny's origin (`steam://depot/<depot>/<gid>`, Stage 23.3).
//!
//! The catalog comes from the depot manifest(s) the installer copied to
//! `<Tiny>/OpenARK/steam/<depot>_<gid>.manifest`; bytes come from Valve's public CDN as whole
//! SteamPipe chunks (~1 MiB plaintext), decrypted with the player's own cached depot key
//! (`Steam/config/config.vdf`, held in memory only, never logged). `OriginClient` keeps its
//! 64 KiB block cache, read-ahead and prefetch on top; this layer adds:
//! - block run -> overlapping chunks -> parallel (<= [`MAX_PARALLEL_CHUNKS`]) GETs -> slice;
//! - a bounded decompressed-chunk memo ([`DEFAULT_MEMO_CHUNKS`]) so the 16 sibling 64 KiB
//!   blocks of one chunk cost one GET;
//! - single-flight per chunk id, so racing readers never download the same chunk twice.
//!
//! DLC map depots are merged when their manifest sits in the same folder and Steam has their
//! key; a missing DLC key leaves that DLC's files out of the catalog (they report missing).

use std::collections::{HashMap, HashSet};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::Instant;

use ark_contracts::stream_origin::{STEAM_MANIFEST_DIR, SteamDepotOrigin};
use steam_content::{Cdn, Chunk, DepotKey, Manifest, ManifestFile, SteamRoot};

use crate::origin::{
    catalog_fingerprint, infer_world_xy, ChunkOriginStats, OriginFileMeta, OriginSource, DEFAULT_MTIME_TICKS,
    ORIGIN_SCAN_SUBTREES,
};

/// The one message a player sees when Tiny cannot read from Steam.
pub const TINY_STEAM_KEY_MESSAGE: &str = "Tiny needs ARK's Steam key — open OpenARK and press Install Tiny";
/// Decompressed chunks kept in RAM (~1 MiB each).
pub const DEFAULT_MEMO_CHUNKS: usize = 64;
/// Concurrent chunk GETs for one block run.
pub const MAX_PARALLEL_CHUNKS: usize = 8;
const LATENCY_SAMPLES: usize = 4096;

/// Fetches one chunk's verified plaintext. The real one is [`CdnFetcher`]; tests use fakes.
pub trait ChunkFetcher: Send + Sync {
    fn fetch_plain(&self, depot: u32, chunk: &Chunk) -> Result<Vec<u8>, String>;
}

/// Valve's public CDN with host failover; decrypt + SHA-1/Adler-32 verify in `steam_content`.
/// The server directory GET (`Cdn::discover`, 0.1-3 s) runs on the first chunk miss, not in
/// [`SteamOrigin::open`]: a payload hot-swap with a warm cache never touches the network, and
/// racing first misses wait for the one discovery.
pub struct CdnFetcher {
    cdn: Mutex<Option<Arc<Cdn>>>,
    keys: HashMap<u32, DepotKey>,
}

impl CdnFetcher {
    fn cdn(&self) -> Result<Arc<Cdn>, String> {
        let mut g = self.cdn.lock().map_err(|_| "Steam CDN lock poisoned".to_string())?;
        if let Some(c) = g.as_ref() {
            return Ok(Arc::clone(c));
        }
        let c = Arc::new(Cdn::discover().map_err(|e| format!("Steam CDN: {e}"))?);
        *g = Some(Arc::clone(&c));
        Ok(c)
    }
}

impl ChunkFetcher for CdnFetcher {
    fn fetch_plain(&self, depot: u32, chunk: &Chunk) -> Result<Vec<u8>, String> {
        let key = self.keys.get(&depot).ok_or_else(|| format!("no depot key for {depot}"))?;
        self.cdn()?.fetch_plain_chunk(depot, key, chunk).map_err(|e| e.to_string())
    }
}

/// Files of one depot manifest (pre-catalog).
#[derive(Debug)]
pub struct DepotFiles {
    pub depot: u32,
    pub gid: u64,
    pub files: Vec<ManifestFile>,
}

type ChunkKey = (u32, [u8; 20]);

#[derive(Default)]
struct Memo {
    tick: u64,
    done: HashMap<ChunkKey, (Arc<Vec<u8>>, u64)>,
    inflight: HashSet<ChunkKey>,
}

#[derive(Default)]
struct Stats {
    gets: AtomicU64,
    get_failures: AtomicU64,
    net_bytes: AtomicU64,
    requested: AtomicU64,
    hits: AtomicU64,
    misses: AtomicU64,
    waits: AtomicU64,
    lat_us: Mutex<Vec<u64>>,
    lat_seen: AtomicUsize,
}

/// The Steam-CDN [`OriginSource`].
pub struct SteamOrigin {
    catalog: Vec<OriginFileMeta>,
    /// `(depot, manifest entry)` per `file_id`.
    entries: Vec<(u32, ManifestFile)>,
    fingerprint: u64,
    depots: Vec<(u32, u64)>,
    fetcher: Box<dyn ChunkFetcher>,
    memo_cap: usize,
    memo: Mutex<Memo>,
    memo_cv: Condvar,
    stats: Stats,
}

fn in_scan_subtrees(lower: &str) -> bool {
    ORIGIN_SCAN_SUBTREES.iter().any(|s| {
        lower.len() > s.len() && lower.as_bytes()[s.len()] == b'/' && lower[..s.len()].eq_ignore_ascii_case(s)
    })
}

impl SteamOrigin {
    /// Builds the catalog from depot manifests (first depot wins on duplicate paths), keeping
    /// every file under [`ORIGIN_SCAN_SUBTREES`] except `.sm4` shader caches (as `ark-stream serve`).
    pub fn from_depots(depots: Vec<DepotFiles>, fetcher: Box<dyn ChunkFetcher>, memo_cap: usize) -> Self {
        let depot_ids: Vec<(u32, u64)> = depots.iter().map(|d| (d.depot, d.gid)).collect();
        let mut seen = HashSet::new();
        let mut rows: Vec<(String, u32, ManifestFile)> = Vec::new();
        for d in depots {
            for f in d.files {
                let lower = f.name.to_ascii_lowercase();
                if f.is_dir() || !in_scan_subtrees(&lower) || lower.ends_with(".sm4") || !seen.insert(lower.clone()) {
                    continue;
                }
                rows.push((lower, d.depot, f));
            }
        }
        rows.sort_unstable_by(|a, b| a.0.cmp(&b.0));
        let mut catalog = Vec::with_capacity(rows.len());
        let mut entries = Vec::with_capacity(rows.len());
        for (i, (lower, depot, f)) in rows.into_iter().enumerate() {
            catalog.push(OriginFileMeta {
                file_id: i as u32,
                rel_path: f.name.clone(),
                world_xy: infer_world_xy(&lower),
                lower_path: lower,
                size: f.size,
                mtime_ticks: DEFAULT_MTIME_TICKS,
            });
            entries.push((depot, f));
        }
        // Same paths and sizes can carry new bytes in a new manifest: the gids are part of the key.
        let mut fp = catalog_fingerprint(&catalog);
        for &(depot, gid) in &depot_ids {
            for b in depot.to_le_bytes().into_iter().chain(gid.to_le_bytes()) {
                fp = (fp ^ b as u64).wrapping_mul(0x0000_0100_0000_01b3);
            }
        }
        Self {
            catalog,
            entries,
            fingerprint: fp.max(1),
            depots: depot_ids,
            fetcher,
            memo_cap: memo_cap.max(1),
            memo: Mutex::new(Memo::default()),
            memo_cv: Condvar::new(),
            stats: Stats::default(),
        }
    }

    /// Opens the Tiny install at `tiny_root` for `origin`: manifests from
    /// `<tiny_root>/OpenARK/steam`, keys from the local Steam client, chunks from Valve's CDN
    /// (found on the first chunk miss). Every failure is a plain message starting with
    /// [`TINY_STEAM_KEY_MESSAGE`].
    pub fn open(tiny_root: &Path, origin: SteamDepotOrigin) -> Result<Self, String> {
        let steam = SteamRoot::discover().map_err(|e| format!("{TINY_STEAM_KEY_MESSAGE} ({e})"))?;
        let dir = tiny_root.join(STEAM_MANIFEST_DIR);
        let (depots, keys) = load_depots(&dir, origin, &|d| steam.depot_key(d).map_err(|e| e.to_string()))?;
        Ok(Self::from_depots(depots, Box::new(CdnFetcher { cdn: Mutex::new(None), keys }), DEFAULT_MEMO_CHUNKS))
    }

    /// `(depot, gid)` of every merged manifest, base depot first.
    pub fn depots(&self) -> &[(u32, u64)] {
        &self.depots
    }

    /// Verified plaintext of one chunk: memo hit, wait on an in-flight GET, or lead the GET.
    fn chunk(&self, depot: u32, chunk: &Chunk) -> io::Result<Arc<Vec<u8>>> {
        let key = (depot, chunk.id);
        let mut waited = false;
        {
            let mut g = self.memo.lock().map_err(|_| io::Error::other("chunk memo poisoned"))?;
            loop {
                g.tick += 1;
                let tick = g.tick;
                if let Some((data, t)) = g.done.get_mut(&key) {
                    *t = tick;
                    let data = Arc::clone(data);
                    let ctr = if waited { &self.stats.waits } else { &self.stats.hits };
                    ctr.fetch_add(1, Ordering::Relaxed);
                    return Ok(data);
                }
                if !g.inflight.contains(&key) {
                    g.inflight.insert(key);
                    break;
                }
                waited = true;
                g = self.memo_cv.wait(g).map_err(|_| io::Error::other("chunk memo poisoned"))?;
            }
        }
        self.stats.misses.fetch_add(1, Ordering::Relaxed);
        let t0 = Instant::now();
        let res = self.fetcher.fetch_plain(depot, chunk).and_then(|plain| {
            if plain.len() == chunk.uncompressed_len as usize {
                Ok(Arc::new(plain))
            } else {
                Err(format!("chunk {}: {} B, manifest says {}", chunk.id_hex(), plain.len(), chunk.uncompressed_len))
            }
        });
        self.record_get(&res, chunk, t0);
        let mut g = self.memo.lock().map_err(|_| io::Error::other("chunk memo poisoned"))?;
        g.inflight.remove(&key);
        if let Ok(data) = &res {
            g.tick += 1;
            let tick = g.tick;
            g.done.insert(key, (Arc::clone(data), tick));
            while g.done.len() > self.memo_cap {
                let Some(old) = g.done.iter().min_by_key(|(_, (_, t))| *t).map(|(k, _)| *k) else { break };
                g.done.remove(&old);
            }
        }
        drop(g);
        self.memo_cv.notify_all();
        res.map_err(io::Error::other)
    }

    fn record_get(&self, res: &Result<Arc<Vec<u8>>, String>, chunk: &Chunk, t0: Instant) {
        self.stats.gets.fetch_add(1, Ordering::Relaxed);
        if res.is_err() {
            self.stats.get_failures.fetch_add(1, Ordering::Relaxed);
            return;
        }
        self.stats.net_bytes.fetch_add(chunk.compressed_len as u64, Ordering::Relaxed);
        let us = t0.elapsed().as_micros() as u64;
        let n = self.stats.lat_seen.fetch_add(1, Ordering::Relaxed);
        if let Ok(mut v) = self.stats.lat_us.lock() {
            if v.len() < LATENCY_SAMPLES {
                v.push(us);
            } else {
                v[n % LATENCY_SAMPLES] = us;
            }
        }
    }
}

impl OriginSource for SteamOrigin {
    fn files(&self) -> Vec<OriginFileMeta> {
        self.catalog.clone()
    }

    fn fingerprint(&self) -> u64 {
        self.fingerprint
    }

    fn read(&self, file_id: u32, offset: u64, len: u64) -> io::Result<Vec<u8>> {
        let (depot, file) = self
            .entries
            .get(file_id as usize)
            .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, format!("file_id {file_id}")))?;
        let end = offset.saturating_add(len).min(file.size);
        if offset >= end {
            return Ok(Vec::new());
        }
        self.stats.requested.fetch_add(end - offset, Ordering::Relaxed);
        let chunks = file.chunks_for_range(offset, end - offset);
        let plains: Vec<io::Result<Arc<Vec<u8>>>> = if chunks.len() <= 1 {
            chunks.iter().map(|c| self.chunk(*depot, c)).collect()
        } else {
            let slots: Vec<Mutex<Option<io::Result<Arc<Vec<u8>>>>>> = chunks.iter().map(|_| Mutex::new(None)).collect();
            let next = AtomicUsize::new(0);
            std::thread::scope(|s| {
                for _ in 0..chunks.len().min(MAX_PARALLEL_CHUNKS) {
                    s.spawn(|| {
                        loop {
                            let i = next.fetch_add(1, Ordering::Relaxed);
                            let Some(c) = chunks.get(i) else { break };
                            let r = self.chunk(*depot, c);
                            if let Ok(mut slot) = slots[i].lock() {
                                *slot = Some(r);
                            }
                        }
                    });
                }
            });
            slots
                .into_iter()
                .map(|m| m.into_inner().ok().flatten().unwrap_or_else(|| Err(io::Error::other("chunk worker died"))))
                .collect()
        };
        let mut out = Vec::with_capacity((end - offset) as usize);
        for (c, plain) in chunks.iter().zip(plains) {
            let plain = plain?;
            if c.offset.max(offset) != offset + out.len() as u64 {
                break; // gap in the manifest's chunk list
            }
            let lo = (offset.max(c.offset) - c.offset) as usize;
            let hi = (end.min(c.end()) - c.offset) as usize;
            out.extend_from_slice(&plain[lo..hi]);
        }
        if out.len() as u64 != end - offset {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("{}: chunks cover {} of [{offset}, {end})", file.name, out.len()),
            ));
        }
        Ok(out)
    }

    fn network_bytes(&self) -> Option<u64> {
        Some(self.stats.net_bytes.load(Ordering::Relaxed))
    }

    fn chunk_stats(&self) -> Option<ChunkOriginStats> {
        let s = &self.stats;
        let (p50, p95) = match s.lat_us.lock() {
            Ok(v) if !v.is_empty() => {
                let mut v = v.clone();
                v.sort_unstable();
                let at = |p: f64| v[(((v.len() - 1) as f64) * p).round() as usize] as f64 / 1000.0;
                (at(0.50), at(0.95))
            }
            _ => (0.0, 0.0),
        };
        Some(ChunkOriginStats {
            chunk_gets: s.gets.load(Ordering::Relaxed),
            chunk_get_failures: s.get_failures.load(Ordering::Relaxed),
            network_bytes: s.net_bytes.load(Ordering::Relaxed),
            requested_bytes: s.requested.load(Ordering::Relaxed),
            memo_hits: s.hits.load(Ordering::Relaxed),
            memo_misses: s.misses.load(Ordering::Relaxed),
            single_flight_waits: s.waits.load(Ordering::Relaxed),
            fetch_p50_ms: p50,
            fetch_p95_ms: p95,
        })
    }
}

/// Reads the base manifest (must match `origin` exactly) plus any DLC depot manifests in `dir`
/// whose key `key_for` can supply. Returns the depots (base first) and the keys to fetch with.
pub fn load_depots(
    dir: &Path,
    origin: SteamDepotOrigin,
    key_for: &dyn Fn(u32) -> Result<DepotKey, String>,
) -> Result<(Vec<DepotFiles>, HashMap<u32, DepotKey>), String> {
    let fail = |why: String| format!("{TINY_STEAM_KEY_MESSAGE} ({why})");
    let base_path = dir.join(origin.manifest_file_name());
    if !base_path.is_file() {
        return Err(fail(format!("missing {}", base_path.display())));
    }
    let base_key = key_for(origin.depot).map_err(|e| fail(format!("depot {}: {e}", origin.depot)))?;
    let base = parse_manifest(&base_path, &base_key).map_err(fail)?;
    if base.depot_id != origin.depot || base.gid != origin.gid {
        return Err(fail(format!(
            "{} is depot {} manifest {}, expected {}",
            base_path.display(),
            base.depot_id,
            base.gid,
            origin.url()
        )));
    }
    let mut depots = vec![DepotFiles { depot: base.depot_id, gid: base.gid, files: base.files }];
    let mut keys = HashMap::from([(origin.depot, base_key)]);
    for (dlc, path) in dlc_manifests(dir, origin.depot) {
        // A DLC without a key (not owned / never downloaded) or a bad manifest is left out:
        // its files report missing instead of failing Tiny.
        let Ok(key) = key_for(dlc.depot) else { continue };
        let Ok(m) = parse_manifest(&path, &key) else { continue };
        if m.depot_id != dlc.depot || m.gid != dlc.gid {
            continue;
        }
        depots.push(DepotFiles { depot: m.depot_id, gid: m.gid, files: m.files });
        keys.insert(dlc.depot, key);
    }
    Ok((depots, keys))
}

fn parse_manifest(path: &Path, key: &DepotKey) -> Result<Manifest, String> {
    let bytes = std::fs::read(path).map_err(|e| format!("{}: {e}", path.display()))?;
    Manifest::parse(&bytes, Some(key)).map_err(|e| format!("{}: {e}", path.display()))
}

/// Other depots' `<depot>_<gid>.manifest` files in `dir`; newest file wins per depot.
fn dlc_manifests(dir: &Path, base_depot: u32) -> Vec<(SteamDepotOrigin, PathBuf)> {
    let mut best: HashMap<u32, (SteamDepotOrigin, PathBuf, std::time::SystemTime)> = HashMap::new();
    let Ok(rd) = std::fs::read_dir(dir) else { return Vec::new() };
    for e in rd.flatten() {
        let name = e.file_name().to_string_lossy().into_owned();
        let Some(o) = SteamDepotOrigin::from_manifest_file_name(&name) else { continue };
        if o.depot == base_depot {
            continue;
        }
        let mtime = e.metadata().and_then(|m| m.modified()).unwrap_or(std::time::UNIX_EPOCH);
        if best.get(&o.depot).is_none_or(|b| mtime > b.2) {
            best.insert(o.depot, (o, e.path(), mtime));
        }
    }
    let mut v: Vec<_> = best.into_values().map(|(o, p, _)| (o, p)).collect();
    v.sort_by_key(|(o, _)| o.depot);
    v
}

/// Tiny install root from the game exe folder (`<root>/ShooterGame/Binaries/Win64`).
pub fn tiny_root_from_exe_dir(exe_dir: &Path) -> Option<PathBuf> {
    exe_dir.ancestors().nth(3).map(Path::to_path_buf)
}

#[cfg(test)]
mod tests;
