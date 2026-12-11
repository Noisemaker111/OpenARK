#![allow(dead_code)]
#![allow(unused_imports)]

// patcher_tests.rs — Comprehensive offline test suite proving:
// - Separate-directory Tiny Install leaves existing Steam installs & localconfig.vdf 100% byte-for-byte untouched
// - Performance & Bug Fixes works independently on existing Steam install and coexists cleanly with Tiny Install
// - Tiny Install Remove deletes ONLY managed files / empty stream dir and preserves user saves outside manifest
// - Fail-closed safety guards against overlapping Steam dirs, tampered checksums/manifests, and invalid URLs
// - VDF round-trip, Steam library discovery, preexisting DLL backup/restore, and CLI parsing.

pub(crate) use ark_patcher::bootstrap::{
    format_compact_size, StreamBootstrap, StreamCoreDecision, ASA_DEFAULT_VIRTUAL_CONTAINERS, STREAM_MANIFEST_FILENAME,
};
pub(crate) use ark_patcher::cli::{parse_args, run_cli, CliAction, LaunchMode};
pub(crate) use ark_patcher::game::{Game, PatchModule, STREAM_LAUNCHER_FILENAME};
pub(crate) use ark_patcher::manifest::{
    sha256_bytes, sha256_file, PatcherReceipt, StreamInstallReceipt, RECEIPT_FILENAME, STREAM_RECEIPT_FILENAME,
};
pub(crate) use ark_patcher::patcher::{
    inspect_status, install_modules, uninstall_modules, PatcherConfig, PERF_CONFIG_FILENAME, STREAM_CONFIG_FILENAME,
};
pub(crate) use ark_patcher::steam::{detect_game_install, discover_library_folders, discover_localconfig_vdfs};
pub(crate) use ark_patcher::vdf::{reconcile_launch_options, split_launch_tokens, VdfDoc};
pub(crate) use std::collections::BTreeMap;
pub(crate) use std::fs;
pub(crate) use std::path::{Path, PathBuf};
pub(crate) use std::sync::atomic::{AtomicU64, Ordering};

pub(crate) static TEST_COUNTER: AtomicU64 = AtomicU64::new(1);

pub(crate) struct TempFixture {
    pub(crate) root: PathBuf,
    pub(crate) steam_root: PathBuf,
    pub(crate) secondary_lib: PathBuf,
    pub(crate) asa_dir: PathBuf,
    pub(crate) ase_dir: PathBuf,
    pub(crate) asa_stream_dir: PathBuf,
    pub(crate) ase_stream_dir: PathBuf,
    pub(crate) payload_dir: PathBuf,
    pub(crate) vdf_path: PathBuf,
}

impl TempFixture {
    pub(crate) fn new(name: &str, asa_initial_launch: Option<&str>, ase_initial_launch: Option<&str>) -> Self {
        let id = TEST_COUNTER.fetch_add(1, Ordering::Relaxed);
        let root = std::env::temp_dir().join(format!("ark-patcher-test-{name}-{}-{id}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let steam_root = root.join("Steam");
        let secondary_lib = root.join("D_SteamLibrary");
        let asa_dir = steam_root
            .join("steamapps")
            .join("common")
            .join("ARK Survival Ascended");
        let ase_dir = secondary_lib.join("steamapps").join("common").join("ARK");
        let asa_stream_dir = steam_root
            .join("steamapps")
            .join("common")
            .join("ARK Survival Ascended (Stream)");
        let ase_stream_dir = secondary_lib.join("steamapps").join("common").join("ARK (Stream)");
        let payload_dir = root.join("payloads");

        // Create realistic fake ASA Steam directory (minimal core + virtualized .ucas/.pak + excluded bloat, zero real game data)
        fs::create_dir_all(Game::Asa.win64_dir(&asa_dir)).unwrap();
        fs::write(Game::Asa.exe_path(&asa_dir), b"DUMMY-ASA-EXE").unwrap();
        fs::create_dir_all(Game::Asa.win64_dir(&asa_dir).join("RedpointEOS")).unwrap();
        fs::write(
            Game::Asa
                .win64_dir(&asa_dir)
                .join("RedpointEOS")
                .join("EOSSDK-Win64-Shipping.dll"),
            b"DUMMY-EOS-DLL",
        )
        .unwrap();
        fs::create_dir_all(Game::Asa.win64_dir(&asa_dir).join("BattlEye")).unwrap();
        fs::write(
            Game::Asa.win64_dir(&asa_dir).join("BattlEye").join("BEService_x64.exe"),
            b"DUMMY-BATTLEYE-EXCLUDED",
        )
        .unwrap();
        fs::create_dir_all(
            asa_dir
                .join("Engine")
                .join("Plugins")
                .join("Runtime")
                .join("Nvidia")
                .join("DLSS"),
        )
        .unwrap();
        fs::write(
            asa_dir
                .join("Engine")
                .join("Plugins")
                .join("Runtime")
                .join("Nvidia")
                .join("DLSS")
                .join("nvngx_dlss.dll"),
            b"DUMMY-DLSS-DLL",
        )
        .unwrap();
        fs::create_dir_all(asa_dir.join("Engine").join("Binaries").join("Win64")).unwrap();
        fs::write(
            asa_dir
                .join("Engine")
                .join("Binaries")
                .join("Win64")
                .join("CrashReportClient.exe"),
            b"DUMMY-CRASH-REPORTER-EXCLUDED",
        )
        .unwrap();
        fs::create_dir_all(asa_dir.join("ShooterGame").join("Config")).unwrap();
        fs::write(
            asa_dir.join("ShooterGame").join("Config").join("DefaultEngine.ini"),
            b"[Core.System]\n",
        )
        .unwrap();
        let asa_paks = asa_dir.join("ShooterGame").join("Content").join("Paks");
        fs::create_dir_all(&asa_paks).unwrap();
        fs::write(asa_paks.join("global.ucas"), b"DUMMY-GLOBAL-UCAS-4MB").unwrap();
        fs::write(asa_paks.join("global.utoc"), b"DUMMY-GLOBAL-UTOC").unwrap();
        fs::write(asa_paks.join("pakchunk0-Windows.utoc"), b"DUMMY-PAK0-UTOC").unwrap();
        fs::write(asa_paks.join("pakchunk98-Windows.utoc"), b"DUMMY-PAK98-UTOC").unwrap();
        fs::write(asa_paks.join("pakchunk99-Windows.utoc"), b"DUMMY-PAK99-UTOC").unwrap();
        write_test_header_sidecar(&asa_paks, "pakchunk0-Windows", b"PAK0-HEADER-BLOCK-DATA");
        write_test_header_sidecar(&asa_paks, "pakchunk99-Windows", b"PAK99-HEADER-BLOCK-DATA");
        // Multi-GiB virtualized containers that MUST NEVER be copied into `<Game> (Stream)`
        fs::write(asa_paks.join("pakchunk0-Windows.ucas"), b"DUMMY-ASA-PAK0-UCAS-23GB").unwrap();
        fs::write(
            asa_paks.join("pakchunk0optional-Windows.ucas"),
            b"DUMMY-ASA-PAK0OPT-UCAS-568MB",
        )
        .unwrap();
        fs::write(asa_paks.join("pakchunk98-Windows.ucas"), b"DUMMY-ASA-PAK98-UCAS-28MB").unwrap();
        fs::write(asa_paks.join("pakchunk99-Windows.ucas"), b"DUMMY-ASA-PAK99-UCAS-55GB").unwrap();
        fs::write(asa_paks.join("pakchunk0-Windows.pak"), b"DUMMY-ASA-PAK-1509MB").unwrap();
        // Excluded build manifest & runtime movie cache
        fs::write(asa_dir.join("Manifest_UFSFiles_Win64.txt"), b"DUMMY-MANIFEST-34MB").unwrap();
        fs::create_dir_all(asa_dir.join("ShooterGame").join("Saved").join("Cache").join("Movies")).unwrap();
        fs::write(
            asa_dir
                .join("ShooterGame")
                .join("Saved")
                .join("Cache")
                .join("Movies")
                .join("ModSpot99.bk2"),
            b"DUMMY-MODSPOT-MOVIE-82MB",
        )
        .unwrap();
        fs::write(
            asa_dir.join("ShooterGame").join("Saved").join("LocalPlayer.arkprofile"),
            b"DUMMY-USER-SAVE",
        )
        .unwrap();

        // Create realistic fake ASE Steam directory (minimal core + streamable SeekFreeContent/.pak + dead .pdb/.sm4)
        fs::create_dir_all(Game::Ase.win64_dir(&ase_dir)).unwrap();
        fs::write(Game::Ase.exe_path(&ase_dir), b"DUMMY-ASE-EXE").unwrap();
        fs::write(
            Game::Ase.win64_dir(&ase_dir).join("steam_api64.dll"),
            b"DUMMY-STEAM-API-DLL",
        )
        .unwrap();
        fs::write(
            Game::Ase.win64_dir(&ase_dir).join("ShooterGame.pdb"),
            b"DUMMY-ASE-PDB-336MB-EXCLUDED",
        )
        .unwrap();
        fs::write(
            Game::Ase.win64_dir(&ase_dir).join("ShooterGameServer.exe"),
            b"DUMMY-ASE-SERVER-EXCLUDED",
        )
        .unwrap();
        fs::create_dir_all(Game::Ase.win64_dir(&ase_dir).join("BattlEye")).unwrap();
        fs::write(
            Game::Ase.win64_dir(&ase_dir).join("BattlEye").join("BEService_x64.exe"),
            b"DUMMY-ASE-BE-EXCLUDED",
        )
        .unwrap();
        fs::create_dir_all(ase_dir.join("Engine").join("Config")).unwrap();
        fs::write(
            ase_dir.join("Engine").join("Config").join("BaseEngine.ini"),
            b"[Engine.Engine]\n",
        )
        .unwrap();
        fs::create_dir_all(ase_dir.join("ShooterGame").join("Config")).unwrap();
        fs::write(
            ase_dir.join("ShooterGame").join("Config").join("DefaultEngine.ini"),
            b"[ShooterGame]\n",
        )
        .unwrap();
        fs::write(ase_dir.join("PackageInfo.bin"), b"DUMMY-PKG-INFO").unwrap();
        fs::create_dir_all(ase_dir.join("ShooterGame").join("Content").join("Splash")).unwrap();
        fs::write(
            ase_dir.join("ShooterGame").join("Content").join("Cookinfo.bin"),
            b"DUMMY-COOKINFO",
        )
        .unwrap();
        fs::write(
            ase_dir
                .join("ShooterGame")
                .join("Content")
                .join("Splash")
                .join("Splash.bmp"),
            b"DUMMY-SPLASH",
        )
        .unwrap();
        fs::create_dir_all(ase_dir.join("ShooterGame").join("Content").join("Paks")).unwrap();
        fs::write(
            ase_dir
                .join("ShooterGame")
                .join("Content")
                .join("Paks")
                .join("ShooterGame-WindowsNoEditor.pak"),
            b"DUMMY-ASE-PAK-338GB",
        )
        .unwrap();
        fs::create_dir_all(
            ase_dir
                .join("ShooterGame")
                .join("SeekFreeContent")
                .join("Maps")
                .join("TheIslandSubMaps"),
        )
        .unwrap();
        fs::write(
            ase_dir
                .join("ShooterGame")
                .join("SeekFreeContent")
                .join("Maps")
                .join("TheIslandSubMaps")
                .join("TheIsland.umap"),
            b"DUMMY-ISLAND-MAP-STREAMED",
        )
        .unwrap();
        fs::write(
            ase_dir
                .join("ShooterGame")
                .join("SeekFreeContent")
                .join("Maps")
                .join("TheIslandSubMaps")
                .join("TheIsland.sm4"),
            b"DUMMY-DEAD-SM4-SHADER",
        )
        .unwrap();
        fs::create_dir_all(ase_dir.join("ShooterGame").join("Content").join("Movies")).unwrap();
        fs::write(
            ase_dir
                .join("ShooterGame")
                .join("Content")
                .join("Movies")
                .join("Intro.bk2"),
            b"DUMMY-ASE-MOVIE-EXCLUDED",
        )
        .unwrap();
        fs::create_dir_all(ase_dir.join("ShooterGame").join("Saved")).unwrap();
        fs::write(
            ase_dir.join("ShooterGame").join("Saved").join("LocalPlayer.arkprofile"),
            b"DUMMY-ASE-SAVE",
        )
        .unwrap();

        // Create libraryfolders.vdf pointing to both Steam root and secondary_lib
        let lib_vdf = format!(
            "\"libraryfolders\"\r\n{{\r\n\t\"0\"\r\n\t{{\r\n\t\t\"path\"\t\t\"{}\"\r\n\t\t\"apps\"\r\n\t\t{{\r\n\t\t\t\"2399830\"\t\t\"228000000000\"\r\n\t\t}}\r\n\t}}\r\n\t\"1\"\r\n\t{{\r\n\t\t\"path\"\t\t\"{}\"\r\n\t\t\"apps\"\r\n\t\t{{\r\n\t\t\t\"346110\"\t\t\"363000000000\"\r\n\t\t}}\r\n\t}}\r\n}}\r\n",
            steam_root.display().to_string().replace('\\', "\\\\"),
            secondary_lib.display().to_string().replace('\\', "\\\\"),
        );
        fs::create_dir_all(steam_root.join("steamapps")).unwrap();
        fs::write(steam_root.join("steamapps").join("libraryfolders.vdf"), lib_vdf).unwrap();

        // Create appmanifest_2399830.acf (ASA) and appmanifest_346110.acf (ASE)
        let asa_acf = "\"AppState\"\n{\n\t\"appid\"\t\t\"2399830\"\n\t\"name\"\t\t\"ARK: Survival Ascended\"\n\t\"installdir\"\t\t\"ARK Survival Ascended\"\n\t\"SizeOnDisk\"\t\t\"228170137600\"\n\t\"buildid\"\t\t\"26821536\"\n}\n";
        fs::write(steam_root.join("steamapps").join("appmanifest_2399830.acf"), asa_acf).unwrap();

        let ase_acf = "\"AppState\"\n{\n\t\"appid\"\t\t\"346110\"\n\t\"name\"\t\t\"ARK: Survival Evolved\"\n\t\"installdir\"\t\t\"ARK\"\n\t\"SizeOnDisk\"\t\t\"363461615616\"\n\t\"buildid\"\t\t\"12345678\"\n}\n";
        fs::create_dir_all(secondary_lib.join("steamapps")).unwrap();
        fs::write(secondary_lib.join("steamapps").join("appmanifest_346110.acf"), ase_acf).unwrap();

        // Create realistic userdata/<id>/config/localconfig.vdf with unrelated apps + optional ASA/ASE LaunchOptions
        let asa_launch_line = asa_initial_launch
            .map(|s| format!("\t\t\t\t\t\t\"LaunchOptions\"\t\t\"{}\"\r\n", s.replace('"', "\\\"")))
            .unwrap_or_default();
        let ase_launch_line = ase_initial_launch
            .map(|s| format!("\t\t\t\t\t\t\"LaunchOptions\"\t\t\"{}\"\r\n", s.replace('"', "\\\"")))
            .unwrap_or_default();
        let vdf = format!(
            "\"UserLocalConfigStore\"\r\n{{\r\n\t\"Software\"\r\n\t{{\r\n\t\t\"Valve\"\r\n\t\t{{\r\n\t\t\t\"Steam\"\r\n\t\t\t{{\r\n\t\t\t\t\"apps\"\r\n\t\t\t\t{{\r\n\t\t\t\t\t\"730\"\r\n\t\t\t\t\t{{\r\n\t\t\t\t\t\t\"LastPlayed\"\t\t\"1700000000\"\r\n\t\t\t\t\t\t\"LaunchOptions\"\t\t\"-novid -freq 240\"\r\n\t\t\t\t\t}}\r\n\t\t\t\t\t\"2399830\"\r\n\t\t\t\t\t{{\r\n\t\t\t\t\t\t\"LastPlayed\"\t\t\"1730000000\"\r\n{asa_launch_line}\t\t\t\t\t}}\r\n\t\t\t\t\t\"346110\"\r\n\t\t\t\t\t{{\r\n\t\t\t\t\t\t\"LastPlayed\"\t\t\"1720000000\"\r\n{ase_launch_line}\t\t\t\t\t}}\r\n\t\t\t\t}}\r\n\t\t\t}}\r\n\t\t}}\r\n\t}}\r\n\t\"Friends\"\r\n\t{{\r\n\t\t\"PersonaName\"\t\t\"TestPlayer\"\r\n\t}}\r\n}}\r\n"
        );
        let cfg_dir = steam_root.join("userdata").join("123456789").join("config");
        fs::create_dir_all(&cfg_dir).unwrap();
        let vdf_path = cfg_dir.join("localconfig.vdf");
        fs::write(&vdf_path, vdf).unwrap();

        // Create fake payload artifacts
        fs::create_dir_all(payload_dir.join("asa")).unwrap();
        fs::create_dir_all(payload_dir.join("ase")).unwrap();
        fs::write(payload_dir.join("asa").join("VERSION.dll"), b"ASA-LOADER-BYTES-V1").unwrap();
        fs::write(
            payload_dir.join("asa").join("asa_client_prof.dll"),
            b"ASA-PERF-PAYLOAD-V1",
        )
        .unwrap();
        fs::write(
            payload_dir.join("asa").join("asa-client-stream.exe"),
            b"ASA-STREAM-SIDECAR-V1",
        )
        .unwrap();
        fs::write(
            payload_dir.join("asa").join("ark_vk_pipeline.dll"),
            b"ASA-VK-PIPELINE-V1",
        )
        .unwrap();
        fs::write(
            payload_dir.join("asa").join("ark_renderer_host.dll"),
            b"ASA-RENDERER-HOST-V1",
        )
        .unwrap();
        fs::write(payload_dir.join("ase").join("d3d11.dll"), b"ASE-LOADER-BYTES-V1").unwrap();
        fs::write(
            payload_dir.join("ase").join("ark_vk_pipeline.dll"),
            b"ASE-VK-PIPELINE-V1",
        )
        .unwrap();
        fs::write(
            payload_dir.join("ase").join("ark_symbols.bin"),
            b"ARKSYMV1-TEST-COMPACT-SYMBOLS",
        )
        .unwrap();
        write_test_signed_ase_payload(
            &payload_dir.join("ase").join("ark-payload"),
            1,
            b"ASE-SIGNED-PAYLOAD-V1",
            true,
        );

        Self {
            root,
            steam_root,
            secondary_lib,
            asa_dir,
            ase_dir,
            asa_stream_dir,
            ase_stream_dir,
            payload_dir,
            vdf_path,
        }
    }

    pub(crate) fn cfg(&self) -> PatcherConfig {
        PatcherConfig {
            steam_root_override: Some(self.steam_root.clone()),
            game_dir_override: None,
            stream_dir_override: None,
            payload_dir_override: Some(self.payload_dir.clone()),
            stream_origin_url: None,
            cache_mb: None,
            ram_mb: None,
            steam_running_override: Some(false),
            real_shader_cutover: false,
            cutover: false,
        }
    }

    pub(crate) fn read_vdf(&self) -> VdfDoc {
        VdfDoc::parse(&fs::read_to_string(&self.vdf_path).unwrap()).unwrap()
    }
}

impl Drop for TempFixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

/// Recursive byte-for-byte SHA-256 snapshot of a directory tree.
pub(crate) fn snapshot_tree(root: &Path) -> BTreeMap<String, String> {
    fn walk(base: &Path, dir: &Path, out: &mut BTreeMap<String, String>) {
        if !dir.exists() {
            return;
        }
        for ent in fs::read_dir(dir).unwrap().flatten() {
            let p = ent.path();
            if p.is_dir() {
                walk(base, &p, out);
            } else if p.is_file() {
                let rel = p.strip_prefix(base).unwrap().to_string_lossy().replace('\\', "/");
                let (hash, _) = sha256_file(&p).unwrap();
                out.insert(rel, hash);
            }
        }
    }
    let mut map = BTreeMap::new();
    walk(root, root, &mut map);
    map
}

pub(crate) fn write_test_header_sidecar(paks_dir: &Path, container: &str, block_bytes: &[u8]) {
    fs::create_dir_all(paks_dir).unwrap();
    let sha = sha256_bytes(block_bytes);
    let manifest = serde_json::json!({
        "version": 1,
        "container": container,
        "entries": [
            {
                "blockIdx": 0,
                "offset": 0,
                "compressedSize": block_bytes.len() as u32,
                "binOffset": 0,
                "sha256": sha,
            }
        ]
    });
    fs::write(paks_dir.join(format!("{container}.header-blocks.bin")), block_bytes).unwrap();
    fs::write(
        paks_dir.join(format!("{container}.header-blocks.json")),
        format!("{}\n", serde_json::to_string_pretty(&manifest).unwrap()),
    )
    .unwrap();
}

pub(crate) fn write_test_signed_ase_payload(dir: &Path, version: u64, dll_bytes: &[u8], with_state: bool) {
    fs::create_dir_all(dir).unwrap();
    let sha = sha256_bytes(dll_bytes);
    let sig = "ab".repeat(64);
    let manifest = serde_json::json!({
        "version": version,
        "sha256": sha,
        "size": dll_bytes.len() as u64,
        "abi": 1,
        "min_loader": 1,
        "built_at": 1796900000u64,
        "note": format!("test-signed-v{version}"),
        "sig": sig,
        "url": format!("/api/client/payload/v/{version}/dll"),
    });
    fs::write(dir.join(format!("payload-v{version}.dll")), dll_bytes).unwrap();
    fs::write(
        dir.join(format!("payload-v{version}.manifest.json")),
        format!("{}\n", serde_json::to_string(&manifest).unwrap()),
    )
    .unwrap();
    if with_state {
        fs::write(
            dir.join("state.json"),
            format!(
                "{{\"highest_version\":{version},\"active_version\":{version},\"prev_version\":0,\"pending_probe\":0,\"failed_versions\":[]}}\n"
            ),
        )
        .unwrap();
    }
}

pub(crate) fn list_win64_files(dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = fs::read_dir(dir)
        .unwrap()
        .flatten()
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    names
}
