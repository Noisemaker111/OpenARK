// patcher_streaming_tests.rs — Offline tests for Tiny Install streaming bootstrap, hydration, readiness, and real-shader cutover opt-in.

mod common;

use common::*;

#[test]
fn stream_bootstrap_classification_matches_sub1gb_asa_and_ase_core_contracts() {
    // ASA core files (~0.642 GiB Tier C)
    for core in [
        "ShooterGame/Binaries/Win64/ArkAscended.exe",
        "ShooterGame/Binaries/Win64/RedpointEOS/EOSSDK-Win64-Shipping.dll",
        "ShooterGame/Binaries/Win64/DML/x64/DirectML.dll",
        "Engine/Plugins/Runtime/Nvidia/DLSS/Binaries/ThirdParty/Win64/nvngx_dlss.dll",
        "Engine/Config/BaseEngine.ini",
        "ShooterGame/Config/DefaultEngine.ini",
        "ShooterGame/Content/Paks/global.ucas",
        "ShooterGame/Content/Paks/global.utoc",
        "ShooterGame/Content/Paks/pakchunk0-Windows.utoc",
        "ShooterGame/Content/Paks/pakchunk98-Windows.utoc",
        "ShooterGame/Content/Paks/pakchunk99-Windows.utoc",
        "ShooterGame/Content/Paks/pakchunk0-Windows.header-blocks.json",
        "ShooterGame/Content/Paks/pakchunk0-Windows.header-blocks.bin",
        "ShooterGame/Content/Paks/pakchunk99-Windows.header-blocks.json",
    ] {
        assert_eq!(
            StreamBootstrap::classify_file(Game::Asa, core),
            StreamCoreDecision::CopyCore,
            "ASA expected CopyCore for {core}"
        );
    }

    // ASA virtualized multi-GiB containers (NEVER copied)
    for streamed in [
        "ShooterGame/Content/Paks/pakchunk0-Windows.ucas",
        "ShooterGame/Content/Paks/pakchunk0optional-Windows.ucas",
        "ShooterGame/Content/Paks/pakchunk98-Windows.ucas",
        "ShooterGame/Content/Paks/pakchunk99-Windows.ucas",
        "ShooterGame/Content/Paks/pakchunk0-Windows.pak",
    ] {
        assert_eq!(
            StreamBootstrap::classify_file(Game::Asa, streamed),
            StreamCoreDecision::StreamOnDemand,
            "ASA expected StreamOnDemand for {streamed}"
        );
    }

    // ASA excluded dead weight & preexisting patcher artifacts
    for excluded in [
        "Manifest_UFSFiles_Win64.txt",
        "ShooterGame/Saved/Cache/Movies/ModSpot99.bk2",
        "ShooterGame/Saved/LocalPlayer.arkprofile",
        "ShooterGame/Binaries/Win64/BattlEye/BEService_x64.exe",
        "Engine/Binaries/Win64/CrashReportClient.exe",
        "ShooterGame/Binaries/Win64/VERSION.dll",
        "ShooterGame/Binaries/Win64/asa_client_prof.dll",
        "ShooterGame/Binaries/Win64/ark_renderer_host.dll",
        "ShooterGame/Binaries/Win64/ark-perf.json",
        "ShooterGame/Binaries/Win64/.ark-patcher-state.json",
    ] {
        assert_eq!(
            StreamBootstrap::classify_file(Game::Asa, excluded),
            StreamCoreDecision::SkipExcluded,
            "ASA expected SkipExcluded for {excluded}"
        );
    }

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
    assert_eq!(format_compact_size(689_610_602), "0.64 GB");
    assert_eq!(format_compact_size(397_284_474), "0.37 GB");
}

#[test]
fn asa_separate_dir_hydration_copies_only_minimal_core_verifies_readiness_and_preserves_steam() {
    let fx = TempFixture::new("asa-hydration-e2e", Some("-d3d12"), None);
    let cfg = fx.cfg();

    // First install Perf onto Steam to prove Tiny Install never leaks Perf DLLs from Steam into `<Game> (Stream)`.
    install_modules(&cfg, Game::Asa, &[PatchModule::Perf]).unwrap();
    let steam_snapshot_before_stream = snapshot_tree(&fx.asa_dir);
    let vdf_before_stream = fs::read_to_string(&fx.vdf_path).unwrap();

    // Install Tiny Install (Stream) -> hydrates ONLY minimal core + sidecars + runtime into `ARK Survival Ascended (Stream)`
    let rep = install_modules(&cfg, Game::Asa, &[PatchModule::Stream]).unwrap();
    assert!(rep.stream_installed);
    assert!(rep.vdfs_updated.is_empty());

    // Source Steam tree + VDF remain 100% byte-identical!
    assert_eq!(snapshot_tree(&fx.asa_dir), steam_snapshot_before_stream);
    assert_eq!(fs::read_to_string(&fx.vdf_path).unwrap(), vdf_before_stream);

    // Readiness check passes with runnable_ready == true and full hydrated inventory
    let readiness = rep.stream_readiness.expect("ASA stream readiness report");
    assert!(
        readiness.runnable_ready,
        "expected runnable_ready=true, missing={:?}",
        readiness.missing_items
    );
    assert!(readiness.core_hydrated);
    assert!(readiness.hydrated_core_files >= 12);
    assert!(readiness.hydrated_core_bytes > 0);
    assert!(readiness.skipped_source_bytes > 0);
    assert_eq!(readiness.utoc_files, 4);
    assert_eq!(readiness.sidecar_files, 4);

    // Hydrated core files exist in `<Game> (Stream)`
    let sroot = &fx.asa_stream_dir;
    let swin64 = Game::Asa.win64_dir(sroot);
    let spaks = sroot.join("ShooterGame").join("Content").join("Paks");
    assert_eq!(fs::read(swin64.join("ArkAscended.exe")).unwrap(), b"DUMMY-ASA-EXE");
    assert!(swin64.join("RedpointEOS").join("EOSSDK-Win64-Shipping.dll").exists());
    assert!(sroot.join("Engine/Plugins/Runtime/Nvidia/DLSS/nvngx_dlss.dll").exists());
    assert!(spaks.join("global.ucas").exists());
    assert!(spaks.join("global.utoc").exists());
    assert!(spaks.join("pakchunk0-Windows.utoc").exists());
    assert!(spaks.join("pakchunk99-Windows.utoc").exists());
    assert!(spaks.join("pakchunk0-Windows.header-blocks.json").exists());
    assert!(spaks.join("pakchunk0-Windows.header-blocks.bin").exists());
    assert!(spaks.join("pakchunk99-Windows.header-blocks.json").exists());
    assert!(spaks.join("pakchunk99-Windows.header-blocks.bin").exists());
    assert!(swin64.join("VERSION.dll").exists());
    assert!(swin64.join("asa-client-stream.exe").exists());
    assert!(swin64.join(STREAM_CONFIG_FILENAME).exists());
    assert!(swin64.join(STREAM_MANIFEST_FILENAME).exists());

    // ZERO virtualized `.ucas`/`.pak`, ZERO excluded bloat, ZERO leaked Perf DLLs!
    assert!(!spaks.join("pakchunk0-Windows.ucas").exists());
    assert!(!spaks.join("pakchunk0optional-Windows.ucas").exists());
    assert!(!spaks.join("pakchunk98-Windows.ucas").exists());
    assert!(!spaks.join("pakchunk99-Windows.ucas").exists());
    assert!(!spaks.join("pakchunk0-Windows.pak").exists());
    assert!(!sroot.join("Manifest_UFSFiles_Win64.txt").exists());
    assert!(!sroot.join("ShooterGame/Saved").exists());
    assert!(!swin64.join("BattlEye").exists());
    assert!(!sroot.join("Engine/Binaries/Win64/CrashReportClient.exe").exists());
    assert!(!swin64.join("asa_client_prof.dll").exists());
    assert!(!swin64.join(PERF_CONFIG_FILENAME).exists());

    // Verify `ark-stream.json`, `ark-stream-manifest.json`, and `Launch ARK (Stream).cmd`
    let sc: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(swin64.join(STREAM_CONFIG_FILENAME)).unwrap()).unwrap();
    assert_eq!(sc["paks_dir"], "../../Content/Paks");
    assert_eq!(sc["sidecar_dir"], "../../Content/Paks");
    assert_eq!(sc["listen_addr"], "127.0.0.1:18791");
    let vcs: Vec<&str> = sc["virtual_containers"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_str().unwrap())
        .collect();
    for expected_vc in ASA_DEFAULT_VIRTUAL_CONTAINERS {
        assert!(vcs.contains(expected_vc), "missing {expected_vc} in {vcs:?}");
    }

    let mf: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(swin64.join(STREAM_MANIFEST_FILENAME)).unwrap()).unwrap();
    assert_eq!(mf["hydration_mode"], "local-steam-copy");
    assert_eq!(mf["source_steam_untouched"], true);
    assert_eq!(mf["runnable_ready"], true);

    let launcher = fs::read_to_string(sroot.join(STREAM_LAUNCHER_FILENAME)).unwrap();
    assert!(launcher.contains("asa-client-stream.exe\" --from-config \"%CFG%\""));
    assert!(launcher.contains("ArkAscended.exe\" -NoBattlEye -NoHangDetection -arkstream"));

    // Uninstall Tiny Install -> zero leftovers in `<Game> (Stream)`, Steam + Perf 100% untouched!
    let un = uninstall_modules(&cfg, Game::Asa, &[PatchModule::Stream]).unwrap();
    assert!(!un.stream_installed);
    assert!(un.perf_installed);
    assert!(!sroot.exists(), "stream folder must be deleted with zero leftovers");
    assert_eq!(snapshot_tree(&fx.asa_dir), steam_snapshot_before_stream);
}

#[test]
fn ase_separate_dir_hydration_copies_only_minimal_core_verifies_readiness_and_preserves_steam() {
    let fx = TempFixture::new("ase-hydration-e2e", None, Some("-nomansky"));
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

    // Zero-leftover uninstall
    uninstall_modules(&cfg, Game::Ase, &[PatchModule::Stream]).unwrap();
    assert!(!sroot.exists(), "ASE stream folder must be deleted with zero leftovers");
    assert_eq!(snapshot_tree(&fx.ase_dir), orig_ase_snapshot);
}

#[test]
fn readiness_check_fails_honestly_on_missing_runtime_corrupt_sidecar_or_no_steam_install() {
    let fx = TempFixture::new("readiness-honest", None, None);
    let cfg = fx.cfg();

    // 1. Fresh install with NO full Steam ASA copy -> stages runtime cleanly, reports runnable_ready=false honestly!
    fs::remove_dir_all(&fx.asa_dir).unwrap();
    fs::remove_file(fx.steam_root.join("steamapps").join("appmanifest_2399830.acf")).unwrap();
    let rep_no_steam = install_modules(&cfg, Game::Asa, &[PatchModule::Stream]).unwrap();
    assert!(rep_no_steam.stream_installed);
    let r0 = rep_no_steam.stream_readiness.unwrap();
    assert!(!r0.runnable_ready);
    assert!(!r0.core_hydrated);
    assert!(r0.missing_items.iter().any(|m| m.contains("ArkAscended.exe")));
    assert!(r0.missing_items.iter().any(|m| m.contains("*.utoc")));
    uninstall_modules(&cfg, Game::Asa, &[PatchModule::Stream]).unwrap();
    assert!(!fx.asa_stream_dir.exists());

    // 2. Hydrated ASA install with tampered sidecar .bin -> readiness check catches SHA-256 mismatch!
    let fx2 = TempFixture::new("readiness-corrupt-sidecar", None, None);
    let cfg2 = fx2.cfg();
    let rep_ok = install_modules(&cfg2, Game::Asa, &[PatchModule::Stream]).unwrap();
    assert!(rep_ok.stream_readiness.unwrap().runnable_ready);

    let bad_sidecar = fx2
        .asa_stream_dir
        .join("ShooterGame/Content/Paks/pakchunk0-Windows.header-blocks.bin");
    fs::write(&bad_sidecar, b"CORRUPTED-HEADER-BLOCK").unwrap();
    let st_bad = inspect_status(&cfg2, Game::Asa);
    let r_bad = st_bad.stream_readiness.unwrap();
    assert!(!r_bad.runnable_ready);
    assert!(r_bad.missing_items.iter().any(|m| m.contains("SHA-256 mismatch")));

    // 3. Leaked virtualized `.pak` inside stream Paks -> readiness check flags it!
    fs::write(
        fx2.asa_stream_dir
            .join("ShooterGame/Content/Paks/pakchunk0-Windows.pak"),
        b"LEAKED-PAK",
    )
    .unwrap();
    let st_leak = inspect_status(&cfg2, Game::Asa);
    let r_leak = st_leak.stream_readiness.unwrap();
    assert!(!r_leak.runnable_ready);
    assert!(r_leak
        .missing_items
        .iter()
        .any(|m| m.contains("Unexpected virtualized container")));
}

#[test]
fn asa_real_shader_cutover_opt_in_records_config_and_fails_closed_without_vk_pipeline() {
    let fx = TempFixture::new("asa-cutover-optin", Some("-d3d12 -ResX=1920"), None);
    let win64 = Game::Asa.win64_dir(&fx.asa_dir);
    let orig_snapshot = snapshot_tree(&fx.asa_dir);

    // 1. Opt-in install: vk pipeline staged + recorded in ark-perf.json; launch flags untouched by env.
    let mut cfg = fx.cfg();
    cfg.real_shader_cutover = true;
    let rep = install_modules(&cfg, Game::Asa, &[PatchModule::Perf]).unwrap();
    assert!(rep.perf_installed);
    assert!(rep.real_shader_cutover);
    assert!(rep.cutover);
    assert_eq!(rep.renderer_host_dll.as_deref(), Some("ark_renderer_host.dll"));
    assert!(win64.join("ark_vk_pipeline.dll").exists());
    assert!(win64.join("ark_renderer_host.dll").exists());
    assert!(inspect_status(&fx.cfg(), Game::Asa).payloads.renderer_host_ready);
    let perf_cfg: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(win64.join(PERF_CONFIG_FILENAME)).unwrap()).unwrap();
    assert_eq!(perf_cfg["renderer"], "ark-vk-renderer");
    assert_eq!(perf_cfg["renderer_host_dll"], "ark_renderer_host.dll");
    assert_eq!(perf_cfg["cutover"], true);
    assert_eq!(perf_cfg["rust_renderer_env"], "ASA_RUST_RENDERER=1");
    assert_eq!(perf_cfg["rust_renderer_cutover_env"], "ASA_RUST_RENDERER_CUTOVER=1");
    assert_eq!(perf_cfg["real_shader_cutover"], true);
    assert_eq!(perf_cfg["real_shader_cutover_env"], "ASA_REAL_SHADER_CUTOVER=1");
    assert_eq!(perf_cfg["vk_pipeline_dll"], "ark_vk_pipeline.dll");
    assert_eq!(
        fx.read_vdf().get_launch_options("2399830"),
        Some("-d3d12 -ResX=1920 -NoBattlEye -NOSPLASH"),
        "cutover opt-in must never leak env vars into Steam launch options"
    );

    // 2. Uninstall restores the exact original Steam tree (vk pipeline + renderer host removed, 0 leftovers).
    uninstall_modules(&cfg, Game::Asa, &[PatchModule::Perf]).unwrap();
    assert_eq!(snapshot_tree(&fx.asa_dir), orig_snapshot);
    assert!(!win64.join("ark_vk_pipeline.dll").exists());
    assert!(!win64.join("ark_renderer_host.dll").exists());

    // 3. Opt-in without the bundled vk pipeline DLL fails closed and writes nothing.
    fs::remove_file(fx.payload_dir.join("asa").join("ark_vk_pipeline.dll")).unwrap();
    let st = inspect_status(&cfg, Game::Asa);
    assert!(!st.payloads.vk_pipeline_ready);
    assert!(st.payloads.perf_ready, "safe-mode payloads are still complete");
    let err = install_modules(&cfg, Game::Asa, &[PatchModule::Perf]).unwrap_err();
    assert!(
        err.contains("ark_vk_pipeline.dll"),
        "expected fail-closed vk pipeline error, got: {err}"
    );
    assert_eq!(snapshot_tree(&fx.asa_dir), orig_snapshot);

    // 3b. Opt-in without the bundled renderer host DLL also fails closed and writes nothing.
    fs::write(
        fx.payload_dir.join("asa").join("ark_vk_pipeline.dll"),
        b"ASA-VK-PIPELINE-V1",
    )
    .unwrap();
    fs::remove_file(fx.payload_dir.join("asa").join("ark_renderer_host.dll")).unwrap();
    let st_host = inspect_status(&cfg, Game::Asa);
    assert!(!st_host.payloads.renderer_host_ready);
    let err_host = install_modules(&cfg, Game::Asa, &[PatchModule::Perf]).unwrap_err();
    assert!(
        err_host.contains("ark_renderer_host.dll"),
        "expected fail-closed renderer host error, got: {err_host}"
    );
    assert_eq!(snapshot_tree(&fx.asa_dir), orig_snapshot);
    fs::write(
        fx.payload_dir.join("asa").join("ark_renderer_host.dll"),
        b"ASA-RENDERER-HOST-V1",
    )
    .unwrap();
    fs::remove_file(fx.payload_dir.join("asa").join("ark_vk_pipeline.dll")).unwrap();

    // 4. Safe mode (default) still installs cleanly without the vk pipeline DLL.
    let safe_cfg = fx.cfg();
    assert!(!safe_cfg.real_shader_cutover_enabled());
    let rep_safe = install_modules(&safe_cfg, Game::Asa, &[PatchModule::Perf]).unwrap();
    assert!(rep_safe.perf_installed);
    assert!(!rep_safe.real_shader_cutover);
    assert!(!win64.join("ark_vk_pipeline.dll").exists());
    let safe_cfg_json: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(win64.join(PERF_CONFIG_FILENAME)).unwrap()).unwrap();
    assert_eq!(safe_cfg_json["real_shader_cutover"], false);
    assert!(safe_cfg_json["real_shader_cutover_env"].is_null());
    assert!(safe_cfg_json["vk_pipeline_dll"].is_null());
    uninstall_modules(&safe_cfg, Game::Asa, &[PatchModule::Perf]).unwrap();
    assert_eq!(snapshot_tree(&fx.asa_dir), orig_snapshot);

    // 5. Misuse fails closed before any write: ASE games and Stream-only installs.
    let mut ase_cfg = fx.cfg();
    ase_cfg.real_shader_cutover = true;
    let ase_win64 = Game::Ase.win64_dir(&fx.ase_dir);
    let ase_before = list_win64_files(&ase_win64);
    let err_ase = install_modules(&ase_cfg, Game::Ase, &[PatchModule::Perf]).unwrap_err();
    assert!(err_ase.contains("only supported for ASA"), "got: {err_ase}");
    assert_eq!(list_win64_files(&ase_win64), ase_before);

    let err_stream = install_modules(&cfg, Game::Asa, &[PatchModule::Stream]).unwrap_err();
    assert!(err_stream.contains("requires --perf"), "got: {err_stream}");
    assert!(!fx.asa_stream_dir.exists());
}

#[test]
fn vk_pipeline_dll_is_never_hydrated_into_tiny_install() {
    // A vk pipeline DLL already sitting in the Steam Win64 (e.g. after a Perf install)
    // must be excluded from stream hydration for both games: ASA stream keeps perf hooks
    // off, and ASE stream stages its own verified copy from the payload bundle instead.
    assert_eq!(
        StreamBootstrap::classify_file(Game::Asa, "ShooterGame/Binaries/Win64/ark_vk_pipeline.dll"),
        StreamCoreDecision::SkipExcluded
    );
    assert_eq!(
        StreamBootstrap::classify_file(Game::Ase, "ShooterGame/Binaries/Win64/ark_vk_pipeline.dll"),
        StreamCoreDecision::SkipExcluded
    );
}

#[test]
fn cli_real_shader_cutover_flag_defaults_off_and_parses_on() {
    let strs = |v: &[&str]| -> Vec<String> { v.iter().map(|s| (*s).to_string()).collect() };

    let off = parse_args(&strs(&["install", "--game", "asa", "--perf", "--json"])).unwrap();
    let LaunchMode::Cli(off_cmd) = off else {
        panic!("expected CLI mode");
    };
    assert!(!off_cmd.real_shader_cutover);
    assert!(!off_cmd.cutover);

    // Backwards-compatible alias still parses and arms both flags.
    let on = parse_args(&strs(&[
        "install",
        "--game",
        "asa",
        "--perf",
        "--real-shader-cutover",
        "--json",
    ]))
    .unwrap();
    let LaunchMode::Cli(on_cmd) = on else {
        panic!("expected CLI mode");
    };
    assert!(on_cmd.real_shader_cutover);
    assert!(on_cmd.cutover);

    // Primary `--cutover` flag parses identically.
    let cut = parse_args(&strs(&["install", "--game", "asa", "--perf", "--cutover", "--json"])).unwrap();
    let LaunchMode::Cli(cut_cmd) = cut else {
        panic!("expected CLI mode");
    };
    assert!(cut_cmd.cutover);
    assert!(cut_cmd.real_shader_cutover);

    // GUI launch args carry the same opt-in (still no GUI toggle widget).
    let gui = parse_args(&strs(&["--game", "asa", "--real-shader-cutover"])).unwrap();
    assert!(matches!(gui, LaunchMode::Gui(g) if g.real_shader_cutover && g.cutover));
    let gui_cut = parse_args(&strs(&["--game", "asa", "--cutover"])).unwrap();
    assert!(matches!(gui_cut, LaunchMode::Gui(g) if g.cutover));
}

#[test]
fn renderer_host_is_never_hydrated_into_tiny_install() {
    // Even when a Perf install has staged the renderer host in Steam Win64, Tiny Install
    // hydration must classify it SkipExcluded and never copy it into `<Game> (Stream)`.
    assert_eq!(
        StreamBootstrap::classify_file(Game::Asa, "ShooterGame/Binaries/Win64/ark_renderer_host.dll"),
        StreamCoreDecision::SkipExcluded
    );
    assert_eq!(
        StreamBootstrap::classify_file(Game::Ase, "ShooterGame/Binaries/Win64/ark_renderer_host.dll"),
        StreamCoreDecision::SkipExcluded
    );

    let fx = TempFixture::new("renderer-host-stream-excluded", None, None);
    let cfg = fx.cfg();
    // Stage renderer host into the Steam Win64 via a Perf install, then hydrate Tiny Install.
    install_modules(&cfg, Game::Asa, &[PatchModule::Perf]).unwrap();
    let win64 = Game::Asa.win64_dir(&fx.asa_dir);
    assert!(win64.join("ark_renderer_host.dll").exists());
    install_modules(&cfg, Game::Asa, &[PatchModule::Stream]).unwrap();
    let swin64 = Game::Asa.win64_dir(&fx.asa_stream_dir);
    assert!(
        !swin64.join("ark_renderer_host.dll").exists(),
        "ASA Tiny Install must never stage ark_renderer_host.dll"
    );
    uninstall_modules(&cfg, Game::Asa, &[PatchModule::Perf, PatchModule::Stream]).unwrap();
    assert!(!fx.asa_stream_dir.exists());
    assert!(!win64.join("ark_renderer_host.dll").exists());
}
