// patcher_tests.rs — Comprehensive offline test suite proving:
// - Separate-directory Tiny Install leaves existing Steam installs & localconfig.vdf 100% byte-for-byte untouched
// - Performance & Bug Fixes works independently on existing Steam install and coexists cleanly with Tiny Install
// - Tiny Install Remove deletes ONLY managed files / empty stream dir and preserves user saves outside manifest
// - Fail-closed safety guards against overlapping Steam dirs, tampered checksums/manifests, and invalid URLs
// - VDF round-trip, Steam library discovery, preexisting DLL backup/restore, and CLI parsing.

use ark_patcher::bootstrap::{
    ASA_DEFAULT_VIRTUAL_CONTAINERS, STREAM_MANIFEST_FILENAME, StreamBootstrap, StreamCoreDecision,
    format_compact_size,
};
use ark_patcher::cli::{CliAction, LaunchMode, parse_args, run_cli};
use ark_patcher::game::{Game, PatchModule, STREAM_LAUNCHER_FILENAME};
use ark_patcher::manifest::{
    PatcherReceipt, RECEIPT_FILENAME, STREAM_RECEIPT_FILENAME, StreamInstallReceipt, sha256_bytes,
    sha256_file,
};
use ark_patcher::patcher::{
    PERF_CONFIG_FILENAME, PatcherConfig, STREAM_CONFIG_FILENAME, inspect_status, install_modules,
    uninstall_modules,
};
use ark_patcher::steam::{detect_game_install, discover_library_folders, discover_localconfig_vdfs};
use ark_patcher::vdf::{VdfDoc, reconcile_launch_options, split_launch_tokens};
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

static TEST_COUNTER: AtomicU64 = AtomicU64::new(1);

struct TempFixture {
    root: PathBuf,
    steam_root: PathBuf,
    secondary_lib: PathBuf,
    asa_dir: PathBuf,
    ase_dir: PathBuf,
    asa_stream_dir: PathBuf,
    ase_stream_dir: PathBuf,
    payload_dir: PathBuf,
    vdf_path: PathBuf,
}

impl TempFixture {
    fn new(name: &str, asa_initial_launch: Option<&str>, ase_initial_launch: Option<&str>) -> Self {
        let id = TEST_COUNTER.fetch_add(1, Ordering::Relaxed);
        let root = std::env::temp_dir().join(format!(
            "ark-patcher-test-{name}-{}-{id}",
            std::process::id()
        ));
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
        let ase_stream_dir = secondary_lib
            .join("steamapps")
            .join("common")
            .join("ARK (Stream)");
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
            Game::Asa
                .win64_dir(&asa_dir)
                .join("BattlEye")
                .join("BEService_x64.exe"),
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
            asa_dir
                .join("ShooterGame")
                .join("Config")
                .join("DefaultEngine.ini"),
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
        fs::write(
            asa_dir.join("Manifest_UFSFiles_Win64.txt"),
            b"DUMMY-MANIFEST-34MB",
        )
        .unwrap();
        fs::create_dir_all(asa_dir.join("ShooterGame").join("Saved").join("Cache").join("Movies"))
            .unwrap();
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
            Game::Ase
                .win64_dir(&ase_dir)
                .join("BattlEye")
                .join("BEService_x64.exe"),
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
            ase_dir
                .join("ShooterGame")
                .join("Config")
                .join("DefaultEngine.ini"),
            b"[ShooterGame]\n",
        )
        .unwrap();
        fs::write(ase_dir.join("PackageInfo.bin"), b"DUMMY-PKG-INFO").unwrap();
        fs::create_dir_all(ase_dir.join("ShooterGame").join("Content").join("Splash")).unwrap();
        fs::write(
            ase_dir
                .join("ShooterGame")
                .join("Content")
                .join("Cookinfo.bin"),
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
            ase_dir
                .join("ShooterGame")
                .join("Saved")
                .join("LocalPlayer.arkprofile"),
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
        fs::write(
            secondary_lib.join("steamapps").join("appmanifest_346110.acf"),
            ase_acf,
        )
        .unwrap();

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

    fn cfg(&self) -> PatcherConfig {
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

    fn read_vdf(&self) -> VdfDoc {
        VdfDoc::parse(&fs::read_to_string(&self.vdf_path).unwrap()).unwrap()
    }
}

impl Drop for TempFixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

/// Recursive byte-for-byte SHA-256 snapshot of a directory tree.
fn snapshot_tree(root: &Path) -> BTreeMap<String, String> {
    fn walk(base: &Path, dir: &Path, out: &mut BTreeMap<String, String>) {
        if !dir.exists() {
            return;
        }
        for ent in fs::read_dir(dir).unwrap().flatten() {
            let p = ent.path();
            if p.is_dir() {
                walk(base, &p, out);
            } else if p.is_file() {
                let rel = p
                    .strip_prefix(base)
                    .unwrap()
                    .to_string_lossy()
                    .replace('\\', "/");
                let (hash, _) = sha256_file(&p).unwrap();
                out.insert(rel, hash);
            }
        }
    }
    let mut map = BTreeMap::new();
    walk(root, root, &mut map);
    map
}

fn write_test_header_sidecar(paks_dir: &Path, container: &str, block_bytes: &[u8]) {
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

fn write_test_signed_ase_payload(dir: &Path, version: u64, dll_bytes: &[u8], with_state: bool) {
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

fn list_win64_files(dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = fs::read_dir(dir)
        .unwrap()
        .flatten()
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    names
}

#[test]
fn vdf_roundtrip_preserves_unrelated_apps_and_crlf() {
    let raw = "\u{feff}\"UserLocalConfigStore\"\r\n{\r\n\t// comment\r\n\t\"Software\"\r\n\t{\r\n\t\t\"Valve\"\r\n\t\t{\r\n\t\t\t\"Steam\"\r\n\t\t\t{\r\n\t\t\t\t\"apps\"\r\n\t\t\t\t{\r\n\t\t\t\t\t\"730\"\r\n\t\t\t\t\t{\r\n\t\t\t\t\t\t\"LaunchOptions\"\t\t\"-novid \\\"path with spaces\\\"\"\r\n\t\t\t\t\t}\r\n\t\t\t\t\t\"2399830\"\r\n\t\t\t\t\t{\r\n\t\t\t\t\t\t\"LastPlayed\"\t\t\"1730000000\"\r\n\t\t\t\t\t}\r\n\t\t\t\t}\r\n\t\t\t}\r\n\t\t}\r\n\t}\r\n}\r\n";
    let mut doc = VdfDoc::parse(raw).unwrap();
    assert!(doc.has_bom);
    assert!(doc.use_crlf);
    assert_eq!(
        doc.get_launch_options("730"),
        Some("-novid \"path with spaces\"")
    );
    assert_eq!(doc.get_launch_options("2399830"), None);

    doc.set_launch_options("2399830", "-NoBattlEye -NOSPLASH".into())
        .unwrap();
    let out = doc.serialize();
    assert!(out.starts_with('\u{feff}'));
    assert!(out.contains("\r\n"));

    let reparsed = VdfDoc::parse(&out).unwrap();
    assert_eq!(
        reparsed.get_launch_options("730"),
        Some("-novid \"path with spaces\"")
    );
    assert_eq!(
        reparsed.get_launch_options("2399830"),
        Some("-NoBattlEye -NOSPLASH")
    );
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

    let (merged, managed) = reconcile_launch_options(
        "-d3d12 -NoBattlEye",
        &[],
        &["-NoBattlEye".into(), "-NOSPLASH".into()],
    );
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
    fs::write(
        fx.steam_root.join("steamapps").join("libraryfolders.vdf"),
        legacy_vdf,
    )
    .unwrap();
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
    assert!(r1.vdfs_updated.is_empty(), "Tiny Install must not touch Steam localconfig.vdf");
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
        serde_json::from_str(&fs::read_to_string(swin64.join(STREAM_CONFIG_FILENAME)).unwrap())
            .unwrap();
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
        serde_json::from_str(&fs::read_to_string(win64.join(PERF_CONFIG_FILENAME)).unwrap())
            .unwrap();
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
    assert_eq!(
        fx.read_vdf().get_launch_options("2399830"),
        Some("-d3d12 -ResX=1920")
    );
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
    assert!(!swin64.join("ark_payload.dll").exists(), "never stage unsigned bare ark_payload.dll");
    let launcher_txt = fs::read_to_string(fx.ase_stream_dir.join(STREAM_LAUNCHER_FILENAME)).unwrap();
    assert!(launcher_txt.contains("-arkstream=http://10.0.0.5:8088"));

    let sc: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(swin64.join(STREAM_CONFIG_FILENAME)).unwrap())
            .unwrap();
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
    assert_eq!(
        fx.read_vdf().get_launch_options("346110"),
        Some("-nomansky -ResX=1920")
    );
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
    fs::remove_file(
        fx.secondary_lib
            .join("steamapps")
            .join("appmanifest_346110.acf"),
    )
    .unwrap();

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
    fs::remove_file(
        fx.steam_root
            .join("steamapps")
            .join("appmanifest_2399830.acf"),
    )
    .unwrap();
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
    assert_eq!(list_win64_files(&win64), vec![
        "BattlEye",
        "ShooterGame.exe",
        "ShooterGame.pdb",
        "ShooterGameServer.exe",
        "steam_api64.dll",
    ]);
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
    assert_eq!(list_win64_files(&win64), vec![
        "BattlEye",
        "ShooterGame.exe",
        "ShooterGame.pdb",
        "ShooterGameServer.exe",
        "steam_api64.dll",
    ]);

    // 3. Valid signed payload pair WITHOUT source state.json -> patcher auto-generates ark-payload/state.json in separate stream dir and removes cleanly
    fs::remove_dir_all(ase_payloads.join("ark-payload")).unwrap();
    write_test_signed_ase_payload(
        &ase_payloads.join("ark-payload"),
        3,
        b"ASE-SIGNED-PAYLOAD-V3",
        false,
    );
    install_modules(&cfg, Game::Ase, &[PatchModule::Stream]).unwrap();
    assert!(swin64.join("ark-payload").join("payload-v3.dll").exists());
    assert!(swin64.join("ark-payload").join("payload-v3.manifest.json").exists());
    let gen_state: serde_json::Value = serde_json::from_str(
        &fs::read_to_string(swin64.join("ark-payload").join("state.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(gen_state["highest_version"], 3);
    assert_eq!(gen_state["active_version"], 3);
    uninstall_modules(&cfg, Game::Ase, &[PatchModule::Stream]).unwrap();
    assert!(!fx.ase_stream_dir.exists());
    assert_eq!(list_win64_files(&win64), vec![
        "BattlEye",
        "ShooterGame.exe",
        "ShooterGame.pdb",
        "ShooterGameServer.exe",
        "steam_api64.dll",
    ]);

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
    assert_eq!(list_win64_files(&win64), vec![
        "BattlEye",
        "ShooterGame.exe",
        "ShooterGame.pdb",
        "ShooterGameServer.exe",
        "steam_api64.dll",
    ]);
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
    doc.set_launch_options("2399830", format!("{cur} -ResX=3440"))
        .unwrap();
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
    fs::write(
        PatcherReceipt::path_in_game(Game::Asa, &fx.asa_dir),
        "{not valid json",
    )
    .unwrap();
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
    assert_eq!(
        doc2.get_launch_options("2399830"),
        Some("-NoBattlEye -NOSPLASH")
    );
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
        serde_json::from_str(&fs::read_to_string(swin64.join(STREAM_CONFIG_FILENAME)).unwrap())
            .unwrap();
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
        serde_json::from_str(&fs::read_to_string(swin64.join(STREAM_MANIFEST_FILENAME)).unwrap())
            .unwrap();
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
    fs::remove_file(
        fx.steam_root
            .join("steamapps")
            .join("appmanifest_2399830.acf"),
    )
    .unwrap();
    let rep_no_steam = install_modules(&cfg, Game::Asa, &[PatchModule::Stream]).unwrap();
    assert!(rep_no_steam.stream_installed);
    let r0 = rep_no_steam.stream_readiness.unwrap();
    assert!(!r0.runnable_ready);
    assert!(!r0.core_hydrated);
    assert!(r0
        .missing_items
        .iter()
        .any(|m| m.contains("ArkAscended.exe")));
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
    assert!(r_bad
        .missing_items
        .iter()
        .any(|m| m.contains("SHA-256 mismatch")));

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
        serde_json::from_str(&fs::read_to_string(win64.join(PERF_CONFIG_FILENAME)).unwrap())
            .unwrap();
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
        serde_json::from_str(&fs::read_to_string(win64.join(PERF_CONFIG_FILENAME)).unwrap())
            .unwrap();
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
        StreamBootstrap::classify_file(
            Game::Asa,
            "ShooterGame/Binaries/Win64/ark_vk_pipeline.dll"
        ),
        StreamCoreDecision::SkipExcluded
    );
    assert_eq!(
        StreamBootstrap::classify_file(
            Game::Ase,
            "ShooterGame/Binaries/Win64/ark_vk_pipeline.dll"
        ),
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
        StreamBootstrap::classify_file(
            Game::Asa,
            "ShooterGame/Binaries/Win64/ark_renderer_host.dll"
        ),
        StreamCoreDecision::SkipExcluded
    );
    assert_eq!(
        StreamBootstrap::classify_file(
            Game::Ase,
            "ShooterGame/Binaries/Win64/ark_renderer_host.dll"
        ),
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
