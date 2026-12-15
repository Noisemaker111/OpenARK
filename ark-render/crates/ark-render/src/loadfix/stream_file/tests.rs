//! Existing stream_file behavior tests (vtable parity, fallback, visibility, gating),
//! moved verbatim by the module split. WinHTTP transport tests live in transport;
//! the loopback before/after benchmark lives in bench.

use super::handle::{FStreamFileHandle, IFileHandleVtable, fnv1a_path_hash};
use super::*;

use ark_stream::origin::ORIGIN_BLOCK_SIZE;
use crate::vis_oracle::VisibilitySnapshot;

    use ark_stream::origin::{
        OriginIndex, OriginServerHandle,
    };
    use ark_stream::server::NetProfile;
    use crate::vis_oracle::math::PlaneGroup;
    use sha2::{Digest, Sha256};

    /// Serializes tests that construct `FStreamFileHandle` and assert exact `LIVE_STREAM_HANDLES`
    /// transitions so parallel `cargo test` runs never race on the process-wide handle counter.
    static HANDLE_TEST_LOCK: Mutex<()> = Mutex::new(());

    unsafe fn vtable_of(raw: *mut c_void) -> &'static IFileHandleVtable {
        let h = raw.cast::<FStreamFileHandle>();
        unsafe { &*(*h).vtable }
    }

    #[test]
    fn stream_file_handle_vtable_matches_ue4_ifilehandle_abi_and_sha256_parity() {
        let _handle_guard = HANDLE_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let base = std::env::temp_dir().join(format!("ark-render-stream-vtable-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let root = base.join("ARK");
        let cache_dir = base.join("L2Cache");
        let content_dir = root.join("ShooterGame/SeekFreeContent/Maps/TheIslandSubMaps");
        std::fs::create_dir_all(&content_dir).unwrap();

        let payload: Vec<u8> = (0usize..(512 * 1024 + 173))
            .map(|i| ((i.wrapping_mul(31) ^ (i >> 5)) & 0xff) as u8)
            .collect();
        let want_sha: [u8; 32] = Sha256::digest(&payload).into();
        std::fs::write(content_dir.join("A1_Near_WIP.umap"), &payload).unwrap();

        let idx = Arc::new(OriginIndex::scan(&root, true).unwrap());
        let mut srv = OriginServerHandle::start(idx, "127.0.0.1:0", NetProfile::LAN, 4 * 1024 * 1024).unwrap();

        let cap_bytes = 200 * 1024;
        let cli = OriginClient::connect(OriginClientConfig {
            server_addr: srv.addr.to_string(),
            base_dir: Some(format!(r"{}\ShooterGame\Binaries\Win64", root.display())),
            disk_cache_dir: Some(cache_dir.clone()),
            max_ram_bytes: 4 * 1024 * 1024,
            max_disk_bytes: cap_bytes,
            read_ahead_blocks: 2,
            enable_bg_prefetch: false,
            ..Default::default()
        })
        .unwrap();

        let rel = "../../../ShooterGame/SeekFreeContent/Maps/TheIslandSubMaps/A1_Near_WIP.umap";
        let fh = cli.open_read(rel).unwrap();
        let before_live = live_handle_count();
        let raw = FStreamFileHandle::into_raw(fh);
        assert_eq!(live_handle_count(), before_live + 1);

        let h = raw.cast::<FStreamFileHandle>();
        let vt = unsafe { vtable_of(raw) };

        // Exact 7-slot MSVC x64 IFileHandle ABI verification
        assert_eq!(unsafe { (vt.size)(h) }, payload.len() as i64);
        assert_eq!(unsafe { (vt.tell)(h) }, 0);
        // Write always returns false
        let dummy = [1u8, 2, 3];
        assert!(!unsafe { (vt.write)(h, dummy.as_ptr(), 3) });
        // 0-byte read returns true even with null dst
        assert!(unsafe { (vt.read)(h, std::ptr::null_mut(), 0) });
        // Negative or null non-zero read fails
        let mut tmp = [0u8; 16];
        assert!(!unsafe { (vt.read)(h, tmp.as_mut_ptr(), -1) });
        assert!(!unsafe { (vt.read)(h, std::ptr::null_mut(), 8) });

        // Read entire 512+ KiB file in UE4 1 KiB InternalPrecache slices & verify SHA-256
        let mut full = Vec::with_capacity(payload.len());
        let mut chunk = [0u8; 1024];
        while (unsafe { (vt.tell)(h) } as usize) < payload.len() {
            let rem = payload.len() - unsafe { (vt.tell)(h) } as usize;
            let n = rem.min(chunk.len());
            assert!(unsafe { (vt.read)(h, chunk.as_mut_ptr(), n as i64) });
            full.extend_from_slice(&chunk[..n]);
        }
        assert_eq!(Sha256::digest(&full).as_slice(), &want_sha);
        // EOF returns false
        assert!(!unsafe { (vt.read)(h, chunk.as_mut_ptr(), 1) });

        // Seek & SeekFromEnd edge cases + partial read near EOF
        assert!(!unsafe { (vt.seek)(h, -1) });
        assert!(!unsafe { (vt.seek_from_end)(h, 1) });
        assert!(!unsafe { (vt.seek_from_end)(h, -(payload.len() as i64) - 1) });
        assert!(unsafe { (vt.seek_from_end)(h, -12) });
        assert_eq!(unsafe { (vt.tell)(h) }, (payload.len() - 12) as i64);
        let mut tail = [0xEEu8; 20];
        assert!(!unsafe { (vt.read)(h, tail.as_mut_ptr(), 20) });
        assert_eq!(&tail[..12], &payload[payload.len() - 12..]);
        assert_eq!(&tail[12..], &[0xEEu8; 8]);
        assert_eq!(unsafe { (vt.tell)(h) }, payload.len() as i64);

        // Scalar deleting destructor (flags = 1) frees handle and decrements count
        let ret = unsafe { (vt.scalar_deleting_dtor)(h, 1) };
        assert_eq!(ret, raw);
        assert_eq!(live_handle_count(), before_live);

        // Verify hard disk LRU cap on real filesystem
        let on_fs = cli.measure_disk_bytes_on_fs();
        assert!(on_fs <= cap_bytes as u64, "L2 disk cap exceeded: {on_fs} > {cap_bytes}");

        cli.shutdown();
        srv.stop();
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn graceful_fallback_when_stream_url_unset() {
        assert_eq!(resolve_stream_url_from(None, None), None);
        assert_eq!(resolve_stream_url_from(Some("".into()), Some("  ".into())), None);
        assert_eq!(resolve_stream_url_from(Some("off".into()), None), None);
        assert_eq!(
            resolve_stream_url_from(Some("127.0.0.1:17780".into()), None).as_deref(),
            Some("127.0.0.1:17780")
        );
        assert_eq!(
            resolve_stream_url_from(None, Some("127.0.0.1:17780".into())).as_deref(),
            Some("127.0.0.1:17780")
        );
        assert!(!is_active());
        assert!(!file_exists(r"c:\ark\shootergame\content\missing.uasset"));
        assert_eq!(file_size(r"c:\ark\shootergame\content\missing.uasset"), None);
        assert!(open_read(r"c:\ark\shootergame\content\missing.uasset").is_null());
    }

    #[test]
    fn visibility_oracle_prioritizes_visible_sublevels_over_unseen_behind_camera() {
        // Camera at (0,0,0) looking along +X (outward-normal frustum planes: dot(n, p) - w > 0 = outside)
        let mut snap = VisibilitySnapshot::EMPTY;
        snap.valid = true;
        snap.view_origin = [0.0, 0.0, 0.0];
        snap.num_view_groups = 1;
        // Plane 0: near plane at x >= 10 (outward normal -X, w = -10)
        // Plane 1: far plane at x <= 500_000 (outward normal +X, w = 500_000)
        // Plane 2/3: |y| <= x (left/right 90 deg FOV)
        snap.view_groups[0] = PlaneGroup::from_permuted(
            [-1.0, 1.0, -0.7071, -0.7071],
            [0.0, 0.0, 0.7071, -0.7071],
            [0.0, 0.0, 0.0, 0.0],
            [-10.0, 500_000.0, 0.0, 0.0],
        );

        // Two equidistant sublevels: one in front (+X = +200k), one behind (-X = -200k = [!CanSee])
        let (vis_front, score_front) = score_sublevel_for_prefetch(&snap, (200_000, 0), (0.0, 0.0));
        let (vis_back, score_back) = score_sublevel_for_prefetch(&snap, (-200_000, 0), (0.0, 0.0));
        assert!(vis_front, "sublevel ahead of camera must be visible");
        assert!(!vis_back, "sublevel behind camera must be [!CanSee]");
        assert!(
            score_front < score_back,
            "visible sublevel ({score_front}) must strictly outrank behind-camera [!CanSee] sublevel ({score_back})"
        );
    }

    #[test]
    fn all_13_maps_and_workshop_mods_stream_via_ifilehandle_vtable_and_spatial_prefetch() {
        let _handle_guard = HANDLE_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let base = std::env::temp_dir().join(format!("ark-render-stream-all13-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let root = base.join("ARK");

        let maps: &[(&str, &str, &str)] = &[
            ("TheIsland", "ShooterGame/SeekFreeContent/Maps/TheIslandSubMaps/TheIsland.umap", "ShooterGame/SeekFreeContent/Maps/TheIslandSubMaps/A1_Near_WIP.umap"),
            ("TheCenter", "ShooterGame/Content/Mods/TheCenter/TheCenter.umap", "ShooterGame/Content/Mods/TheCenter/TheCenter_A2_Near.umap"),
            ("ScorchedEarth_P", "ShooterGame/Content/Maps/ScorchedEarth/ScorchedEarth_P.umap", "ShooterGame/Content/Maps/ScorchedEarth/SE_A1_Near.umap"),
            ("Ragnarok", "ShooterGame/SeekFreeContent/Mods/Ragnarok/Ragnarok.umap", "ShooterGame/SeekFreeContent/Mods/Ragnarok/Ragnarok_G5_UW_Near_1.umap"),
            ("Aberration_P", "ShooterGame/SeekFreeContent/Maps/Aberration/Aberration_P.umap", "ShooterGame/SeekFreeContent/Maps/Aberration/AB_A1_Near.umap"),
            ("Extinction", "ShooterGame/SeekFreeContent/Maps/Extinction/Extinction.umap", "ShooterGame/SeekFreeContent/Maps/Extinction/A2_Near.umap"),
            ("Valguero_P", "ShooterGame/Content/Mods/Valguero/Valguero_P.umap", "ShooterGame/Content/Mods/Valguero/Valguero_B2_Near.umap"),
            ("Genesis", "ShooterGame/SeekFreeContent/Maps/Genesis/Genesis.umap", "ShooterGame/SeekFreeContent/Maps/Genesis/A1_Near_Lunar.umap"),
            ("CrystalIsles", "ShooterGame/Content/Mods/CrystalIsles/CrystalIsles.umap", "ShooterGame/Content/Mods/CrystalIsles/CI_A3_Near.umap"),
            ("Gen2", "ShooterGame/SeekFreeContent/Maps/Genesis2/Gen2.umap", "ShooterGame/SeekFreeContent/Maps/Genesis2/A10_Near_Eden_2.umap"),
            ("LostIsland", "ShooterGame/Content/Mods/LostIsland/LostIsland.umap", "ShooterGame/Content/Mods/LostIsland/LI_B1_Near.umap"),
            ("Fjordur", "ShooterGame/SeekFreeContent/Mods/FjordurOfficial/Fjordur.umap", "ShooterGame/SeekFreeContent/Mods/FjordurOfficial/FJ_A2_Near.umap"),
            ("Aquatica", "ShooterGame/SeekFreeContent/Maps/Abyss/Aquatica.umap", "ShooterGame/SeekFreeContent/Maps/Abyss/AQ_A5_Near.umap"),
        ];

        for (i, &(_, main_p, sub_p)) in maps.iter().enumerate() {
            for p in [main_p, sub_p] {
                let full = root.join(p);
                std::fs::create_dir_all(full.parent().unwrap()).unwrap();
                let data: Vec<u8> = (0usize..4096).map(|k| ((k + i * 17) & 0xff) as u8).collect();
                std::fs::write(&full, &data).unwrap();
            }
            // Dead DX10 .sm4 companion that must be excluded from virtual catalog
            std::fs::write(root.join(format!("{main_p}.sm4")), b"SM4_DEAD").unwrap();
        }
        // Workshop mod descriptor + asset
        let mod_asset = "ShooterGame/Content/Mods/1404697612/PrimalGameData_BP.uasset";
        let mod_desc = "ShooterGame/Content/Mods/1404697612.mod";
        std::fs::create_dir_all(root.join("ShooterGame/Content/Mods/1404697612")).unwrap();
        std::fs::write(root.join(mod_desc), b"WORKSHOP_MOD_DESC").unwrap();
        std::fs::write(root.join(mod_asset), vec![0x7Au8; 2048]).unwrap();

        let idx = Arc::new(OriginIndex::scan(&root, true).unwrap());
        let mut srv = OriginServerHandle::start(idx, "127.0.0.1:0", NetProfile::LAN, 4 * 1024 * 1024).unwrap();
        let cli = OriginClient::connect(OriginClientConfig {
            server_addr: srv.addr.to_string(),
            base_dir: Some(format!(r"{}\ShooterGame\Binaries\Win64", root.display())),
            disk_cache_dir: None,
            max_ram_bytes: 8 * 1024 * 1024,
            max_disk_bytes: 0,
            read_ahead_blocks: 0,
            enable_bg_prefetch: false,
            ..Default::default()
        })
        .unwrap();

        // Stream every one of the 13 maps through FStreamFileHandle's 7-slot MSVC x64 vtable
        for (i, &(pkg, main_p, sub_p)) in maps.iter().enumerate() {
            let rel_mixed = format!("../../../{}", main_p.to_ascii_uppercase());
            assert!(cli.file_exists(&rel_mixed), "{pkg} case-insensitive exists failed");
            assert!(!cli.file_exists(&format!("../../../{main_p}.sm4")), "{pkg} .sm4 must be excluded");

            let fh = cli.open_read(&rel_mixed).unwrap();
            let raw = FStreamFileHandle::into_raw(fh);
            let h = raw.cast::<FStreamFileHandle>();
            let vt = unsafe { vtable_of(raw) };
            assert_eq!(unsafe { (vt.size)(h) }, 4096);
            let mut buf = vec![0u8; 4096];
            assert!(unsafe { (vt.read)(h, buf.as_mut_ptr(), 4096) });
            let want: Vec<u8> = (0usize..4096).map(|k| ((k + i * 17) & 0xff) as u8).collect();
            assert_eq!(buf, want, "payload parity mismatch on {pkg}");
            let _ = unsafe { (vt.scalar_deleting_dtor)(h, 1) };

            // Canonical map_filter resolves sublevel candidates for every one of the 13 UE4 map names
            let canon = ark_stream::maps::canonical_map_key(pkg).unwrap();
            let cands = cli.sublevel_candidates(canon);
            assert_eq!(cands.len(), 1, "expected 1 spatial sublevel for {pkg} ({sub_p})");
        }

        // Workshop mod descriptor (.mod) + mod asset open & read cleanly via vtable
        for &(p, expected_len) in &[(mod_desc, 17i64), (mod_asset, 2048i64)] {
            let fh = cli.open_read(&format!("../../../{p}")).unwrap();
            let raw = FStreamFileHandle::into_raw(fh);
            let h = raw.cast::<FStreamFileHandle>();
            let vt = unsafe { vtable_of(raw) };
            assert_eq!(unsafe { (vt.size)(h) }, expected_len);
            let _ = unsafe { (vt.scalar_deleting_dtor)(h, 1) };
        }

        cli.shutdown();
        srv.stop();
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn stream_file_opt_registry_gating_and_layer2_traps_work_without_false_positives() {
        use crate::invariants::{InvariantCode, UniversalConservationProbes, evaluate_invariants};
        use crate::opt_registry::{self, OptOverrideConfig, OPT_REGISTRY, ids};

        // 1. Per-domain opt_registry gating for loadfix.stream_file (BootOnly leaf under loadfix).
        assert!(opt_enabled(), "loadfix.stream_file must default to enabled");
        let idx_of = |id: &str| OPT_REGISTRY.iter().position(|d| d.id == id).unwrap();
        let disable_leaf = OptOverrideConfig::from_env_fn(|k| {
            (k == "ARK_OPT_DISABLE").then(|| ids::LOADFIX_STREAM_FILE.to_string())
        });
        let s_leaf = opt_registry::evaluate_opt_states(&OPT_REGISTRY, &disable_leaf);
        assert!(s_leaf[idx_of(ids::LOADFIX)], "disabling leaf must keep parent loadfix on");
        assert!(!s_leaf[idx_of(ids::LOADFIX_STREAM_FILE)]);

        let disable_parent = OptOverrideConfig::from_env_fn(|k| {
            (k == "ARK_OPT_DISABLE").then(|| ids::LOADFIX.to_string())
        });
        let s_parent = opt_registry::evaluate_opt_states(&OPT_REGISTRY, &disable_parent);
        assert!(!s_parent[idx_of(ids::LOADFIX)] && !s_parent[idx_of(ids::LOADFIX_STREAM_FILE)]);

        // 2. ASSET_FALLBACK_BOUND feed: EOF/partial/pre-world failures emit 0 traps; real in-world
        //    in-bounds failure trips ASSET_FALLBACK_BOUND.
        {
            let _inv_lock = crate::invariants::TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
            crate::invariants::on_activate();
            assert!(!record_stream_read_outcome(false, false, true, 500), "EOF/partial read is not a failure");
            assert!(!record_stream_read_outcome(true, true, true, 500), "successful read is not a failure");
            assert!(!record_stream_read_outcome(true, false, false, 0), "menu/load read must not trip");
            assert!(!record_stream_read_outcome(true, false, true, 50), "early frames (<100) must not trip");
            assert!(evaluate_invariants(&crate::invariants::snapshot()).is_empty());

            assert!(record_stream_read_outcome(true, false, true, 150));
            let codes: Vec<InvariantCode> = evaluate_invariants(&crate::invariants::snapshot())
                .into_iter()
                .map(|f| f.code)
                .collect();
            assert_eq!(codes, vec![InvariantCode::AssetFallbackBound]);
            crate::invariants::on_activate();
        }

        // 3. STREAM_THRASH_OSCILLATION tracker: L1/L2 hits & fast flight emit 0 traps; 3+ net
        //    refetches of the same chunk within 10 s while camera moves < 50 m trips the trap.
        let mut tt = StreamThrashTracker::default();
        let file_h = fnv1a_path_hash("shootergame/content/test.uasset");
        tt.on_camera_sample(1_000, [0.0, 0.0, 0.0]);
        // Repeated reads with unchanged net_misses (L1/L2 hits) -> 0 refetches.
        tt.record_chunk_fetch(1_500, file_h, 4, ORIGIN_BLOCK_SIZE as u32, 0);
        tt.record_chunk_fetch(2_000, file_h, 4, ORIGIN_BLOCK_SIZE as u32, 0);
        tt.record_chunk_fetch(2_500, file_h, 4, ORIGIN_BLOCK_SIZE as u32, 0);
        let mut probes = UniversalConservationProbes::EMPTY;
        probes.stream_thrash = tt.build_probe(true, 2_500);
        assert_eq!(probes.stream_thrash.max_chunk_refetches, 0);
        assert!(evaluate_invariants(&probes).is_empty());

        // 3 confirmed network refetches of block 4 within 4 s while camera moves only 10 m (1000 UU) -> TRIPS!
        tt.on_camera_sample(4_000, [1000.0, 0.0, 0.0]);
        tt.record_chunk_fetch(3_000, file_h, 4, ORIGIN_BLOCK_SIZE as u32, 1);
        tt.record_chunk_fetch(4_500, file_h, 4, ORIGIN_BLOCK_SIZE as u32, 2);
        tt.record_chunk_fetch(6_000, file_h, 4, ORIGIN_BLOCK_SIZE as u32, 3);
        probes.stream_thrash = tt.build_probe(true, 6_000);
        assert_eq!(probes.stream_thrash.max_chunk_refetches, 3);
        assert_eq!(probes.stream_thrash.hot_chunk_offset, 4 * ORIGIN_BLOCK_SIZE as u64);
        let codes: Vec<InvariantCode> = evaluate_invariants(&probes).into_iter().map(|f| f.code).collect();
        assert_eq!(codes, vec![InvariantCode::StreamThrashOscillation]);

        // Fast camera flight (> 50 m = > 5000 UU) in the same window excludes thrash -> 0 traps.
        tt.on_camera_sample(6_500, [10_000.0, 0.0, 0.0]);
        probes.stream_thrash = tt.build_probe(true, 6_500);
        assert!(probes.stream_thrash.camera_travel_m >= 50.0);
        assert!(evaluate_invariants(&probes).is_empty(), "fast flight must not false-positive");
    }

    /// In-memory origin for the hot-swap handoff test: one 6-block file.
    struct HandoffSource(Vec<u8>);

    impl ark_stream::origin::OriginSource for HandoffSource {
        fn files(&self) -> Vec<ark_stream::origin::OriginFileMeta> {
            vec![ark_stream::origin::OriginFileMeta {
                file_id: 0,
                rel_path: "ShooterGame/Content/Swap.uasset".into(),
                lower_path: "shootergame/content/swap.uasset".into(),
                size: self.0.len() as u64,
                mtime_ticks: 1,
                world_xy: None,
            }]
        }
        fn fingerprint(&self) -> u64 {
            0x5a9
        }
        fn read(&self, _file_id: u32, offset: u64, len: u64) -> std::io::Result<Vec<u8>> {
            Ok(self.0[offset as usize..(offset + len) as usize].to_vec())
        }
    }

    /// Tiny Dec 13 2026 crash class: UE4 holds an `FStreamFileHandle` across a payload swap and
    /// reads a block nobody cached yet. Deactivation must hand the client off, never shut it down
    /// (old behavior: the read returned false and UE4 serialized an unfilled buffer).
    #[test]
    fn handle_held_by_ue4_across_hot_swap_still_reads_exact_bytes() {
        let _handle_guard = HANDLE_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let blk = ORIGIN_BLOCK_SIZE;
        let data: Vec<u8> = (0..6 * blk).map(|i| (i.wrapping_mul(7) ^ (i >> 11)) as u8).collect();
        let cache = std::env::temp_dir().join(format!("ark-render-stream-handoff-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&cache);
        let cli = OriginClient::connect(OriginClientConfig {
            disk_cache_dir: Some(cache.clone()),
            read_ahead_blocks: 0,
            enable_bg_prefetch: false,
            source: Some(Arc::new(HandoffSource(data.clone()))),
            ..Default::default()
        })
        .unwrap();
        let raw = FStreamFileHandle::into_raw(cli.open_read("ShooterGame/Content/Swap.uasset").unwrap());
        let h = raw.cast::<FStreamFileHandle>();
        let vt = unsafe { vtable_of(raw) };
        let mut buf = vec![0u8; blk];
        assert!(unsafe { (vt.read)(h, buf.as_mut_ptr(), blk as i64) });
        assert_eq!(buf, data[..blk]);

        let line = hand_off_client(&cli, live_handle_count());
        assert!(line.contains("L2 read-only"), "{line}");
        assert!(!cli.is_shut_down());

        // Uncached blocks 4..6 after the swap: exact bytes, as UE4's async loader expects.
        let mut tail = vec![0xAAu8; 2 * blk];
        assert!(unsafe { (vt.seek)(h, 4 * blk as i64) });
        assert!(unsafe { (vt.read)(h, tail.as_mut_ptr(), tail.len() as i64) });
        assert_eq!(tail, data[4 * blk..]);

        unsafe { (vt.scalar_deleting_dtor)(h, 1) };
        drop(cli);
        let _ = std::fs::remove_dir_all(&cache);
    }

    #[test]
    fn workshop_overlay_streams_through_vtable_materializes_once_and_remounts_zero_net() {
        use ark_stream::steam_origin::ChunkFetcher;
        use ark_stream::workshop_origin::cache::{
            CachedChunk, CachedWorkshopFile, CachedWorkshopMod, cache_dir, save_cached_mod,
        };
        use ark_stream::workshop_origin::{WorkshopChunkMemo, WorkshopMod};
        use std::collections::HashMap;
        use std::sync::atomic::AtomicUsize;

        struct MapFetcher {
            data: HashMap<[u8; 20], Vec<u8>>,
            calls: AtomicUsize,
        }
        impl ChunkFetcher for MapFetcher {
            fn fetch_plain(&self, _depot: u32, chunk: &steam_content::Chunk) -> Result<Vec<u8>, String> {
                self.calls.fetch_add(1, Ordering::Relaxed);
                self.data.get(&chunk.id).cloned().ok_or_else(|| "missing".into())
            }
        }

        let _handle_guard = HANDLE_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let base = std::env::temp_dir().join(format!("ark-render-ws-overlay-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let tiny_root = base.join("Tiny");
        let exe_dir = tiny_root.join("ShooterGame/Binaries/Win64");
        let mods_dir = tiny_root.join("ShooterGame/Content/Mods");
        std::fs::create_dir_all(&exe_dir).unwrap();
        std::fs::create_dir_all(mods_dir.join("731604991")).unwrap();

        // 140 KiB across 2 `.z` blocks (128 KiB + 12 KiB); repeating pattern keeps deflate fast in tests.
        let payload: Vec<u8> = (0usize..140 * 1024)
            .map(|i| ((i & 0x3F).wrapping_mul(17) ^ ((i >> 12) & 0xFF)) as u8)
            .collect();
        // Build an ARK .z container with 128 KiB blocks.
        let mut z_bytes = Vec::new();
        let b0 = steam_content::deflate_zlib(&payload[..128 * 1024]);
        let b1 = steam_content::deflate_zlib(&payload[128 * 1024..]);
        z_bytes.extend_from_slice(&0x9E2A_83C1u64.to_le_bytes());
        z_bytes.extend_from_slice(&(128 * 1024u64).to_le_bytes());
        z_bytes.extend_from_slice(&((b0.len() + b1.len()) as u64).to_le_bytes());
        z_bytes.extend_from_slice(&(payload.len() as u64).to_le_bytes());
        z_bytes.extend_from_slice(&(b0.len() as u64).to_le_bytes());
        z_bytes.extend_from_slice(&(128 * 1024u64).to_le_bytes());
        z_bytes.extend_from_slice(&(b1.len() as u64).to_le_bytes());
        z_bytes.extend_from_slice(&((payload.len() - 128 * 1024) as u64).to_le_bytes());
        z_bytes.extend_from_slice(&b0);
        z_bytes.extend_from_slice(&b1);

        let chunk_id = [0x42u8; 20];
        let mut chunks_map = HashMap::new();
        chunks_map.insert(chunk_id, z_bytes.clone());
        let fetcher = Arc::new(MapFetcher {
            data: chunks_map,
            calls: AtomicUsize::new(0),
        });

        let guid = "E3E2E41644CFFFCC8E42AA8B8D748948";
        let cached = CachedWorkshopMod {
            mod_id: 731604991,
            gid: 12345,
            guid: guid.into(),
            entries: vec![CachedWorkshopFile {
                rel_subpath: "Structures/Door.uasset".into(),
                is_z: true,
                manifest_size: z_bytes.len() as u64,
                chunks: vec![CachedChunk {
                    id: chunk_id,
                    checksum: steam_content::steam_adler32(&z_bytes),
                    offset: 0,
                    compressed_len: z_bytes.len() as u32,
                    uncompressed_len: z_bytes.len() as u32,
                }],
            }],
        };

        let cache = base.join("L2");
        let cli = OriginClient::connect(OriginClientConfig {
            base_dir: Some(exe_dir.to_string_lossy().replace('/', "\\")),
            disk_cache_dir: Some(cache.clone()),
            read_ahead_blocks: 0,
            enable_bg_prefetch: false,
            source: Some(Arc::new(HandoffSource(vec![0u8; 1024]))),
            ..Default::default()
        })
        .unwrap();

        let memo = Arc::new(WorkshopChunkMemo::new(Arc::clone(&fetcher) as Arc<dyn ChunkFetcher>, 16 * 1024 * 1024));
        cli.mount_workshop_mod(Arc::new(WorkshopMod::from_cached(cached.clone(), memo)));

        let rel = "../../../ShooterGame/Content/Mods/731604991/Structures/Door.uasset";
        assert!(cli.file_exists(rel));
        assert_eq!(cli.file_size(rel), payload.len() as i64);
        assert_eq!(fetcher.calls.load(Ordering::Relaxed), 1);

        // Read through the 7-slot MSVC x64 FStreamFileHandle vtable.
        let raw = FStreamFileHandle::into_raw(cli.open_read(rel).unwrap());
        let h = raw.cast::<FStreamFileHandle>();
        let vt = unsafe { vtable_of(raw) };
        let mut got = vec![0u8; payload.len()];
        assert!(unsafe { (vt.read)(h, got.as_mut_ptr(), got.len() as i64) });
        assert_eq!(got, payload);
        unsafe { (vt.scalar_deleting_dtor)(h, 1) };
        assert_eq!(fetcher.calls.load(Ordering::Relaxed), 1, "read must hit chunk 0 memo");

        // Materialize unpacked to Content/Mods/731604991/Structures/Door.uasset with 0 extra fetches
        // and 0 L2 ring writes (one copy on disk).
        let norm = tiny_root
            .join("ShooterGame/Content/Mods/731604991/Structures/Door.uasset")
            .to_string_lossy()
            .replace('/', "\\")
            .to_ascii_lowercase();
        assert!(materialize::materialize_one(&cli, &norm));
        assert_eq!(std::fs::read(&norm).unwrap(), payload);
        assert_eq!(fetcher.calls.load(Ordering::Relaxed), 1, "materialize hits RAM memo");
        assert_eq!(cli.measure_disk_bytes_on_fs(), 0, "workshop blocks must never duplicate into L2 ring");

        // Join 2 remount from <tiny>/OpenARK/mod-stream/ with matching .mod GUID -> 0 network.
        let mut info = Vec::new();
        info.extend_from_slice(&3u32.to_le_bytes());
        info.extend_from_slice(b"S+\0");
        info.extend_from_slice(&0u32.to_le_bytes());
        let mut meta = 1u32.to_le_bytes().to_vec();
        meta.extend_from_slice(&5u32.to_le_bytes());
        meta.extend_from_slice(b"GUID\0");
        meta.extend_from_slice(&33u32.to_le_bytes());
        meta.extend_from_slice(guid.as_bytes());
        meta.push(0);
        let dot_mod = crate::modsync::mod_file(731604991, &info, Some(&meta)).unwrap();
        std::fs::write(mods_dir.join("731604991.mod"), &dot_mod).unwrap();
        save_cached_mod(&cache_dir(&tiny_root), &cached).unwrap();

        let cli2 = OriginClient::connect(OriginClientConfig {
            base_dir: Some(exe_dir.to_string_lossy().replace('/', "\\")),
            disk_cache_dir: None,
            read_ahead_blocks: 0,
            enable_bg_prefetch: false,
            source: Some(Arc::new(HandoffSource(vec![0u8; 1024]))),
            ..Default::default()
        })
        .unwrap();
        remount_cached_workshop_mods(&cli2, &exe_dir);
        assert!(cli2.workshop_mod_mounted(731604991));
        assert!(cli2.file_exists(rel));

        drop((cli, cli2));
        let _ = std::fs::remove_dir_all(&base);
    }
