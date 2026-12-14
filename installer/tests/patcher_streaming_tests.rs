// patcher_streaming_tests.rs — Offline tests for ASE Tiny Install streaming bootstrap, hydration, and readiness.

mod common;

use common::*;

#[test]
fn stream_bootstrap_classification_matches_sub1gb_ase_core_contract() {
    // ASE core files (~0.37 GiB minimal core)
    for core in [
        "ShooterGame/Binaries/Win64/ShooterGame.exe",
        "ShooterGame/Binaries/Win64/steam_api64.dll",
        "Engine/Config/BaseEngine.ini",
        "ShooterGame/Config/DefaultEngine.ini",
        "PackageInfo.bin",
        "ShooterGame/Content/Cookinfo.bin",
        "ShooterGame/Content/Splash/Splash.bmp",
    ] {
        assert_eq!(
            StreamBootstrap::classify_file(Game::Ase, core),
            StreamCoreDecision::CopyCore,
            "ASE expected CopyCore for {core}"
        );
    }

    // ASE stream-on-demand assets (NEVER copied)
    for streamed in [
        "ShooterGame/SeekFreeContent/Maps/TheIslandSubMaps/TheIsland.umap",
        "ShooterGame/SeekFreeContent/PrimalEarth/CoreBlueprints/PrimalGameData_BP.uasset",
        "ShooterGame/Content/Maps/TheIslandSubMaps/TheIsland.umap",
        "ShooterGame/Content/Paks/ShooterGame-WindowsNoEditor.pak",
        "ShooterGame/Content/Mods/123456/Mod.uasset",
    ] {
        assert_eq!(
            StreamBootstrap::classify_file(Game::Ase, streamed),
            StreamCoreDecision::StreamOnDemand,
            "ASE expected StreamOnDemand for {streamed}"
        );
    }

    // ASE excluded dead weight
    for excluded in [
        "ShooterGame/Binaries/Win64/ShooterGame.pdb",
        "ShooterGame/Binaries/Win64/ShooterGameServer.exe",
        "ShooterGame/Binaries/Win64/BattlEye/BEService_x64.exe",
        "ShooterGame/SeekFreeContent/Maps/TheIslandSubMaps/TheIsland.sm4",
        "ShooterGame/Content/Movies/Intro.bk2",
        "ShooterGame/Saved/LocalPlayer.arkprofile",
        "ShooterGame/Binaries/Win64/d3d11.dll",
        "ShooterGame/Binaries/Win64/ark-payload/payload-v1.dll",
    ] {
        assert_eq!(
            StreamBootstrap::classify_file(Game::Ase, excluded),
            StreamCoreDecision::SkipExcluded,
            "ASE expected SkipExcluded for {excluded}"
        );
    }

    assert_eq!(format_compact_size(512), "512 B");
    assert_eq!(format_compact_size(23_379), "22.8 KB");
    assert_eq!(format_compact_size(48 * 1024 * 1024), "48.0 MB");
    assert_eq!(format_compact_size(397_284_474), "0.37 GB");
}

#[test]
fn ase_separate_dir_hydration_copies_only_minimal_core_verifies_readiness_and_preserves_steam() {
    let fx = TempFixture::new("ase-hydration-e2e", Some("-nomansky"));
    let cfg = fx.cfg();
    let orig_ase_snapshot = snapshot_tree(&fx.ase_dir);
    let orig_vdf = fs::read_to_string(&fx.vdf_path).unwrap();

    let rep = install_modules(&cfg, Game::Ase, &[PatchModule::Stream]).unwrap();
    assert!(rep.stream_installed);
    assert_eq!(snapshot_tree(&fx.ase_dir), orig_ase_snapshot);
    assert_eq!(fs::read_to_string(&fx.vdf_path).unwrap(), orig_vdf);

    let readiness = rep.stream_readiness.expect("ASE stream readiness report");
    assert!(
        readiness.runnable_ready,
        "expected ASE runnable_ready=true, missing={:?}",
        readiness.missing_items
    );
    assert!(readiness.core_hydrated);
    assert!(readiness.hydrated_core_files >= 7);
    assert!(readiness.skipped_source_bytes > 0);

    let sroot = &fx.ase_stream_dir;
    let swin64 = Game::Ase.win64_dir(sroot);
    // Minimal ASE core hydrated + runtime staged
    assert_eq!(fs::read(swin64.join("ShooterGame.exe")).unwrap(), b"DUMMY-ASE-EXE");
    assert!(swin64.join("steam_api64.dll").exists());
    assert!(sroot.join("Engine/Config/BaseEngine.ini").exists());
    assert!(sroot.join("ShooterGame/Config/DefaultEngine.ini").exists());
    assert!(sroot.join("PackageInfo.bin").exists());
    assert!(sroot.join("ShooterGame/Content/Cookinfo.bin").exists());
    assert!(sroot.join("ShooterGame/Content/Splash/Splash.bmp").exists());
    assert!(swin64.join("d3d11.dll").exists());
    assert!(swin64.join("ark_symbols.bin").exists());
    assert!(swin64.join("ark-payload/payload-v1.dll").exists());
    assert!(swin64.join(STREAM_MANIFEST_FILENAME).exists());

    // ZERO heavy/dead files copied into `ARK (Stream)`!
    assert!(!swin64.join("ShooterGame.pdb").exists());
    assert!(!swin64.join("ShooterGameServer.exe").exists());
    assert!(!swin64.join("BattlEye").exists());
    assert!(!sroot.join("ShooterGame/SeekFreeContent").exists());
    assert!(!sroot.join("ShooterGame/Content/Paks").exists());
    assert!(!sroot.join("ShooterGame/Content/Movies").exists());
    assert!(!sroot.join("ShooterGame/Saved").exists());

    // Stream config + manifest + launcher carry the ASE vfs-stream contract
    let sc: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(swin64.join(STREAM_CONFIG_FILENAME)).unwrap()).unwrap();
    assert_eq!(sc["game"], "ase");
    assert_eq!(sc["virtual_container"], "vfs-stream");
    assert_eq!(sc["symbols_file"], "ark_symbols.bin");

    let mf: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(swin64.join(STREAM_MANIFEST_FILENAME)).unwrap()).unwrap();
    assert_eq!(mf["hydration_mode"], "local-steam-copy");
    assert_eq!(mf["source_steam_untouched"], true);
    assert_eq!(mf["runnable_ready"], true);

    let launcher = fs::read_to_string(sroot.join(STREAM_LAUNCHER_FILENAME)).unwrap();
    assert!(launcher.contains("ShooterGame.exe\" -NoBattlEye -arkstream="));

    // Zero-leftover uninstall
    uninstall_modules(&cfg, Game::Ase, &[PatchModule::Stream]).unwrap();
    assert!(!sroot.exists(), "ASE stream folder must be deleted with zero leftovers");
    assert_eq!(snapshot_tree(&fx.ase_dir), orig_ase_snapshot);
}

#[test]
fn steam_origin_install_tracks_copied_manifests_and_needs_the_base_one() {
    use ark_patcher::patcher::{steam_origin_url, STEAM_MANIFEST_DIR};
    let fx = TempFixture::new("steam-origin", None);
    let mut cfg = fx.cfg();
    cfg.stream_origin_url = Some(steam_origin_url(346_111, 42));
    let dir = fx.ase_stream_dir.join(STEAM_MANIFEST_DIR);

    // Without the copied base manifest the install refuses, and keeps nothing half-done.
    let err = install_modules(&cfg, Game::Ase, &[PatchModule::Stream]).unwrap_err();
    assert!(err.contains("file list"), "{err}");

    fs::create_dir_all(&dir).unwrap();
    fs::write(dir.join("346111_42.manifest"), b"base").unwrap();
    fs::write(dir.join("375354_9.manifest"), b"dlc").unwrap();
    let rep = install_modules(&cfg, Game::Ase, &[PatchModule::Stream]).unwrap();
    let r = rep.stream_readiness.unwrap();
    assert!(r.runnable_ready, "missing={:?}", r.missing_items);
    // Files the game loaded, kept unpacked by the payload (materialize.rs), land in the streamed
    // trees, SeekFreeContent included; Tiny stays runnable (launch refused it, Dec 14 2026).
    for rel in ["ShooterGame/SeekFreeContent/PrimalEarth/CoreBlueprints/MeshBundle.uasset", "ShooterGame/Content/PrimalEarth/Dinos/Rex/Rex_Character_BP.uasset"] {
        let p = fx.ase_stream_dir.join(rel);
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        fs::write(&p, b"loaded").unwrap();
    }
    let r = inspect_status(&cfg, Game::Ase).stream_readiness.unwrap();
    assert!(r.runnable_ready, "materialized files must keep Tiny runnable, missing={:?}", r.missing_items);
    // Payload-written, untracked (like ark-stream-cache): uninstall below only removes tracked files.
    fs::remove_dir_all(fx.ase_stream_dir.join("ShooterGame/SeekFreeContent")).unwrap();
    fs::remove_dir_all(fx.ase_stream_dir.join("ShooterGame/Content/PrimalEarth")).unwrap();
    let swin64 = Game::Ase.win64_dir(&fx.ase_stream_dir);
    let sc: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(swin64.join(STREAM_CONFIG_FILENAME)).unwrap()).unwrap();
    assert_eq!(sc["origin_url"], "steam://depot/346111/42");
    let launcher = fs::read_to_string(fx.ase_stream_dir.join(STREAM_LAUNCHER_FILENAME)).unwrap();
    assert!(launcher.contains("-arkstream=steam://depot/346111/42"));

    // Losing the manifest copy makes Tiny not runnable (the payload needs it).
    fs::remove_file(dir.join("346111_42.manifest")).unwrap();
    assert!(!inspect_status(&cfg, Game::Ase).stream_readiness.unwrap().runnable_ready);
    fs::write(dir.join("346111_42.manifest"), b"base").unwrap();

    // Tracked in the receipt: uninstall removes them with zero leftovers.
    uninstall_modules(&cfg, Game::Ase, &[PatchModule::Stream]).unwrap();
    assert!(!fx.ase_stream_dir.exists());
}

#[test]
fn readiness_check_fails_honestly_on_missing_runtime_corrupt_config_or_no_steam_install() {
    let fx = TempFixture::new("readiness-honest", None);
    let cfg = fx.cfg();

    // 1. Fresh install with NO full Steam ASE copy -> stages runtime cleanly, reports runnable_ready=false honestly!
    fs::remove_dir_all(&fx.ase_dir).unwrap();
    fs::remove_file(fx.secondary_lib.join("steamapps").join("appmanifest_346110.acf")).unwrap();
    let rep_no_steam = install_modules(&cfg, Game::Ase, &[PatchModule::Stream]).unwrap();
    assert!(rep_no_steam.stream_installed);
    let r0 = rep_no_steam.stream_readiness.unwrap();
    assert!(!r0.runnable_ready);
    assert!(!r0.core_hydrated);
    assert!(r0.missing_items.iter().any(|m| m.contains("ShooterGame.exe")));
    uninstall_modules(&cfg, Game::Ase, &[PatchModule::Stream]).unwrap();
    assert!(!fx.ase_stream_dir.exists());

    // 2. Hydrated ASE install with tampered ark-stream.json -> readiness check catches invalid JSON!
    let fx2 = TempFixture::new("readiness-corrupt-config", None);
    let cfg2 = fx2.cfg();
    let rep_ok = install_modules(&cfg2, Game::Ase, &[PatchModule::Stream]).unwrap();
    assert!(rep_ok.stream_readiness.unwrap().runnable_ready);

    let swin64 = Game::Ase.win64_dir(&fx2.ase_stream_dir);
    fs::write(swin64.join(STREAM_CONFIG_FILENAME), b"TAMPERED").unwrap();
    let st_bad = inspect_status(&cfg2, Game::Ase);
    let r_bad = st_bad.stream_readiness.unwrap();
    assert!(!r_bad.runnable_ready);
    assert!(r_bad.missing_items.iter().any(|m| m.contains("is not valid JSON")));

    // 3. Leaked `.pak` inside stream Paks -> readiness check flags it!
    fs::create_dir_all(fx2.ase_stream_dir.join("ShooterGame/Content/Paks")).unwrap();
    fs::write(
        fx2.ase_stream_dir
            .join("ShooterGame/Content/Paks/ShooterGame-WindowsNoEditor.pak"),
        b"LEAKED-PAK",
    )
    .unwrap();
    let st_leak = inspect_status(&cfg2, Game::Ase);
    let r_leak = st_leak.stream_readiness.unwrap();
    assert!(!r_leak.runnable_ready);
    assert!(r_leak
        .missing_items
        .iter()
        .any(|m| m.contains("Unexpected .pak inside ASE Tiny Install")));
}

#[test]
fn explicit_payload_dir_without_signed_bundle_is_an_error_and_stages_nothing() {
    // Stage 24.6 #1: `repair --tiny --payload-dir <dir>` where <dir> holds the loader
    // (and symbols) but no signed `ark-payload/payload-v<N>.*` pair must fail closed,
    // never print "repaired" while staging no payload.
    let fx = TempFixture::new("repair-missing-payload", None);
    let bare = fx.root.join("bare_payloads");
    fs::create_dir_all(bare.join("ase")).unwrap();
    fs::write(bare.join("ase").join("d3d11.dll"), b"ASE-LOADER-BYTES-V1").unwrap();
    fs::write(bare.join("ase").join("ark_symbols.bin"), b"ARKSYMV1").unwrap();

    let mut cfg = fx.cfg();
    cfg.payload_dir_override = Some(bare.clone());
    let err = install_modules(&cfg, Game::Ase, &[PatchModule::Stream]).unwrap_err();
    assert!(err.contains("ark-payload"), "expected missing-payload error, got: {err}");
    assert!(!fx.ase_stream_dir.exists(), "nothing may be staged when the payload is missing");

    // The availability probe agrees: an explicit dir with no bundle is not ready.
    let st = inspect_status(&cfg, Game::Ase);
    assert!(!st.payloads.stream_ready && !st.payloads.perf_ready, "{:?}", st.payloads);
}

#[test]
fn explicit_payload_dir_may_point_straight_at_the_ark_payload_folder() {
    // `--payload-dir <.../ark-payload>` (pair directly inside <dir>) resolves too.
    let fx = TempFixture::new("repair-loose-payload-dir", None);
    let loose = fx.root.join("loose_payloads");
    fs::create_dir_all(&loose).unwrap();
    fs::write(loose.join("d3d11.dll"), b"ASE-LOADER-BYTES-V1").unwrap();
    fs::write(loose.join("ark_symbols.bin"), b"ARKSYMV1").unwrap();
    write_test_signed_ase_payload(&loose, 7, b"ASE-SIGNED-PAYLOAD-V7", false);

    let mut cfg = fx.cfg();
    cfg.payload_dir_override = Some(loose);
    install_modules(&cfg, Game::Ase, &[PatchModule::Stream]).unwrap();
    let swin64 = Game::Ase.win64_dir(&fx.ase_stream_dir);
    assert_eq!(fs::read(swin64.join("ark-payload").join("payload-v7.dll")).unwrap(), b"ASE-SIGNED-PAYLOAD-V7");
}

#[test]
fn stream_repair_replaces_same_version_payload_on_hash_mismatch() {
    // Stage 24.6 #2: same version code, different bytes — repair must replace the
    // staged DLL (hash mismatch), not keep the old bytes.
    let fx = TempFixture::new("repair-same-version", None);
    let cfg = fx.cfg();
    let src_dir = fx.payload_dir.join("ase").join("ark-payload");
    write_test_signed_ase_payload(&src_dir, 1010, b"ASE-SIGNED-PAYLOAD-OLD", true);
    install_modules(&cfg, Game::Ase, &[PatchModule::Stream]).unwrap();
    let swin64 = Game::Ase.win64_dir(&fx.ase_stream_dir);
    let staged = swin64.join("ark-payload").join("payload-v1010.dll");
    assert_eq!(fs::read(&staged).unwrap(), b"ASE-SIGNED-PAYLOAD-OLD");

    write_test_signed_ase_payload(&src_dir, 1010, b"ASE-SIGNED-PAYLOAD-NEW-BYTES", true);
    let rep = install_modules(&cfg, Game::Ase, &[PatchModule::Stream]).unwrap();
    assert_eq!(fs::read(&staged).unwrap(), b"ASE-SIGNED-PAYLOAD-NEW-BYTES");
    assert!(
        rep.files_written.iter().any(|f| f.contains("ark-payload/payload-v1010.dll")),
        "files_written={:?}",
        rep.files_written
    );
    let receipt = StreamInstallReceipt::load(Game::Ase, &fx.ase_stream_dir).unwrap().unwrap();
    let entry = receipt
        .files
        .values()
        .find(|r| r.rel_path.ends_with("ark-payload/payload-v1010.dll"))
        .expect("receipt entry for payload-v1010.dll");
    assert_eq!(entry.sha256, sha256_bytes(b"ASE-SIGNED-PAYLOAD-NEW-BYTES"));
    assert!(inspect_status(&cfg, Game::Ase).integrity_warnings.is_empty());
}

#[test]
fn stream_repair_drops_stale_payload_version_entries_and_files() {
    // Stage 24.6 #3: payload version went 1010 -> 1009; the Tiny receipt must drop
    // the v1010 entries (and files) or `verify` reports "Missing stream file".
    let fx = TempFixture::new("repair-stale-version", None);
    let cfg = fx.cfg();
    let src_dir = fx.payload_dir.join("ase").join("ark-payload");
    write_test_signed_ase_payload(&src_dir, 1010, b"ASE-SIGNED-PAYLOAD-V1010", true);
    install_modules(&cfg, Game::Ase, &[PatchModule::Stream]).unwrap();
    let swin64 = Game::Ase.win64_dir(&fx.ase_stream_dir);
    assert!(swin64.join("ark-payload").join("payload-v1010.dll").exists());

    fs::remove_file(src_dir.join("payload-v1010.dll")).unwrap();
    fs::remove_file(src_dir.join("payload-v1010.manifest.json")).unwrap();
    write_test_signed_ase_payload(&src_dir, 1009, b"ASE-SIGNED-PAYLOAD-V1009", true);
    let rep = install_modules(&cfg, Game::Ase, &[PatchModule::Stream]).unwrap();

    assert_eq!(fs::read(swin64.join("ark-payload").join("payload-v1009.dll")).unwrap(), b"ASE-SIGNED-PAYLOAD-V1009");
    assert!(!swin64.join("ark-payload").join("payload-v1010.dll").exists(), "stale v1010 dll must be removed");
    assert!(
        !swin64.join("ark-payload").join("payload-v1010.manifest.json").exists(),
        "stale v1010 manifest must be removed"
    );
    assert!(
        rep.files_removed.iter().any(|f| f.contains("payload-v1010")),
        "files_removed={:?}",
        rep.files_removed
    );
    let receipt = StreamInstallReceipt::load(Game::Ase, &fx.ase_stream_dir).unwrap().unwrap();
    assert!(
        !receipt.files.values().any(|r| r.rel_path.contains("payload-v1010")),
        "receipt kept stale v1010 entries: {:?}",
        receipt.files.values().map(|r| &r.rel_path).collect::<Vec<_>>()
    );
    let st = inspect_status(&cfg, Game::Ase);
    assert!(st.integrity_warnings.is_empty(), "verify must be clean after repair: {:?}", st.integrity_warnings);
}

#[test]
fn unknown_flags_are_rejected_by_the_cli() {
    let strs = |v: &[&str]| -> Vec<String> { v.iter().map(|s| (*s).to_string()).collect() };

    let err = parse_args(&strs(&["install", "--game", "ase", "--perf", "--bogus-flag", "--json"])).unwrap_err();
    assert!(
        err.contains("Unknown argument"),
        "expected unknown-argument error, got: {err}"
    );
}
