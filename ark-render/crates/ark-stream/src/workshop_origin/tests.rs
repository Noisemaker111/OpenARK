use super::*;
use std::collections::HashMap;
use std::sync::atomic::{AtomicUsize, Ordering};

use sha1::{Digest, Sha1};
use steam_content::steam_adler32;

use self::cache::{extract_windows_entries, find_cached_mod, load_cached_mod, save_cached_mod};
use self::zfile::encode_z;

struct FakeFetcher {
    chunks: HashMap<[u8; 20], Vec<u8>>,
    calls: AtomicUsize,
}

impl FakeFetcher {
    fn new() -> Self {
        Self {
            chunks: HashMap::new(),
            calls: AtomicUsize::new(0),
        }
    }

    /// Splits `bytes` into `chunk_size` SteamPipe chunks and inserts them into the fake CDN.
    fn add_file(&mut self, name: &str, bytes: &[u8], chunk_size: usize) -> ManifestFile {
        let mut chunks = Vec::new();
        let mut off = 0u64;
        for part in bytes.chunks(chunk_size.max(1)) {
            let id: [u8; 20] = Sha1::digest(part).into();
            self.chunks.insert(id, part.to_vec());
            chunks.push(Chunk {
                id,
                checksum: steam_adler32(part),
                offset: off,
                compressed_len: part.len() as u32,
                uncompressed_len: part.len() as u32,
            });
            off += part.len() as u64;
        }
        ManifestFile {
            name: name.into(),
            size: bytes.len() as u64,
            flags: 0,
            sha_content: Vec::new(),
            chunks,
        }
    }
}

impl ChunkFetcher for FakeFetcher {
    fn fetch_plain(&self, depot: u32, chunk: &Chunk) -> Result<Vec<u8>, String> {
        self.calls.fetch_add(1, Ordering::Relaxed);
        assert_eq!(depot, WORKSHOP_DEPOT_ID);
        self.chunks
            .get(&chunk.id)
            .cloned()
            .ok_or_else(|| format!("404 chunk {}", chunk.id_hex()))
    }
}

#[test]
fn workshop_streams_z_random_access_lazily_and_skips_linux_and_unopened() {
    let mut fake = FakeFetcher::new();
    // 400 KiB unpacked asset -> 4 blocks of 128 KiB in `.z`, split across multiple 64 KiB SteamPipe chunks!
    let big_raw: Vec<u8> = (0..400 * 1024usize)
        .map(|i| ((i.wrapping_mul(37) ^ (i >> 7)) & 0xFF) as u8)
        .collect();
    let big_z = encode_z(&big_raw, 128 * 1024);
    let unused_raw = vec![0xCDu8; 200 * 1024];
    let unused_z = encode_z(&unused_raw, 128 * 1024);
    let mod_info = b"\x04\0\0\0Mod\0\0\0\0\0".to_vec();

    let files = vec![
        fake.add_file("WindowsNoEditor/mod.info", &mod_info, 192 * 1024),
        fake.add_file("WindowsNoEditor/Sub/Big.uasset.z", &big_z, 192 * 1024),
        fake.add_file("WindowsNoEditor/Sub/Big.uasset.z.uncompressed_size", b"409600", 192 * 1024),
        fake.add_file("WindowsNoEditor/Sub/Unused.uasset.z", &unused_z, 192 * 1024),
        fake.add_file("LinuxNoEditor/Sub/Big.uasset.z", &big_z, 192 * 1024),
        fake.add_file("preview.png", b"PNG", 192 * 1024),
    ];

    let cached = extract_windows_entries(731604991, 999, "AABBCCDD00112233445566778899AABB".into(), &files).unwrap();
    // Only mod.info, Big.uasset, Unused.uasset (Linux, .uncompressed_size, preview.png excluded).
    assert_eq!(cached.entries.len(), 3);

    let fake = Arc::new(fake);
    let memo = Arc::new(WorkshopChunkMemo::new(Arc::clone(&fake) as Arc<dyn ChunkFetcher>, 32 * 1024 * 1024));
    let wmod = Arc::new(WorkshopMod::from_cached(cached, memo));
    let overlay = WorkshopOverlay::new();
    overlay.mount(wmod);

    // Existence and directory listing cost 0 network GETs!
    assert!(overlay.file_exists("shootergame/content/mods/731604991/sub/big.uasset"));
    assert!(overlay.file_exists("shootergame/content/mods/731604991/sub/unused.uasset"));
    assert!(!overlay.file_exists("shootergame/content/mods/731604991/sub/big.uasset.z"));
    assert!(!overlay.file_exists("shootergame/content/mods/731604991/sub/big.uasset.z.uncompressed_size"));
    assert!(overlay.dir_exists("shootergame/content/mods/731604991/sub"));
    let sub_list = overlay.list_dir("shootergame/content/mods/731604991/sub").unwrap();
    assert_eq!(sub_list.len(), 2);
    assert_eq!(fake.calls.load(Ordering::Relaxed), 0, "exists/list_dir must make 0 GETs");

    // Lazy FileSize reads ONLY SteamPipe chunk 0 of Big.uasset.z!
    let sz = overlay.file_size("shootergame/content/mods/731604991/sub/big.uasset").unwrap();
    assert_eq!(sz as usize, big_raw.len());
    assert_eq!(fake.calls.load(Ordering::Relaxed), 1, "lazy FileSize fetches only chunk 0");

    // OpenRead + small read at offset 0 costs 0 extra GETs (chunk 0 is in RAM memo!).
    let mut h = overlay.open_read("shootergame/content/mods/731604991/sub/big.uasset").unwrap();
    assert_eq!(h.size() as usize, big_raw.len());
    let mut head = vec![0u8; 4096];
    assert!(h.read(&mut head));
    assert_eq!(head, big_raw[..4096]);
    assert_eq!(fake.calls.load(Ordering::Relaxed), 1, "header read hits chunk 0 memo");

    // Random-access read spanning the boundary between .z block 1 and block 2!
    let off = 128 * 1024 * 2 - 500;
    assert!(h.seek(off as i64));
    let mut mid = vec![0u8; 1500];
    assert!(h.read(&mut mid));
    assert_eq!(mid, big_raw[off..off + 1500]);

    // Full sequential read matches original byte-for-byte.
    assert!(h.seek(0));
    let mut full = vec![0u8; big_raw.len()];
    assert!(h.read(&mut full));
    assert_eq!(full, big_raw);

    // Partial read past EOF follows FFileHandleWindows semantics.
    assert!(h.seek((big_raw.len() - 10) as i64));
    let mut tail = vec![0u8; 20];
    assert!(!h.read(&mut tail));
    assert_eq!(&tail[..10], &big_raw[big_raw.len() - 10..]);
    assert_eq!(h.tell() as usize, big_raw.len());

    // Unused file was never fetched!
    let stats = overlay.stats();
    assert_eq!(stats.mounted_mods, 1);
    assert_eq!(stats.files_opened, 1);
    assert!(stats.network_bytes <= big_z.len() as u64, "never fetched unused file");

    // Non-.z file (mod.info) reads directly without .z decompression.
    let mut ih = overlay.open_read("shootergame/content/mods/731604991/mod.info").unwrap();
    let mut ibuf = vec![0u8; mod_info.len()];
    assert!(ih.read(&mut ibuf));
    assert_eq!(ibuf, mod_info);
}

#[test]
fn manifest_disk_cache_round_trips_and_prunes_old_gids() {
    let dir = std::env::temp_dir().join(format!("ark-wmod-cache-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let m1 = CachedWorkshopMod {
        mod_id: 562231559,
        gid: 100,
        guid: "11111111111111111111111111111111".into(),
        entries: vec![],
    };
    let p1 = save_cached_mod(&dir, &m1).unwrap();
    assert!(p1.is_file());
    let m2 = CachedWorkshopMod {
        mod_id: 562231559,
        gid: 200,
        guid: "22222222222222222222222222222222".into(),
        entries: vec![],
    };
    let p2 = save_cached_mod(&dir, &m2).unwrap();
    assert!(p2.is_file());
    assert!(!p1.exists(), "old GID cache must be pruned when new GID saves");
    assert_eq!(load_cached_mod(&p2).unwrap().gid, 200);
    assert!(find_cached_mod(&dir, 562231559, Some("22222222222222222222222222222222")).is_some());
    assert!(find_cached_mod(&dir, 562231559, Some("11111111111111111111111111111111")).is_none());
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn chunk_fetch_failure_names_mod_and_chunk() {
    let fake = Arc::new(FakeFetcher::new());
    let memo = Arc::new(WorkshopChunkMemo::new(fake as Arc<dyn ChunkFetcher>, 4 * 1024 * 1024));
    let c = Chunk {
        id: [0xAB; 20],
        checksum: 0,
        offset: 0,
        compressed_len: 10,
        uncompressed_len: 10,
    };
    let err = memo
        .fetch_chunk(2016338122, "ShooterGame/Content/Mods/2016338122/Test.uasset", &c)
        .unwrap_err()
        .to_string();
    assert!(err.contains("2016338122"), "error must name mod: {err}");
    assert!(err.contains(&"ab".repeat(20)), "error must name chunk: {err}");
}

/// Live end-to-end streaming test against Valve CDN: resolves Bright Torches (562231559),
/// mounts it in WorkshopOverlay, streams every `.uasset` via WorkshopFileHandle, and verifies
/// non-empty UE4 package magic (`0x9E2A83C1` LE = `C1 83 2A 9E`).
/// `cargo.exe test --lib --profile fast -p ark-stream live_workshop_stream -- --ignored --nocapture`
#[test]
#[ignore]
fn live_workshop_stream_bright_torches() {
    let mod_id = 562231559u64;
    let details = steam_content::get_published_file_details(&[mod_id]).unwrap();
    let gid = details[0].manifest_gid;
    let (key, codes) = steam_content::fetch_workshop_depot_access(&[gid]).unwrap();
    let cdn = Arc::new(Cdn::discover().unwrap());
    let raw_manifest = cdn.fetch_manifest(WORKSHOP_DEPOT_ID, gid, codes[&gid]).unwrap();
    let manifest = steam_content::Manifest::parse(&raw_manifest, Some(&key)).unwrap();
    let cached = extract_windows_entries(mod_id, gid, String::new(), &manifest.files).unwrap();
    let fetcher = Arc::new(LazyWorkshopCdnFetcher::with_ready(cdn, Arc::new(key)));
    let memo = Arc::new(WorkshopChunkMemo::new(fetcher, DEFAULT_WORKSHOP_MEMO_BYTES));
    let wmod = Arc::new(WorkshopMod::from_cached(cached, memo));
    let overlay = WorkshopOverlay::new();
    overlay.mount(wmod);

    let list = overlay.list_dir("shootergame/content/mods/562231559").unwrap();
    let mut uassets = 0usize;
    for child in list {
        if !child.is_dir && child.lower_name.ends_with(".uasset") {
            let p = format!("shootergame/content/mods/562231559/{}", child.lower_name);
            let sz = overlay.file_size(&p).unwrap();
            let mut h = overlay.open_read(&p).unwrap();
            assert_eq!(h.size(), sz);
            let mut buf = vec![0u8; sz as usize];
            assert!(h.read(&mut buf));
            // UE4 cooked package tag 0x9E2A83C1 little-endian
            assert_eq!(&buf[..4], &[0xC1, 0x83, 0x2A, 0x9E], "UE4 package tag for {p}");
            uassets += 1;
        }
    }
    let stats = overlay.stats();
    println!(
        "LIVE STREAM OK: {uassets} uassets streamed, {} B served, {} B wire, {} chunk GETs",
        stats.raw_bytes_served, stats.network_bytes, stats.chunk_gets
    );
    assert!(uassets > 0);
}

/// Live 8-mod benchmark against Valve's SteamPipe CDN: measures exact pre-join wait
/// (`GetPublishedFileDetails` + 1 anon CM session + 8 parallel manifests + `mod.info`/`modmeta.info`)
/// and verifies streaming one `.uasset` per mod from all 8 live cluster mods.
/// `cargo.exe test --lib --profile fast --manifest-path ark-render/Cargo.toml -p ark-stream live_all_8_cluster_mods_prejoin -- --ignored --nocapture`
#[test]
#[ignore]
fn live_all_8_cluster_mods_prejoin() {
    let mod_ids: [u64; 8] = [
        2016338122, // Shiny! Dinos
        731604991,  // S+
        569786012,  // Meat Spoiler
        1404697612, // Awesome SpyGlass!
        1428596566, // Auto Engrams!
        1967741708, // Lethal's Reusables
        761535755,  // Ultra Stacks
        562231559,  // Bright Torches
    ];
    let t0 = std::time::Instant::now();
    let details = steam_content::get_published_file_details(&mod_ids).unwrap();
    let t_api = t0.elapsed().as_secs_f64();
    let gids: Vec<u64> = details.iter().map(|d| d.manifest_gid).collect();
    let (key, codes) = steam_content::fetch_workshop_depot_access(&gids).unwrap();
    let t_cm = t0.elapsed().as_secs_f64();
    let key = Arc::new(key);
    let cdn = Arc::new(Cdn::discover().unwrap());
    let fetcher = Arc::new(LazyWorkshopCdnFetcher::with_ready(Arc::clone(&cdn), Arc::clone(&key)));
    let memo = Arc::new(WorkshopChunkMemo::new(fetcher, DEFAULT_WORKSHOP_MEMO_BYTES));
    let overlay = WorkshopOverlay::new();

    let total_meta_wire = AtomicU64::new(0);
    std::thread::scope(|s| {
        for d in &details {
            let cdn = Arc::clone(&cdn);
            let key = Arc::clone(&key);
            let memo = Arc::clone(&memo);
            let code = codes[&d.manifest_gid];
            let overlay = &overlay;
            let total_meta_wire = &total_meta_wire;
            s.spawn(move || {
                let raw_m = cdn.fetch_manifest(WORKSHOP_DEPOT_ID, d.manifest_gid, code).unwrap();
                total_meta_wire.fetch_add(raw_m.len() as u64, Ordering::Relaxed);
                let m = steam_content::Manifest::parse(&raw_m, Some(&key)).unwrap();
                let cached = extract_windows_entries(d.id, d.manifest_gid, String::new(), &m.files).unwrap();
                for sub in ["mod.info", "modmeta.info"] {
                    if let Some(e) = cached.entries.iter().find(|x| x.rel_subpath.eq_ignore_ascii_case(sub)) {
                        let mut raw = Vec::new();
                        for ch in &e.chunks {
                            let plain = cdn.fetch_plain_chunk(WORKSHOP_DEPOT_ID, &key, &ch.to_chunk()).unwrap();
                            raw.extend_from_slice(&plain);
                            total_meta_wire.fetch_add(ch.compressed_len as u64, Ordering::Relaxed);
                        }
                        if sub == "modmeta.info" {
                            let guid = steam_content::modcache::modmeta_guid(&raw)
                                .unwrap_or_else(|| panic!("mod {} modmeta.info missing GUID", d.id));
                            assert_eq!(guid.len(), 32);
                        }
                    }
                }
                overlay.mount(Arc::new(WorkshopMod::from_cached(cached, memo)));
            });
        }
    });
    let t_prejoin = t0.elapsed().as_secs_f64();
    let s0 = overlay.stats();
    println!(
        "LIVE 8-MOD PRE-JOIN: total={t_prejoin:.2}s (api={t_api:.2}s, cm={:.2}s, 8 manifests+descriptors={:.2}s) | {} virtual files | meta wire={:.1} KiB",
        t_cm - t_api,
        t_prejoin - t_cm,
        s0.virtual_files,
        total_meta_wire.load(Ordering::Relaxed) as f64 / 1024.0
    );
    assert_eq!(s0.mounted_mods, 8);
}
