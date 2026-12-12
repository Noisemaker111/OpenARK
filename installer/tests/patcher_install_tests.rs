// patcher_install_tests.rs — Offline tests for VDF/Steam discovery, Tiny Install separate-dir, signed payloads, backup/restore, CLI, and integrity.

mod common;

use common::*;

#[test]
fn vdf_roundtrip_preserves_unrelated_apps_and_crlf() {
    let raw = "\u{feff}\"UserLocalConfigStore\"\r\n{\r\n\t// comment\r\n\t\"Software\"\r\n\t{\r\n\t\t\"Valve\"\r\n\t\t{\r\n\t\t\t\"Steam\"\r\n\t\t\t{\r\n\t\t\t\t\"apps\"\r\n\t\t\t\t{\r\n\t\t\t\t\t\"730\"\r\n\t\t\t\t\t{\r\n\t\t\t\t\t\t\"LaunchOptions\"\t\t\"-novid \\\"path with spaces\\\"\"\r\n\t\t\t\t\t}\r\n\t\t\t\t\t\"2399830\"\r\n\t\t\t\t\t{\r\n\t\t\t\t\t\t\"LastPlayed\"\t\t\"1730000000\"\r\n\t\t\t\t\t}\r\n\t\t\t\t}\r\n\t\t\t}\r\n\t\t}\r\n\t}\r\n}\r\n";
    let mut doc = VdfDoc::parse(raw).unwrap();
    assert!(doc.has_bom);
    assert!(doc.use_crlf);
    assert_eq!(doc.get_launch_options("730"), Some("-novid \"path with spaces\""));
    assert_eq!(doc.get_launch_options("2399830"), None);

    doc.set_launch_options("2399830", "-NoBattlEye -NOSPLASH".into())
        .unwrap();
    let out = doc.serialize();
    assert!(out.starts_with('\u{feff}'));
    assert!(out.contains("\r\n"));

    let reparsed = VdfDoc::parse(&out).unwrap();
    assert_eq!(reparsed.get_launch_options("730"), Some("-novid \"path with spaces\""));
    assert_eq!(reparsed.get_launch_options("2399830"), Some("-NoBattlEye -NOSPLASH"));
    assert_eq!(
        reparsed.get_str(&[
            "UserLocalConfigStore",
            "Software",
            "Valve",
            "Steam",
            "apps",
            "2399830",
            "LastPlayed"
        ]),
        Some("1730000000")
    );
}

#[test]
fn vdf_rejects_corrupted_syntax() {
    assert!(VdfDoc::parse("\"Root\" { \"Unclosed\" \"val").is_err());
    assert!(VdfDoc::parse("\"Root\" { \"Key\" \"Val\" ").is_err());
    assert!(VdfDoc::parse("\"Root\" { } }").is_err());

    let mut wrong_root = VdfDoc::parse("\"SomethingElse\"\n{\n}\n").unwrap();
    assert!(wrong_root.set_launch_options("2399830", "-NoBattlEye".into()).is_err());
}

#[test]
fn launch_option_reconcile_preserves_preexisting_user_flags_and_quotes() {
    let tokens = split_launch_tokens("-d3d12 -ResX=2560 \"-log=my log.txt\" -NoBattlEye");
    assert_eq!(
        tokens,
        vec!["-d3d12", "-ResX=2560", "\"-log=my log.txt\"", "-NoBattlEye"]
    );

    let (merged, managed) =
        reconcile_launch_options("-d3d12 -NoBattlEye", &[], &["-NoBattlEye".into(), "-NOSPLASH".into()]);
    assert_eq!(merged, "-d3d12 -NoBattlEye -NOSPLASH");
    assert_eq!(managed, vec!["-NOSPLASH"]);

    let (restored, managed_after) = reconcile_launch_options(&merged, &managed, &[]);
    assert_eq!(restored, "-d3d12 -NoBattlEye");
    assert!(managed_after.is_empty());
}

#[test]
fn steam_discovery_finds_primary_and_secondary_libraries_and_legacy_vdf() {
    let fx = TempFixture::new("steam-discover", None, None);
    let libs = discover_library_folders(&fx.steam_root);
    assert_eq!(libs.len(), 2);
    assert_eq!(libs[0], fx.steam_root);
    assert_eq!(libs[1], fx.secondary_lib);

    let asa = detect_game_install(&fx.steam_root, Game::Asa).unwrap();
    assert_eq!(asa.install_dir, fx.asa_dir);
    assert_eq!(asa.build_id.as_deref(), Some("26821536"));

    let ase = detect_game_install(&fx.steam_root, Game::Ase).unwrap();
    assert_eq!(ase.install_dir, fx.ase_dir);
    assert_eq!(ase.build_id.as_deref(), Some("12345678"));

    let users = discover_localconfig_vdfs(&fx.steam_root);
    assert_eq!(users.len(), 1);
    assert_eq!(users[0].account_id, "123456789");

    let legacy_vdf = format!(
        "\"LibraryFolders\"\n{{\n\t\"TimeNextStatsReport\"\t\t\"0\"\n\t\"1\"\t\t\"{}\"\n}}\n",
        fx.secondary_lib.display().to_string().replace('\\', "\\\\")
    );
    fs::write(fx.steam_root.join("steamapps").join("libraryfolders.vdf"), legacy_vdf).unwrap();
    let legacy_libs = discover_library_folders(&fx.steam_root);
    assert_eq!(legacy_libs.len(), 2);
}

#[test]
fn asa_tiny_install_uses_separate_dir_and_leaves_existing_steam_byte_for_byte_untouched() {
    let fx = TempFixture::new("asa-separate-stream", Some("-d3d12 -ResX=1920"), None);
    let cfg = fx.cfg();
    let orig_steam_snapshot = snapshot_tree(&fx.asa_dir);
    let orig_vdf_raw = fs::read_to_string(&fx.vdf_path).unwrap();

    // 0. Initial status resolves both full Steam dir and separate default stream dir
    let st0 = inspect_status(&cfg, Game::Asa);
    assert!(st0.game_dir_valid);
    assert!(st0.stream_dir_valid);
    assert_eq!(st0.stream_dir.as_deref(), Some(fx.asa_stream_dir.as_path()));
    assert!(!st0.perf_installed);
    assert!(!st0.stream_installed);

    // 1. Install Tiny Install (Stream) ONLY -> stages inside separate folder, existing Steam copy 100% UNTOUCHED!
    let r1 = install_modules(&cfg, Game::Asa, &[PatchModule::Stream]).unwrap();
    assert!(!r1.perf_installed);
    assert!(r1.stream_installed);
    assert!(
        r1.vdfs_updated.is_empty(),
        "Tiny Install must not touch Steam localconfig.vdf"
    );
    assert_eq!(r1.stream_dir.as_deref(), Some(fx.asa_stream_dir.as_path()));
    assert_eq!(
        r1.stream_launcher_path.as_deref(),
        Some(fx.asa_stream_dir.join(STREAM_LAUNCHER_FILENAME).as_path())
    );

    // Existing Steam install + VDF must be byte-for-byte UNTOUCHED!
    assert_eq!(snapshot_tree(&fx.asa_dir), orig_steam_snapshot);
    assert_eq!(fs::read_to_string(&fx.vdf_path).unwrap(), orig_vdf_raw);
    assert!(!fx.vdf_path.with_file_name("localconfig.vdf.ark-patcher.bak").exists());

    // Verify separate stream dir contents
    let swin64 = Game::Asa.win64_dir(&fx.asa_stream_dir);
    assert!(swin64.join("VERSION.dll").exists());
    assert!(swin64.join("asa-client-stream.exe").exists());
    assert!(swin64.join(STREAM_CONFIG_FILENAME).exists());
    assert!(fx.asa_stream_dir.join(STREAM_LAUNCHER_FILENAME).exists());
    assert!(fx.asa_stream_dir.join(STREAM_RECEIPT_FILENAME).exists());
    let sc: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(swin64.join(STREAM_CONFIG_FILENAME)).unwrap()).unwrap();
    assert_eq!(sc["separate_install"], true);
    assert_eq!(sc["install_mode"], "separate");
    assert_eq!(sc["stream_enabled"], true);
    assert_eq!(sc["perf_hooks_enabled"], false);
    assert_eq!(sc["virtual_container"], "pakchunk99-Windows.ucas");
    assert!(
        !swin64.join("asa_client_prof.dll").exists(),
        "Tiny Install keeps perf hooks off (no prof payload in separate dir)"
    );
    assert!(
        !swin64.join("ark_vk_pipeline.dll").exists(),
        "ASA Tiny Install never stages the Vulkan pipeline DLL (perf hooks off)"
    );
    assert!(
        !swin64.join("ark_renderer_host.dll").exists(),
        "ASA Tiny Install never stages the renderer host DLL (perf hooks off)"
    );

    // 2. Install Performance & Bug Fixes alongside Tiny Install -> clean coexistence!
    let r2 = install_modules(&cfg, Game::Asa, &[PatchModule::Perf]).unwrap();
    assert!(r2.perf_installed);
    assert!(r2.stream_installed);
    let win64 = Game::Asa.win64_dir(&fx.asa_dir);
    assert!(win64.join("VERSION.dll").exists());
    assert!(win64.join("asa_client_prof.dll").exists());
    assert!(win64.join("ark_vk_pipeline.dll").exists());
    assert!(
        win64.join("ark_renderer_host.dll").exists(),
        "ASA Perf stages the bundled renderer host reversibly (inert in safe mode)"
    );
    assert!(win64.join(PERF_CONFIG_FILENAME).exists());
    let perf_cfg: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(win64.join(PERF_CONFIG_FILENAME)).unwrap()).unwrap();
    assert_eq!(perf_cfg["renderer"], "vulkan-1.3-real-shader");
    assert_eq!(perf_cfg["vk_pipeline_dll"], "ark_vk_pipeline.dll");
    assert_eq!(perf_cfg["renderer_host_dll"], "ark_renderer_host.dll");
    assert_eq!(perf_cfg["cutover"], false, "safe mode is the default");
    assert_eq!(perf_cfg["real_shader_cutover"], false, "safe mode is the default");
    assert!(perf_cfg["real_shader_cutover_env"].is_null());
    assert!(!win64.join("asa-client-stream.exe").exists());
    assert!(!win64.join(STREAM_CONFIG_FILENAME).exists());
    assert_eq!(
        fx.read_vdf().get_launch_options("2399830"),
        Some("-d3d12 -ResX=1920 -NoBattlEye -NOSPLASH")
    );
    assert_eq!(fx.read_vdf().get_launch_options("730"), Some("-novid -freq 240"));

    // 3. Remove Tiny Install -> separate stream dir completely deleted (0 leftovers); Perf + full Steam untouched!
    let r3 = uninstall_modules(&cfg, Game::Asa, &[PatchModule::Stream]).unwrap();
    assert!(r3.perf_installed);
    assert!(!r3.stream_installed);
    assert!(
        !fx.asa_stream_dir.exists(),
        "empty managed stream directory must be removed cleanly"
    );
    assert!(win64.join("VERSION.dll").exists());
    assert!(win64.join("asa_client_prof.dll").exists());
    assert_eq!(
        fx.read_vdf().get_launch_options("2399830"),
        Some("-d3d12 -ResX=1920 -NoBattlEye -NOSPLASH")
    );

    // 4. Remove Performance & Bug Fixes -> full Steam install matches exact original byte-for-byte snapshot!
    let r4 = uninstall_modules(&cfg, Game::Asa, &[PatchModule::Perf]).unwrap();
    assert!(!r4.perf_installed);
    assert!(!r4.stream_installed);
    assert_eq!(snapshot_tree(&fx.asa_dir), orig_steam_snapshot);
    assert_eq!(fx.read_vdf().get_launch_options("2399830"), Some("-d3d12 -ResX=1920"));
}

#[test]
fn ase_tiny_install_separate_dir_signed_payload_symbols_and_coexistence() {
    let fx = TempFixture::new("ase-separate-stream", None, Some("-nomansky -ResX=1920"));
    let mut cfg = fx.cfg();
    cfg.stream_origin_url = Some("http://10.0.0.5:8088".into());
    cfg.cache_mb = Some(4096);
    cfg.ram_mb = Some(1024);

    let orig_ase_snapshot = snapshot_tree(&fx.ase_dir);
    let orig_vdf_raw = fs::read_to_string(&fx.vdf_path).unwrap();

    // 1. Install Tiny Install (Stream) on ASE -> separate `<secondary_lib>/steamapps/common/ARK (Stream)`
    let r1 = install_modules(&cfg, Game::Ase, &[PatchModule::Stream]).unwrap();
    assert!(!r1.perf_installed);
    assert!(r1.stream_installed);
    assert_eq!(r1.stream_dir.as_deref(), Some(fx.ase_stream_dir.as_path()));
    assert!(r1.vdfs_updated.is_empty());

    // Existing full ASE Steam install + VDF MUST be byte-for-byte UNTOUCHED!
    assert_eq!(snapshot_tree(&fx.ase_dir), orig_ase_snapshot);
    assert_eq!(fs::read_to_string(&fx.vdf_path).unwrap(), orig_vdf_raw);

    // Separate ASE stream folder contains loader + signed ark-payload/ + ark_symbols.bin + ark-stream.json + launcher
    let swin64 = Game::Ase.win64_dir(&fx.ase_stream_dir);
    assert!(swin64.join("d3d11.dll").exists());
    assert!(swin64.join("ark_vk_pipeline.dll").exists());
    assert!(swin64.join("ark_symbols.bin").exists());
    assert!(swin64.join("ark-payload").join("payload-v1.dll").exists());
    assert!(swin64.join("ark-payload").join("payload-v1.manifest.json").exists());
    assert!(swin64.join("ark-payload").join("state.json").exists());
    assert!(
        !swin64.join("ark_payload.dll").exists(),
        "never stage unsigned bare ark_payload.dll"
    );
    let launcher_txt = fs::read_to_string(fx.ase_stream_dir.join(STREAM_LAUNCHER_FILENAME)).unwrap();
    assert!(launcher_txt.contains("-arkstream=http://10.0.0.5:8088"));

    let sc: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(swin64.join(STREAM_CONFIG_FILENAME)).unwrap()).unwrap();
    assert_eq!(sc["schema_version"], 1);
    assert_eq!(sc["game"], "ase");
    assert_eq!(sc["separate_install"], true);
    assert_eq!(sc["stream_enabled"], true);
    assert_eq!(sc["perf_hooks_enabled"], false);
    assert_eq!(sc["origin_url"], "http://10.0.0.5:8088");
    assert_eq!(sc["cache_mb"], 4096);
    assert_eq!(sc["ram_mb"], 1024);
    assert_eq!(sc["virtual_container"], "vfs-stream");

    // 2. Install Performance & Bug Fixes on existing ASE Steam install -> both coexist cleanly
    let r2 = install_modules(&cfg, Game::Ase, &[PatchModule::Perf]).unwrap();
    assert!(r2.perf_installed);
    assert!(r2.stream_installed);
    let win64 = Game::Ase.win64_dir(&fx.ase_dir);
    assert!(win64.join("d3d11.dll").exists());
    assert!(win64.join("ark_vk_pipeline.dll").exists());
    assert!(win64.join("ark-payload").join("payload-v1.dll").exists());
    assert!(win64.join(PERF_CONFIG_FILENAME).exists());
    assert!(!win64.join(STREAM_CONFIG_FILENAME).exists());
    assert!(!win64.join("ark_symbols.bin").exists());
    assert_eq!(
        fx.read_vdf().get_launch_options("346110"),
        Some("-nomansky -ResX=1920 -NoBattlEye")
    );

    // 3. Remove Perf -> full ASE Steam dir restored byte-for-byte; separate stream dir untouched!
    let r3 = uninstall_modules(&cfg, Game::Ase, &[PatchModule::Perf]).unwrap();
    assert!(!r3.perf_installed);
    assert!(r3.stream_installed);
    assert_eq!(snapshot_tree(&fx.ase_dir), orig_ase_snapshot);
    assert_eq!(fx.read_vdf().get_launch_options("346110"), Some("-nomansky -ResX=1920"));
    assert!(swin64.join("ark_symbols.bin").exists());
    assert!(swin64.join("ark-payload").join("payload-v1.dll").exists());

    // 4. Remove Stream -> separate stream dir deleted with 0 leftovers; full ASE Steam dir still untouched!
    let r4 = uninstall_modules(&cfg, Game::Ase, &[PatchModule::Stream]).unwrap();
    assert!(!r4.perf_installed);
    assert!(!r4.stream_installed);
    assert!(!fx.ase_stream_dir.exists());
    assert_eq!(snapshot_tree(&fx.ase_dir), orig_ase_snapshot);
}

#[test]
fn tiny_install_works_without_full_steam_game_and_preserves_user_saves_on_remove() {
    let fx = TempFixture::new("stream-no-full-game", None, None);
    let cfg = fx.cfg();

    // Install ASE Tiny Install while full game exists in secondary library
    install_modules(&cfg, Game::Ase, &[PatchModule::Stream]).unwrap();
    assert!(fx.ase_stream_dir.exists());

    // Now simulate the user uninstalling their 338 GB full Steam copy after joining a streamed server!
    fs::remove_dir_all(&fx.ase_dir).unwrap();
    fs::remove_file(fx.secondary_lib.join("steamapps").join("appmanifest_346110.acf")).unwrap();

    // Status STILL discovers the installed separate stream dir in secondary library even with full game gone!
    let st = inspect_status(&cfg, Game::Ase);
    assert!(!st.game_dir_valid);
    assert!(st.stream_dir_valid);
    assert!(st.stream_installed);
    assert_eq!(st.stream_dir.as_deref(), Some(fx.ase_stream_dir.as_path()));

    // Simulate player creating local save data inside the stream folder outside our manifest
    let user_save = fx
        .ase_stream_dir
        .join("ShooterGame")
        .join("Saved")
        .join("LocalPlayer.arkprofile");
    fs::create_dir_all(user_save.parent().unwrap()).unwrap();
    fs::write(&user_save, b"PLAYER-SAVED-PROGRESS-BYTES").unwrap();

    // Remove Tiny Install -> deletes ONLY our manifest-tracked files + receipt, PRESERVING user save!
    let rep = uninstall_modules(&cfg, Game::Ase, &[PatchModule::Stream]).unwrap();
    assert!(!rep.stream_installed);
    assert!(!fx.ase_stream_dir.join(STREAM_RECEIPT_FILENAME).exists());
    assert!(!fx.ase_stream_dir.join(STREAM_LAUNCHER_FILENAME).exists());
    assert!(!Game::Ase.win64_dir(&fx.ase_stream_dir).exists());
    assert_eq!(fs::read(&user_save).unwrap(), b"PLAYER-SAVED-PROGRESS-BYTES");

    // Fresh player with NO full ASA install at all can still install & remove ASA Tiny Install cleanly
    fs::remove_dir_all(&fx.asa_dir).unwrap();
    fs::remove_file(fx.steam_root.join("steamapps").join("appmanifest_2399830.acf")).unwrap();
    let st_fresh = inspect_status(&cfg, Game::Asa);
    assert!(!st_fresh.game_dir_valid);
    assert!(st_fresh.stream_dir_valid);
    install_modules(&cfg, Game::Asa, &[PatchModule::Stream]).unwrap();
    assert!(fx.asa_stream_dir.join(STREAM_LAUNCHER_FILENAME).exists());
    uninstall_modules(&cfg, Game::Asa, &[PatchModule::Stream]).unwrap();
    assert!(!fx.asa_stream_dir.exists());
}

#[test]
fn tiny_install_refuses_to_overlap_existing_steam_install_or_unsafe_dirs() {
    let fx = TempFixture::new("stream-safety-guards", None, None);
    let orig_asa = snapshot_tree(&fx.asa_dir);

    // 1. Refuses full Steam game folder
    let mut cfg = fx.cfg();
    cfg.stream_dir_override = Some(fx.asa_dir.clone());
    let err1 = install_modules(&cfg, Game::Asa, &[PatchModule::Stream]).unwrap_err();
    assert!(err1.contains("separate folder"));
    assert_eq!(snapshot_tree(&fx.asa_dir), orig_asa);

    // 2. Refuses subdirectory inside full Steam game folder
    cfg.stream_dir_override = Some(fx.asa_dir.join("StreamSub"));
    let err2 = install_modules(&cfg, Game::Asa, &[PatchModule::Stream]).unwrap_err();
    assert!(err2.contains("separate folder"));
    assert_eq!(snapshot_tree(&fx.asa_dir), orig_asa);

    // 3. Refuses Steam library root & steamapps\common
    cfg.stream_dir_override = Some(fx.steam_root.join("steamapps").join("common"));
    let err3 = install_modules(&cfg, Game::Asa, &[PatchModule::Stream]).unwrap_err();
    assert!(err3.contains("Steam library folder"));

    // 4. Refuses arbitrary folder containing full ARK game files even without game_dir_override
    let sneaky_dir = fx.root.join("SneakyFullCopy");
    fs::create_dir_all(sneaky_dir.join("ShooterGame").join("Content").join("Paks")).unwrap();
    fs::write(
        sneaky_dir
            .join("ShooterGame")
            .join("Content")
            .join("Paks")
            .join("pakchunk0-Windows.ucas"),
        b"FULL-GAME-UCAS",
    )
    .unwrap();
    cfg.stream_dir_override = Some(sneaky_dir);
    let err4 = install_modules(&cfg, Game::Asa, &[PatchModule::Stream]).unwrap_err();
    assert!(err4.contains("full ARK game files"));

    // 5. Refuses cross-game collision in the same custom stream folder
    let custom_dir = fx.root.join("MyCustomStream");
    cfg.stream_dir_override = Some(custom_dir.clone());
    install_modules(&cfg, Game::Asa, &[PatchModule::Stream]).unwrap();
    let err5 = install_modules(&cfg, Game::Ase, &[PatchModule::Stream]).unwrap_err();
    assert!(err5.contains("already belongs to ASA"));
    uninstall_modules(&cfg, Game::Asa, &[PatchModule::Stream]).unwrap();
    assert!(!custom_dir.exists());

    // 6. Refuses shell-metacharacter origin URLs
    cfg.stream_dir_override = Some(fx.root.join("BadUrlStream"));
    cfg.stream_origin_url = Some("http://127.0.0.1:8088&calc".into());
    let err6 = install_modules(&cfg, Game::Ase, &[PatchModule::Stream]).unwrap_err();
    assert!(err6.contains("invalid characters"));
}

#[test]
fn ase_signed_payload_fail_closed_and_missing_symbols_and_state_generation() {
    let fx = TempFixture::new("ase-contracts", None, None);
    let cfg = fx.cfg();
    let win64 = Game::Ase.win64_dir(&fx.ase_dir);
    let swin64 = Game::Ase.win64_dir(&fx.ase_stream_dir);
    let ase_payloads = fx.payload_dir.join("ase");

    // 1. Missing ark_symbols.bin -> Stream fails closed, zero files written anywhere
    let sym_bak = ase_payloads.join("ark_symbols.bin.off");
    fs::rename(ase_payloads.join("ark_symbols.bin"), &sym_bak).unwrap();
    let st_missing_sym = inspect_status(&cfg, Game::Ase);
    assert!(st_missing_sym.payloads.perf_ready);
    assert!(!st_missing_sym.payloads.stream_ready);
    assert!(st_missing_sym
        .payloads
        .missing_stream
        .iter()
        .any(|m| m == "ark_symbols.bin"));
    let err_sym = install_modules(&cfg, Game::Ase, &[PatchModule::Stream]).unwrap_err();
    assert!(err_sym.contains("ark_symbols.bin"));
    assert!(!fx.ase_stream_dir.exists());
    assert_eq!(
        list_win64_files(&win64),
        vec![
            "BattlEye",
            "ShooterGame.exe",
            "ShooterGame.pdb",
            "ShooterGameServer.exe",
            "steam_api64.dll",
        ]
    );
    fs::rename(&sym_bak, ase_payloads.join("ark_symbols.bin")).unwrap();

    // 2. Tampered signed payload DLL (doesn't match manifest sha256) -> fails closed
    fs::write(
        ase_payloads.join("ark-payload").join("payload-v1.dll"),
        b"TAMPERED-PAYLOAD-BYTES!",
    )
    .unwrap();
    let err_tamper = install_modules(&cfg, Game::Ase, &[PatchModule::Perf]).unwrap_err();
    assert!(
        err_tamper.contains("mismatch"),
        "expected manifest size/sha256 mismatch error, got: {err_tamper}"
    );
    assert_eq!(
        list_win64_files(&win64),
        vec![
            "BattlEye",
            "ShooterGame.exe",
            "ShooterGame.pdb",
            "ShooterGameServer.exe",
            "steam_api64.dll",
        ]
    );

    // 3. Valid signed payload pair WITHOUT source state.json -> patcher auto-generates ark-payload/state.json in separate stream dir and removes cleanly
    fs::remove_dir_all(ase_payloads.join("ark-payload")).unwrap();
    write_test_signed_ase_payload(&ase_payloads.join("ark-payload"), 3, b"ASE-SIGNED-PAYLOAD-V3", false);
    install_modules(&cfg, Game::Ase, &[PatchModule::Stream]).unwrap();
    assert!(swin64.join("ark-payload").join("payload-v3.dll").exists());
    assert!(swin64.join("ark-payload").join("payload-v3.manifest.json").exists());
    let gen_state: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(swin64.join("ark-payload").join("state.json")).unwrap()).unwrap();
    assert_eq!(gen_state["highest_version"], 3);
    assert_eq!(gen_state["active_version"], 3);
    uninstall_modules(&cfg, Game::Ase, &[PatchModule::Stream]).unwrap();
    assert!(!fx.ase_stream_dir.exists());
    assert_eq!(
        list_win64_files(&win64),
        vec![
            "BattlEye",
            "ShooterGame.exe",
            "ShooterGame.pdb",
            "ShooterGameServer.exe",
            "steam_api64.dll",
        ]
    );

    // 4. Online-loader fallback (no local ark-payload/ dir; d3d11.dll fetches signed payload via HTTPS)
    fs::remove_dir_all(ase_payloads.join("ark-payload")).unwrap();
    let r_online = install_modules(&cfg, Game::Ase, &[PatchModule::Perf, PatchModule::Stream]).unwrap();
    assert!(r_online.perf_installed && r_online.stream_installed);
    assert!(win64.join("d3d11.dll").exists());
    assert!(swin64.join("d3d11.dll").exists());
    assert!(swin64.join("ark_symbols.bin").exists());
    assert!(!win64.join("ark-payload").exists());
    assert!(!swin64.join("ark-payload").exists());
    uninstall_modules(&cfg, Game::Ase, &[PatchModule::Perf, PatchModule::Stream]).unwrap();
    assert!(!fx.ase_stream_dir.exists());
    assert_eq!(
        list_win64_files(&win64),
        vec![
            "BattlEye",
            "ShooterGame.exe",
            "ShooterGame.pdb",
            "ShooterGameServer.exe",
            "steam_api64.dll",
        ]
    );
}

#[test]
fn preexisting_dll_is_backed_up_and_restored_on_full_uninstall() {
    let fx = TempFixture::new("preexisting-dll", None, None);
    let cfg = fx.cfg();
    let win64 = Game::Asa.win64_dir(&fx.asa_dir);
    let user_dll = win64.join("VERSION.dll");
    fs::write(&user_dll, b"USER-CUSTOM-RESHADE-DLL").unwrap();

    install_modules(&cfg, Game::Asa, &[PatchModule::Perf]).unwrap();
    assert_eq!(fs::read(&user_dll).unwrap(), b"ASA-LOADER-BYTES-V1");
    assert!(win64.join("VERSION.dll.ark-patcher.bak").exists());

    let rep = uninstall_modules(&cfg, Game::Asa, &[PatchModule::Perf]).unwrap();
    assert_eq!(rep.files_restored, vec!["VERSION.dll"]);
    assert_eq!(fs::read(&user_dll).unwrap(), b"USER-CUSTOM-RESHADE-DLL");
    assert!(!win64.join("VERSION.dll.ark-patcher.bak").exists());
    assert!(!win64.join(RECEIPT_FILENAME).exists());
}

#[test]
fn user_added_flag_while_patched_is_preserved_on_uninstall() {
    let fx = TempFixture::new("user-flag-during-patch", Some("-d3d12"), None);
    let cfg = fx.cfg();

    install_modules(&cfg, Game::Asa, &[PatchModule::Perf]).unwrap();
    let mut doc = fx.read_vdf();
    let cur = doc.get_launch_options("2399830").unwrap().to_string();
    doc.set_launch_options("2399830", format!("{cur} -ResX=3440")).unwrap();
    fs::write(&fx.vdf_path, doc.serialize()).unwrap();

    uninstall_modules(&cfg, Game::Asa, &[PatchModule::Perf]).unwrap();
    let after = fx.read_vdf();
    assert_eq!(after.get_launch_options("2399830"), Some("-d3d12 -ResX=3440"));
}

#[test]
fn error_handling_missing_path_missing_payload_and_tampered_checksum() {
    let fx = TempFixture::new("errors", None, None);
    let mut cfg = fx.cfg();

    // 1. Missing game directory -> fails closed, zero VDF edits
    cfg.game_dir_override = Some(fx.root.join("DoesNotExist"));
    let err = install_modules(&cfg, Game::Asa, &[PatchModule::Perf]).unwrap_err();
    assert!(err.contains("does not exist"));

    // 2. Missing payload -> fails closed, zero files created in game dir
    cfg.game_dir_override = None;
    let empty_payloads = fx.root.join("empty_payloads");
    fs::create_dir_all(&empty_payloads).unwrap();
    cfg.payload_dir_override = Some(empty_payloads);
    let err2 = install_modules(&cfg, Game::Asa, &[PatchModule::Perf]).unwrap_err();
    assert!(err2.contains("Missing required ASA"));
    assert_eq!(
        list_win64_files(&Game::Asa.win64_dir(&fx.asa_dir)),
        vec!["ArkAscended.exe", "BattlEye", "RedpointEOS"]
    );

    // 3. Tampered payload violating SHA256SUMS.txt -> fails closed
    cfg.payload_dir_override = Some(fx.payload_dir.clone());
    let wrong_hash = sha256_bytes(b"DIFFERENT-BYTES");
    fs::write(
        fx.payload_dir.join("SHA256SUMS.txt"),
        format!("{wrong_hash}  asa/VERSION.dll\n"),
    )
    .unwrap();
    let err3 = install_modules(&cfg, Game::Asa, &[PatchModule::Perf]).unwrap_err();
    assert!(err3.contains("checksum mismatch"));
    assert_eq!(
        list_win64_files(&Game::Asa.win64_dir(&fx.asa_dir)),
        vec!["ArkAscended.exe", "BattlEye", "RedpointEOS"]
    );

    // 4. Corrupted receipts surface clearly in inspect_status
    fs::remove_file(fx.payload_dir.join("SHA256SUMS.txt")).unwrap();
    fs::write(PatcherReceipt::path_in_game(Game::Asa, &fx.asa_dir), "{not valid json").unwrap();
    fs::create_dir_all(&fx.asa_stream_dir).unwrap();
    fs::write(
        StreamInstallReceipt::path_in_stream_dir(&fx.asa_stream_dir),
        "{not valid json",
    )
    .unwrap();
    let st = inspect_status(&cfg, Game::Asa);
    assert!(st.integrity_warnings.iter().any(|w| w.contains("Corrupted receipt")));
    assert!(st
        .integrity_warnings
        .iter()
        .any(|w| w.contains("Corrupted stream receipt")));
}

#[test]
fn cli_parsing_and_end_to_end_json_commands() {
    let fx = TempFixture::new("cli-e2e", Some("-usecache"), None);
    let custom_stream = fx.root.join("CustomCliStream");
    let base = vec![
        "--steam-root".to_string(),
        fx.steam_root.display().to_string(),
        "--stream-dir".to_string(),
        custom_stream.display().to_string(),
        "--payload-dir".to_string(),
        fx.payload_dir.display().to_string(),
        "--simulate-steam-stopped".to_string(),
    ];

    let mut args_install = vec![
        "--cli".into(),
        "install".into(),
        "--game".into(),
        "asa".into(),
        "--all".into(),
        "--json".into(),
    ];
    args_install.extend(base.clone());
    let mode = parse_args(&args_install).unwrap();
    let LaunchMode::Cli(cmd) = mode else {
        panic!("expected CLI mode");
    };
    assert_eq!(
        cmd.action,
        CliAction::Install(vec![PatchModule::Perf, PatchModule::Stream])
    );
    let out = run_cli(&cmd).unwrap();
    let parsed: serde_json::Value = serde_json::from_str(&out).unwrap();
    assert_eq!(parsed["perf_installed"], true);
    assert_eq!(parsed["stream_installed"], true);
    assert!(custom_stream.join(STREAM_LAUNCHER_FILENAME).exists());

    // Status command
    let mut args_status = vec!["status".into(), "--game".into(), "asa".into(), "--json".into()];
    args_status.extend(base.clone());
    let LaunchMode::Cli(st_cmd) = parse_args(&args_status).unwrap() else {
        panic!("expected CLI status");
    };
    let st_json: serde_json::Value = serde_json::from_str(&run_cli(&st_cmd).unwrap()).unwrap();
    assert_eq!(st_json["perf_installed"], true);
    assert_eq!(st_json["stream_installed"], true);
    assert_eq!(
        st_json["steam_users"][0]["launch_options"],
        "-usecache -NoBattlEye -NOSPLASH"
    );

    // Uninstall all
    let mut args_un = vec![
        "uninstall".into(),
        "--game".into(),
        "asa".into(),
        "--all".into(),
        "--json".into(),
    ];
    args_un.extend(base);
    let LaunchMode::Cli(un_cmd) = parse_args(&args_un).unwrap() else {
        panic!("expected CLI uninstall");
    };
    let un_json: serde_json::Value = serde_json::from_str(&run_cli(&un_cmd).unwrap()).unwrap();
    assert_eq!(un_json["perf_installed"], false);
    assert_eq!(un_json["stream_installed"], false);
    assert!(!custom_stream.exists());
    assert_eq!(un_json["current_launch_options"][0]["launch_options"], "-usecache");

    // Default (no subcommand) enters GUI mode
    let gui_mode = parse_args(&["--game".into(), "ase".into()]).unwrap();
    assert!(matches!(gui_mode, LaunchMode::Gui(g) if g.initial_game == Game::Ase));

    // Missing module flags on install errors cleanly
    assert!(parse_args(&["install".into(), "--game".into(), "asa".into()]).is_err());
}

#[test]
fn multi_account_steam_userdata_and_missing_app_section_creation() {
    let fx = TempFixture::new("multi-user", Some("-usecache"), None);
    let cfg_dir_2 = fx.steam_root.join("userdata").join("987654321").join("config");
    fs::create_dir_all(&cfg_dir_2).unwrap();
    let vdf2_path = cfg_dir_2.join("localconfig.vdf");
    fs::write(
        &vdf2_path,
        "\"UserLocalConfigStore\"\n{\n\t\"Software\"\n\t{\n\t\t\"Valve\"\n\t\t{\n\t\t\t\"Steam\"\n\t\t\t{\n\t\t\t\t\"apps\"\n\t\t\t\t{\n\t\t\t\t\t\"570\"\n\t\t\t\t\t{\n\t\t\t\t\t\t\"LastPlayed\"\t\t\"1700000000\"\n\t\t\t\t\t}\n\t\t\t\t}\n\t\t\t}\n\t\t}\n\t}\n}\n",
    )
    .unwrap();

    let cfg = fx.cfg();
    let rep = install_modules(&cfg, Game::Asa, &[PatchModule::Perf]).unwrap();
    assert_eq!(rep.vdfs_updated.len(), 2);

    let doc1 = fx.read_vdf();
    let doc2 = VdfDoc::parse(&fs::read_to_string(&vdf2_path).unwrap()).unwrap();
    assert_eq!(
        doc1.get_launch_options("2399830"),
        Some("-usecache -NoBattlEye -NOSPLASH")
    );
    assert_eq!(doc2.get_launch_options("2399830"), Some("-NoBattlEye -NOSPLASH"));
    assert_eq!(
        doc2.get_str(&[
            "UserLocalConfigStore",
            "Software",
            "Valve",
            "Steam",
            "apps",
            "570",
            "LastPlayed"
        ]),
        Some("1700000000")
    );

    uninstall_modules(&cfg, Game::Asa, &[PatchModule::Perf]).unwrap();
    let doc1_after = fx.read_vdf();
    let doc2_after = VdfDoc::parse(&fs::read_to_string(&vdf2_path).unwrap()).unwrap();
    assert_eq!(doc1_after.get_launch_options("2399830"), Some("-usecache"));
    assert_eq!(doc2_after.get_launch_options("2399830"), None);
}

#[test]
fn idempotent_reinstall_does_not_duplicate_flags_or_rewrite_unchanged_files() {
    let fx = TempFixture::new("idempotent", Some("-d3d12"), None);
    let cfg = fx.cfg();

    let r1 = install_modules(&cfg, Game::Asa, &[PatchModule::Perf, PatchModule::Stream]).unwrap();
    assert!(!r1.files_written.is_empty());
    assert_eq!(r1.vdfs_updated.len(), 1);

    let r2 = install_modules(&cfg, Game::Asa, &[PatchModule::Perf, PatchModule::Stream]).unwrap();
    assert!(r2.files_written.is_empty(), "unchanged files should not be rewritten");
    assert!(r2.vdfs_updated.is_empty(), "unchanged VDF should not be rewritten");
    assert_eq!(
        fx.read_vdf().get_launch_options("2399830"),
        Some("-d3d12 -NoBattlEye -NOSPLASH")
    );
}

#[test]
fn integrity_check_detects_missing_or_tampered_installed_files() {
    let fx = TempFixture::new("integrity", None, None);
    let cfg = fx.cfg();
    let win64 = Game::Asa.win64_dir(&fx.asa_dir);
    let swin64 = Game::Asa.win64_dir(&fx.asa_stream_dir);

    install_modules(&cfg, Game::Asa, &[PatchModule::Perf, PatchModule::Stream]).unwrap();
    let st_ok = inspect_status(&cfg, Game::Asa);
    assert!(st_ok.integrity_warnings.is_empty());

    // Tamper with installed Perf payload + Stream config, delete Perf config + Stream launcher
    fs::write(win64.join("asa_client_prof.dll"), b"CORRUPTED").unwrap();
    fs::remove_file(win64.join(PERF_CONFIG_FILENAME)).unwrap();
    fs::write(swin64.join(STREAM_CONFIG_FILENAME), b"TAMPERED").unwrap();
    fs::remove_file(fx.asa_stream_dir.join(STREAM_LAUNCHER_FILENAME)).unwrap();

    let st_bad = inspect_status(&cfg, Game::Asa);
    assert!(st_bad
        .integrity_warnings
        .iter()
        .any(|w| w.contains("Modified on disk") && w.contains("asa_client_prof.dll")));
    assert!(st_bad
        .integrity_warnings
        .iter()
        .any(|w| w.contains("Missing managed file") && w.contains(PERF_CONFIG_FILENAME)));
    assert!(st_bad
        .integrity_warnings
        .iter()
        .any(|w| w.contains("Modified stream file") && w.contains(STREAM_CONFIG_FILENAME)));
    assert!(st_bad
        .integrity_warnings
        .iter()
        .any(|w| w.contains("Missing stream file") && w.contains(STREAM_LAUNCHER_FILENAME)));
}

#[test]
fn steam_running_warning_surfaces_on_perf_vdf_changes_but_not_separate_stream() {
    let fx = TempFixture::new("steam-running-warn", None, None);
    let mut cfg = fx.cfg();
    cfg.steam_running_override = Some(true);

    let st = inspect_status(&cfg, Game::Asa);
    assert!(st.steam_running);

    // Tiny Install never edits Steam VDF -> no Steam restart required!
    let r_stream = install_modules(&cfg, Game::Asa, &[PatchModule::Stream]).unwrap();
    assert!(!r_stream.steam_running_warning);

    // Performance & Bug Fixes edits Steam VDF -> warns when Steam is running
    let r_in = install_modules(&cfg, Game::Asa, &[PatchModule::Perf]).unwrap();
    assert!(r_in.steam_running_warning);

    let r_out = uninstall_modules(&cfg, Game::Asa, &[PatchModule::Perf]).unwrap();
    assert!(r_out.steam_running_warning);
}
