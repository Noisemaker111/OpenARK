//! SteamOrigin with synthetic manifests and fake fetchers (no network, no Steam).

use super::*;
use crate::origin::{OriginClient, OriginClientConfig};
use std::sync::atomic::AtomicBool;
use std::time::Duration;

const BASE: u32 = 346_111;

/// Deterministic file bytes so any slice can be checked without storing it.
fn byte_at(seed: u32, pos: u64) -> u8 {
    (pos.wrapping_mul(31).wrapping_add(seed as u64 * 7) % 251) as u8
}

/// Fake CDN: plaintext computed from the chunk id (seed, offset, len encoded in the id).
#[derive(Default)]
struct FakeFetcher {
    gets: AtomicU64,
    delay_ms: u64,
    fail: AtomicBool,
}

fn chunk_id(seed: u32, offset: u64, len: u32) -> [u8; 20] {
    let mut id = [0u8; 20];
    id[..4].copy_from_slice(&seed.to_le_bytes());
    id[4..12].copy_from_slice(&offset.to_le_bytes());
    id[12..16].copy_from_slice(&len.to_le_bytes());
    id
}

impl ChunkFetcher for Arc<FakeFetcher> {
    fn fetch_plain(&self, _depot: u32, chunk: &Chunk) -> Result<Vec<u8>, String> {
        self.gets.fetch_add(1, Ordering::SeqCst);
        if self.delay_ms > 0 {
            std::thread::sleep(Duration::from_millis(self.delay_ms));
        }
        if self.fail.load(Ordering::SeqCst) {
            return Err("cdn down".into());
        }
        let seed = u32::from_le_bytes(chunk.id[..4].try_into().unwrap());
        Ok((0..chunk.uncompressed_len as u64).map(|i| byte_at(seed, chunk.offset + i)).collect())
    }
}

fn mfile(name: &str, seed: u32, size: u64, chunk: u32) -> ManifestFile {
    let mut chunks = Vec::new();
    let mut off = 0;
    while off < size {
        let len = (size - off).min(chunk as u64) as u32;
        chunks.push(Chunk {
            id: chunk_id(seed, off, len),
            checksum: 0,
            offset: off,
            compressed_len: len / 2 + 1,
            uncompressed_len: len,
        });
        off += len as u64;
    }
    ManifestFile { name: name.into(), size, flags: 0, sha_content: Vec::new(), chunks }
}

const UMAP: &str = "ShooterGame/Content/Maps/TheIslandSubMaps/TheIsland.umap";

fn origin(delay_ms: u64, memo_cap: usize) -> (SteamOrigin, Arc<FakeFetcher>) {
    let fetcher = Arc::new(FakeFetcher { delay_ms, ..Default::default() });
    let files = vec![
        mfile(UMAP, 1, 2_500, 1_000), // last chunk is partial (500 B)
        mfile("ShooterGame/Content/Small.uasset", 2, 300, 1_000),
        mfile("ShooterGame/Binaries/Win64/ShooterGame.exe", 3, 100, 1_000), // outside subtrees
        mfile("Engine/Content/Shader.sm4", 4, 100, 1_000),                  // skipped like `serve`
        ManifestFile { name: "ShooterGame/Content/Maps".into(), size: 0, flags: 0x40, sha_content: vec![], chunks: vec![] },
    ];
    let o = SteamOrigin::from_depots(
        vec![DepotFiles { depot: BASE, gid: 77, files }],
        Box::new(Arc::clone(&fetcher)),
        memo_cap,
    );
    (o, fetcher)
}

fn fid(o: &SteamOrigin, path: &str) -> u32 {
    o.catalog.iter().find(|m| m.lower_path == path.to_ascii_lowercase()).unwrap().file_id
}

fn want(seed: u32, a: u64, b: u64) -> Vec<u8> {
    (a..b).map(|p| byte_at(seed, p)).collect()
}

#[test]
fn catalog_keeps_scan_subtrees_sorted_and_fingerprints_the_gid() {
    let (o, _) = origin(0, 8);
    assert!(Arc::ptr_eq(&o.catalog, &o.shared_files()));
    assert!(o.entries.iter().all(|(_, f)| f.name.capacity() == 0));
    let paths: Vec<&str> = o.catalog.iter().map(|m| m.rel_path.as_str()).collect();
    assert_eq!(paths, ["ShooterGame/Content/Maps/TheIslandSubMaps/TheIsland.umap", "ShooterGame/Content/Small.uasset"]);
    assert!(o.catalog.iter().enumerate().all(|(i, m)| m.file_id == i as u32));
    assert_eq!(o.catalog[0].size, 2_500);

    let other = SteamOrigin::from_depots(
        vec![DepotFiles { depot: BASE, gid: 78, files: vec![mfile(UMAP, 1, 2_500, 1_000), mfile("ShooterGame/Content/Small.uasset", 2, 300, 1_000)] }],
        Box::new(Arc::new(FakeFetcher::default())),
        8,
    );
    assert_eq!(catalog_fingerprint(&o.catalog), catalog_fingerprint(&other.catalog));
    assert_ne!(o.fingerprint(), other.fingerprint(), "a new gid must invalidate the persistent cache");
}

#[test]
fn dlc_depots_merge_and_base_wins_duplicate_paths() {
    let o = SteamOrigin::from_depots(
        vec![
            DepotFiles { depot: BASE, gid: 1, files: vec![mfile(UMAP, 1, 10, 4)] },
            DepotFiles {
                depot: 375_354,
                gid: 2,
                files: vec![mfile(UMAP, 9, 99, 4), mfile("ShooterGame/Content/Maps/ScorchedEarth/SE.umap", 5, 20, 8)],
            },
        ],
        Box::new(Arc::new(FakeFetcher::default())),
        8,
    );
    assert_eq!(o.catalog.len(), 2);
    let umap = fid(&o, UMAP);
    assert_eq!((o.entries[umap as usize].0, o.catalog[umap as usize].size), (BASE, 10));
    let se = fid(&o, "ShooterGame/Content/Maps/ScorchedEarth/SE.umap");
    assert_eq!(o.entries[se as usize].0, 375_354);
    assert_eq!(o.read(se, 3, 10).unwrap(), want(5, 3, 13));
    assert_eq!(o.depots(), [(BASE, 1), (375_354, 2)]);
}

#[test]
fn reads_across_chunk_and_file_edges_including_last_partial_chunk() {
    let (o, f) = origin(0, 8);
    let id = fid(&o, UMAP);
    assert_eq!(o.read(id, 0, 10).unwrap(), want(1, 0, 10));
    assert_eq!(o.read(id, 990, 20).unwrap(), want(1, 990, 1_010), "straddles chunk 0/1");
    assert_eq!(o.read(id, 500, 2_000).unwrap(), want(1, 500, 2_500), "three chunks, ends in partial");
    assert_eq!(o.read(id, 2_400, 1_000).unwrap(), want(1, 2_400, 2_500), "clamped at EOF");
    assert_eq!(o.read(id, 2_500, 10).unwrap(), Vec::<u8>::new(), "at EOF");
    let small = fid(&o, "ShooterGame/Content/Small.uasset");
    assert_eq!(o.read(small, 0, 300).unwrap(), want(2, 0, 300), "single partial chunk file");
    assert!(o.read(999, 0, 1).is_err());
    assert_eq!(f.gets.load(Ordering::SeqCst), 4, "3 umap chunks + 1 small chunk, each fetched once");
    let s = o.chunk_stats().unwrap();
    assert_eq!(s.chunk_gets, 4);
    assert_eq!(s.network_bytes, (501 + 501 + 251) + 151);
    assert_eq!(s.requested_bytes, 10 + 20 + 2_000 + 100 + 300);
}

#[test]
fn memo_hits_and_bounded_eviction() {
    let (o, f) = origin(0, 2);
    let id = fid(&o, UMAP);
    o.read(id, 0, 100).unwrap();
    o.read(id, 200, 100).unwrap();
    o.read(id, 900, 200).unwrap(); // chunk 0 hit + chunk 1 miss
    let s = o.chunk_stats().unwrap();
    assert_eq!((s.memo_misses, s.memo_hits, f.gets.load(Ordering::SeqCst)), (2, 2, 2));
    assert!(s.memo_hit_rate_pct() > 49.0);
    o.read(id, 1_500, 10).unwrap(); // chunk 1 becomes most recent
    o.read(id, 2_000, 10).unwrap(); // chunk 2 evicts least-recent (chunk 0)
    assert_eq!(o.memo.lock().unwrap().done.len(), 2);
    o.read(id, 0, 10).unwrap();
    assert_eq!(f.gets.load(Ordering::SeqCst), 4, "evicted chunk is fetched again");
}

#[test]
fn single_flight_downloads_a_contended_chunk_once() {
    let (o, f) = origin(80, 8);
    let id = fid(&o, UMAP);
    std::thread::scope(|s| {
        for i in 0..8u64 {
            let o = &o;
            s.spawn(move || assert_eq!(o.read(id, i * 100, 50).unwrap(), want(1, i * 100, i * 100 + 50)));
        }
    });
    assert_eq!(f.gets.load(Ordering::SeqCst), 1);
    let s = o.chunk_stats().unwrap();
    assert_eq!(s.memo_misses, 1);
    assert_eq!(s.memo_hits + s.single_flight_waits, 7);
    assert!(s.single_flight_waits >= 1, "80 ms GET: someone must have waited");
    assert!(s.fetch_p50_ms >= 70.0, "p50 {} ms", s.fetch_p50_ms);
}

#[test]
fn fetch_failure_is_an_error_not_a_hang_and_recovers() {
    let (o, f) = origin(0, 8);
    let id = fid(&o, UMAP);
    f.fail.store(true, Ordering::SeqCst);
    assert!(o.read(id, 0, 1_500).is_err());
    assert_eq!(o.chunk_stats().unwrap().chunk_get_failures, 2);
    f.fail.store(false, Ordering::SeqCst);
    assert_eq!(o.read(id, 0, 1_500).unwrap(), want(1, 0, 1_500));
}

#[test]
fn origin_client_streams_through_the_block_cache() {
    let (o, f) = origin(0, 8);
    let cache = std::env::temp_dir().join(format!("ark-stream-steam-origin-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&cache);
    let client = OriginClient::connect(OriginClientConfig {
        server_addr: "steam://depot/346111/77".into(),
        disk_cache_dir: Some(cache.clone()),
        max_ram_bytes: 1 << 20,
        enable_bg_prefetch: false,
        source: Some(Arc::new(o)),
        ..Default::default()
    })
    .unwrap();
    assert!(client.file_exists(UMAP));
    assert_eq!(client.file_size("shootergame/content/small.uasset"), 300);
    assert!(!client.file_exists("ShooterGame/Binaries/Win64/ShooterGame.exe"));
    let mut h = client.open_read(UMAP).unwrap();
    let mut buf = vec![0u8; 2_500];
    assert!(h.read(&mut buf));
    assert_eq!(buf, want(1, 0, 2_500));
    let m = client.metrics();
    let c = m.chunk.expect("source exposes chunk stats");
    assert_eq!((c.chunk_gets, f.gets.load(Ordering::SeqCst)), (3, 3));
    assert!(c.amplification() > 0.0);
    client.shutdown();
    drop(client);
    let _ = std::fs::remove_dir_all(&cache);
}

// --- load_depots: manifest files on disk, keys from a closure ---

fn varint(o: &mut Vec<u8>, mut v: u64) {
    loop {
        let b = (v & 0x7F) as u8;
        v >>= 7;
        if v == 0 {
            o.push(b);
            return;
        }
        o.push(b | 0x80);
    }
}

fn pb_bytes(o: &mut Vec<u8>, field: u64, b: &[u8]) {
    varint(o, (field << 3) | 2);
    varint(o, b.len() as u64);
    o.extend_from_slice(b);
}

fn pb_int(o: &mut Vec<u8>, field: u64, v: u64) {
    varint(o, field << 3);
    varint(o, v);
}

/// Minimal SteamPipe manifest bytes (payload + metadata + END), filenames in the clear.
fn manifest_bytes(depot: u32, gid: u64, files: &[ManifestFile]) -> Vec<u8> {
    let mut payload = Vec::new();
    for f in files {
        let mut fb = Vec::new();
        pb_bytes(&mut fb, 1, f.name.as_bytes());
        pb_int(&mut fb, 2, f.size);
        pb_int(&mut fb, 3, f.flags as u64);
        for c in &f.chunks {
            let mut cb = Vec::new();
            pb_bytes(&mut cb, 1, &c.id);
            varint(&mut cb, (2 << 3) | 5);
            cb.extend_from_slice(&c.checksum.to_le_bytes());
            pb_int(&mut cb, 3, c.offset);
            pb_int(&mut cb, 4, c.uncompressed_len as u64);
            pb_int(&mut cb, 5, c.compressed_len as u64);
            pb_bytes(&mut fb, 6, &cb);
        }
        pb_bytes(&mut payload, 1, &fb);
    }
    let mut meta = Vec::new();
    pb_int(&mut meta, 1, depot as u64);
    pb_int(&mut meta, 2, gid);
    pb_int(&mut meta, 4, 0);
    let mut out = Vec::new();
    for (magic, body) in [(0x71F6_17D0u32, &payload), (0x1F48_12BE, &meta)] {
        out.extend_from_slice(&magic.to_le_bytes());
        out.extend_from_slice(&(body.len() as u32).to_le_bytes());
        out.extend_from_slice(body);
    }
    out.extend_from_slice(&0x32C4_15ABu32.to_le_bytes());
    out
}

struct TempDir(PathBuf);
impl TempDir {
    fn new(tag: &str) -> Self {
        let p = std::env::temp_dir().join(format!("ark-steam-origin-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&p);
        std::fs::create_dir_all(&p).unwrap();
        Self(p)
    }
    fn write(&self, depot: u32, gid: u64, files: &[ManifestFile]) {
        std::fs::write(self.0.join(format!("{depot}_{gid}.manifest")), manifest_bytes(depot, gid, files)).unwrap();
    }
}
impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn keys_for(owned: &'static [u32]) -> impl Fn(u32) -> Result<DepotKey, String> {
    move |d| {
        if owned.contains(&d) {
            Ok(DepotKey::from_bytes([d as u8; 32]))
        } else {
            Err(format!("cached key for depot {d} not found"))
        }
    }
}

#[test]
fn load_depots_fails_closed_with_the_install_tiny_message() {
    let dir = TempDir::new("closed");
    let origin = SteamDepotOrigin { depot: BASE, gid: 77 };

    let e = load_depots(&dir.0, origin, &keys_for(&[BASE])).unwrap_err();
    assert!(e.starts_with(TINY_STEAM_KEY_MESSAGE) && e.contains("346111_77.manifest"), "{e}");

    dir.write(BASE, 77, &[mfile(UMAP, 1, 10, 4)]);
    let e = load_depots(&dir.0, origin, &keys_for(&[])).unwrap_err();
    assert!(e.starts_with(TINY_STEAM_KEY_MESSAGE) && e.contains("cached key"), "missing key: {e}");

    // File name says gid 78 but the manifest inside is gid 77.
    std::fs::copy(dir.0.join("346111_77.manifest"), dir.0.join("346111_78.manifest")).unwrap();
    let e = load_depots(&dir.0, SteamDepotOrigin { depot: BASE, gid: 78 }, &keys_for(&[BASE])).unwrap_err();
    assert!(e.starts_with(TINY_STEAM_KEY_MESSAGE) && e.contains("expected steam://depot/346111/78"), "{e}");
}

#[test]
fn load_depots_merges_keyed_dlc_and_skips_unkeyed_or_bad_dlc() {
    let dir = TempDir::new("dlc");
    dir.write(BASE, 77, &[mfile(UMAP, 1, 10, 4)]);
    dir.write(375_354, 5, &[mfile("ShooterGame/Content/Maps/SE.umap", 2, 10, 4)]);
    dir.write(473_851, 6, &[mfile("ShooterGame/Content/Maps/Ab.umap", 3, 10, 4)]); // no key
    std::fs::write(dir.0.join("375357_9.manifest"), b"not a manifest").unwrap();
    std::fs::write(dir.0.join("notes.txt"), b"x").unwrap();
    let (depots, keys) =
        load_depots(&dir.0, SteamDepotOrigin { depot: BASE, gid: 77 }, &keys_for(&[BASE, 375_354, 375_357])).unwrap();
    let got: Vec<(u32, u64, usize)> = depots.iter().map(|d| (d.depot, d.gid, d.files.len())).collect();
    assert_eq!(got, [(BASE, 77, 1), (375_354, 5, 1)]);
    let mut k: Vec<u32> = keys.keys().copied().collect();
    k.sort();
    assert_eq!(k, [BASE, 375_354]);
    assert_eq!(depots[0].files[0].chunks.len(), 3);
}

#[test]
fn tiny_root_is_three_levels_above_win64() {
    let exe = Path::new(r"C:\Games\ASE-Tiny\ShooterGame\Binaries\Win64");
    assert_eq!(tiny_root_from_exe_dir(exe).unwrap(), Path::new(r"C:\Games\ASE-Tiny"));
}

/// Live, read-only: `OPENARK_TINY_ROOT=<Tiny folder with OpenARK/steam/346111_<gid>.manifest>`.
/// Reads TheIsland.umap byte ranges from Valve's CDN with the local Steam key and checks them
/// against `OPENARK_ASE_ROOT/<path>` when set, else the whole file against the manifest SHA-1.
#[test]
#[ignore = "live Steam CDN; needs a Tiny folder with the ASE manifest and Steam's cached key"]
fn live_theisland_umap_matches_steam() {
    use sha1::{Digest, Sha1};
    let root = PathBuf::from(std::env::var("OPENARK_TINY_ROOT").expect("OPENARK_TINY_ROOT"));
    let gid = std::fs::read_dir(root.join(STEAM_MANIFEST_DIR))
        .unwrap()
        .flatten()
        .filter_map(|e| SteamDepotOrigin::from_manifest_file_name(&e.file_name().to_string_lossy()))
        .find(|o| o.depot == BASE)
        .expect("346111_<gid>.manifest")
        .gid;
    let t0 = Instant::now();
    let o = SteamOrigin::open(&root, SteamDepotOrigin { depot: BASE, gid }).unwrap();
    eprintln!("open: {} files in {:?}", o.catalog.len(), t0.elapsed());
    let id = fid(&o, "ShooterGame/Content/Maps/TheIslandSubMaps/TheIsland.umap");
    let (_, file) = &o.entries[id as usize];
    let size = file.size;
    let edge = file.chunks.get(1).map_or(size / 2, |c| c.offset);
    let ranges = [(0, 65_536), (edge.saturating_sub(1_000), 2_000), (size.saturating_sub(777), 777)];
    let local = std::env::var("OPENARK_ASE_ROOT").ok().map(|r| PathBuf::from(r).join(&o.catalog[id as usize].rel_path));
    for (off, len) in ranges {
        let t = Instant::now();
        let got = o.read(id, off, len).unwrap();
        eprintln!("range {off}+{len}: {:?}", t.elapsed());
        if let Some(p) = &local {
            use std::io::{Read, Seek, SeekFrom};
            let mut f = std::fs::File::open(p).unwrap();
            f.seek(SeekFrom::Start(off)).unwrap();
            let mut want = vec![0u8; got.len()];
            f.read_exact(&mut want).unwrap();
            assert_eq!(got, want, "range {off}+{len}");
        }
    }
    if local.is_none() {
        let all = o.read(id, 0, size).unwrap();
        assert_eq!(Sha1::digest(&all).as_slice(), file.sha_content.as_slice(), "whole-file SHA-1");
    }
    eprintln!("{:?}", o.chunk_stats().unwrap());
}
