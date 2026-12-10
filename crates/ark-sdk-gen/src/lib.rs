// lib.rs — Public library entry point for ark-sdk-gen (deterministic UE 5.8.3 Rust SDK generator).

pub mod asaindex;
pub mod codegen;
pub mod sdk_json;

use std::fs;
use std::path::{Path, PathBuf};

use crate::asaindex::AsaIndexReader;
use crate::codegen::{
    generate_sdk, BuildFingerprint, GeneratedFiles, DEFAULT_CLIENT_CVARS, DEFAULT_CORE_CLASSES,
    DEFAULT_SERVER_CVARS,
};
use crate::sdk_json::SdkDb;

pub const DEFAULT_SERVER_EXE: &str =
    r"C:\Users\Jk101\asa-server\server\ShooterGame\Binaries\Win64\ArkAscendedServer.exe";
pub const DEFAULT_CLIENT_EXE: &str =
    r"C:\Program Files (x86)\Steam\steamapps\common\ARK Survival Ascended\ShooterGame\Binaries\Win64\ArkAscended.exe";

#[derive(Debug, Clone)]
pub struct GenConfig {
    pub sdk_path: PathBuf,
    pub client_index_path: Option<PathBuf>,
    pub server_index_path: Option<PathBuf>,
    pub client_exe_path: Option<PathBuf>,
    pub server_exe_path: Option<PathBuf>,
    pub out_dir: PathBuf,
    pub classes: Vec<String>,
    pub check_only: bool,
}

impl GenConfig {
    pub fn discover_defaults(repo_root: &Path) -> Self {
        let index_dir = std::env::var("ASATOOL_INDEX_DIR")
            .ok()
            .filter(|v| !v.trim().is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| repo_root.join("target").join("asatool-index"));

        let sdk_path = index_dir.join("sdk-server.json");
        let client_index_path = find_index_by_prefix(&index_dir, "ArkAscended-");
        let server_index_path = find_index_by_prefix(&index_dir, "ArkAscendedServer-");

        let client_exe = std::env::var("ASA_CLIENT_EXE")
            .ok()
            .filter(|v| !v.trim().is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from(DEFAULT_CLIENT_EXE));
        let server_exe = std::env::var("ASA_SERVER_EXE")
            .ok()
            .filter(|v| !v.trim().is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from(DEFAULT_SERVER_EXE));

        Self {
            sdk_path,
            client_index_path,
            server_index_path,
            client_exe_path: client_exe.exists().then_some(client_exe),
            server_exe_path: server_exe.exists().then_some(server_exe),
            out_dir: repo_root
                .join("crates")
                .join("asa-sdk")
                .join("src")
                .join("generated"),
            classes: DEFAULT_CORE_CLASSES.iter().map(|s| (*s).to_owned()).collect(),
            check_only: false,
        }
    }
}

/// Find the newest `.asaindex` file matching `<prefix>*.asaindex` in `dir`.
pub fn find_index_by_prefix(dir: &Path, prefix: &str) -> Option<PathBuf> {
    let entries = fs::read_dir(dir).ok()?;
    let mut matches: Vec<PathBuf> = entries
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| {
            p.file_name()
                .and_then(|n| n.to_str())
                .map(|n| n.starts_with(prefix) && n.ends_with(".asaindex"))
                .unwrap_or(false)
        })
        .collect();
    matches.sort();
    matches.pop()
}

pub fn run_generation(cfg: &GenConfig) -> Result<GeneratedFiles, String> {
    let db = SdkDb::load(&cfg.sdk_path)?;

    let (client_cvars, client_ts, client_size) = match &cfg.client_index_path {
        Some(path) if path.exists() => {
            let idx = AsaIndexReader::open(path)?;
            let cvars = idx.resolve_cvars(DEFAULT_CLIENT_CVARS, cfg.client_exe_path.as_deref());
            (cvars, idx.header.timestamp, idx.header.size_of_image)
        }
        _ => (Vec::new(), 0, 0),
    };

    let (server_cvars, server_ts, server_size) = match &cfg.server_index_path {
        Some(path) if path.exists() => {
            let idx = AsaIndexReader::open(path)?;
            let cvars = idx.resolve_cvars(DEFAULT_SERVER_CVARS, cfg.server_exe_path.as_deref());
            (cvars, idx.header.timestamp, idx.header.size_of_image)
        }
        _ => (Vec::new(), db.exe_timestamp, db.exe_size),
    };

    let fp = BuildFingerprint {
        ue_version: db.ue_version.clone(),
        server_exe_timestamp: if server_ts != 0 {
            server_ts
        } else {
            db.exe_timestamp
        },
        server_exe_size: if server_size != 0 {
            server_size
        } else {
            db.exe_size
        },
        client_exe_timestamp: client_ts,
        client_exe_size: client_size,
        sdk_class_count: db.stats.classes,
        sdk_struct_count: db.stats.structs,
        sdk_prop_count: db.stats.fields,
        sdk_ufunc_count: db.stats.ufuncs,
    };

    let files = generate_sdk(&db, &cfg.classes, &client_cvars, &server_cvars, &fp)?;

    if cfg.check_only {
        verify_generated_dir(&cfg.out_dir, &files)?;
    } else {
        write_generated_dir(&cfg.out_dir, &files)?;
    }
    Ok(files)
}

pub fn write_generated_dir(out_dir: &Path, files: &GeneratedFiles) -> Result<(), String> {
    fs::create_dir_all(out_dir)
        .map_err(|e| format!("create_dir_all {}: {e}", out_dir.display()))?;
    for (name, content) in [
        ("mod.rs", &files.mod_rs),
        ("classes.rs", &files.classes_rs),
        ("ufuncs.rs", &files.ufuncs_rs),
        ("cvars.rs", &files.cvars_rs),
    ] {
        let p = out_dir.join(name);
        fs::write(&p, content.as_bytes()).map_err(|e| format!("write {}: {e}", p.display()))?;
    }
    Ok(())
}

pub fn verify_generated_dir(out_dir: &Path, files: &GeneratedFiles) -> Result<(), String> {
    for (name, expected) in [
        ("mod.rs", &files.mod_rs),
        ("classes.rs", &files.classes_rs),
        ("ufuncs.rs", &files.ufuncs_rs),
        ("cvars.rs", &files.cvars_rs),
    ] {
        let p = out_dir.join(name);
        let actual = fs::read_to_string(&p)
            .map_err(|e| format!("missing/unreadable generated file {}: {e}", p.display()))?;
        if actual != *expected {
            return Err(format!(
                "generated SDK drift detected in {} (run `cargo run --release -p ark-sdk-gen`)",
                p.display()
            ));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::asaindex::ResolvedCvar;
    use crate::codegen::{to_screaming_snake, to_snake_case};

    const SAMPLE_SDK_JSON: &str = r#"{
  "schema": 1,
  "target": "server",
  "exe_timestamp": "0x374BDDC8",
  "exe_size": "0x0D247000",
  "ue_version": "5.8.3",
  "stats": {"live_objects": 230081, "classes": 12345, "structs": 9173, "fields": 170886, "ufuncs": 36455},
  "types": [
    {
      "name": "PrimalActor",
      "kind": "class",
      "super": "Object",
      "size": 496,
      "align": 8,
      "flags": 0,
      "fields": [
        {"name": "TargetingTeam", "type": "IntProperty", "sub": "", "off": 424, "size": 4, "dim": 1, "flags": 0, "bit": -1},
        {"name": "bIsTamed", "type": "BoolProperty", "sub": "", "off": 428, "size": 1, "dim": 1, "flags": 0, "bit": 4}
      ],
      "funcs": []
    },
    {
      "name": "PrimalDinoCharacter",
      "kind": "class",
      "super": "PrimalActor",
      "size": 11120,
      "align": 16,
      "flags": 0,
      "fields": [
        {"name": "WildRandomScale", "type": "FloatProperty", "sub": "", "off": 8000, "size": 4, "dim": 1, "flags": 0, "bit": -1},
        {"name": "type", "type": "IntProperty", "sub": "", "off": 8004, "size": 4, "dim": 1, "flags": 0, "bit": -1}
      ],
      "funcs": [
        {"name": "AbortCurrentMoveTo", "rva": "0x04F3E450", "flags": 67240961, "parms": 0}
      ]
    },
    {
      "name": "ShooterGameUserSettings",
      "kind": "class",
      "super": "Object",
      "size": 2440,
      "align": 8,
      "flags": 0,
      "fields": [
        {"name": "EnableDLSS", "type": "IntProperty", "sub": "", "off": 2100, "size": 4, "dim": 1, "flags": 0, "bit": -1},
        {"name": "SuperResolutionQualityLevel", "type": "IntProperty", "sub": "", "off": 2116, "size": 4, "dim": 1, "flags": 0, "bit": -1}
      ],
      "funcs": [
        {"name": "SetEnableDLSS", "rva": "0x050DF470", "flags": 67240961, "parms": 1}
      ]
    }
  ]
}"#;

    #[test]
    fn identifier_normalization_handles_acronyms_dots_and_keywords() {
        assert_eq!(to_snake_case("TargetingTeam"), "targeting_team");
        assert_eq!(to_screaming_snake("TargetingTeam"), "TARGETING_TEAM");
        assert_eq!(to_snake_case("EnableDLSS"), "enable_dlss");
        assert_eq!(to_screaming_snake("EnableDLSS"), "ENABLE_DLSS");
        assert_eq!(
            to_screaming_snake("SuperResolutionQualityLevel"),
            "SUPER_RESOLUTION_QUALITY_LEVEL"
        );
        assert_eq!(
            to_snake_case("r.Streaming.PoolSize"),
            "r_streaming_pool_size"
        );
        assert_eq!(to_snake_case("r.HZBOcclusion"), "r_hzb_occlusion");
        assert_eq!(
            to_snake_case("D3D12.AdjustTexturePoolSizeBasedOnBudget"),
            "d3d12_adjust_texture_pool_size_based_on_budget"
        );
        assert_eq!(to_snake_case("type"), "type_");
        assert_eq!(to_snake_case("match"), "match_");
    }

    #[test]
    fn codegen_is_byte_identical_across_repeated_runs() {
        let db = SdkDb::parse_json(SAMPLE_SDK_JSON.as_bytes()).expect("parse sample sdk");
        let fp = BuildFingerprint {
            ue_version: db.ue_version.clone(),
            server_exe_timestamp: db.exe_timestamp,
            server_exe_size: db.exe_size,
            client_exe_timestamp: 0x8B49_AECB,
            client_exe_size: 0x0EE8_1000,
            sdk_class_count: db.stats.classes,
            sdk_struct_count: db.stats.structs,
            sdk_prop_count: db.stats.fields,
            sdk_ufunc_count: db.stats.ufuncs,
        };
        let classes = vec![
            "PrimalDinoCharacter".to_owned(),
            "ShooterGameUserSettings".to_owned(),
        ];
        let client_cvars = vec![ResolvedCvar {
            name: "r.Streaming.PoolSize".to_owned(),
            str_rva: 0x0B4A_90A8,
            wrapper_rva: 0x0DDB_2008,
            ctor_rva: 0x0115_5EE0,
            ref_global_rva: 0,
            value_type: crate::asaindex::CvarRustType::I32,
        }];
        let server_cvars = vec![ResolvedCvar {
            name: "s.IoDispatcherCacheSizeMB".to_owned(),
            str_rva: 0x0909_1770,
            wrapper_rva: 0x0C1C_69C8,
            ctor_rva: 0x0101_B910,
            ref_global_rva: 0x0C1B_EA48,
            value_type: crate::asaindex::CvarRustType::I32,
        }];

        let run1 = generate_sdk(&db, &classes, &client_cvars, &server_cvars, &fp).unwrap();
        let run2 = generate_sdk(&db, &classes, &client_cvars, &server_cvars, &fp).unwrap();
        assert_eq!(run1, run2, "codegen must be 100% deterministic");

        assert!(run1.classes_rs.contains("pub const TARGETING_TEAM: usize = 0x01A8;"));
        assert!(run1.classes_rs.contains("pub unsafe fn targeting_team(ptr: *const u8) -> Option<i32>"));
        assert!(run1.classes_rs.contains("pub const ENABLE_DLSS: usize = 0x0834;"));
        assert!(run1.classes_rs.contains("pub const SUPER_RESOLUTION_QUALITY_LEVEL: usize = 0x0844;"));
        assert!(run1.ufuncs_rs.contains("pub const ABORT_CURRENT_MOVE_TO: u32 = 0x04F3_E450;"));
        assert!(run1.ufuncs_rs.contains("pub const SET_ENABLE_DLSS: u32 = 0x050D_F470;"));
        assert!(run1.cvars_rs.contains("pub const fn r_streaming_pool_size() -> CvarSpec<i32>"));
        assert!(run1.mod_rs.contains("pub const SDK_CLASS_COUNT: usize = 12345;"));
    }

    #[test]
    fn real_index_regeneration_is_deterministic_when_present() {
        let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
        let repo_root = manifest_dir.parent().unwrap().parent().unwrap();
        let cfg = GenConfig::discover_defaults(repo_root);
        if !cfg.sdk_path.exists() {
            return;
        }
        let mut check_cfg = cfg.clone();
        check_cfg.check_only = true;
        let run1 = run_generation(&check_cfg).expect("generated files must match current sdk-server.json + .asaindex");
        let run2 = run_generation(&check_cfg).expect("second deterministic pass");
        assert_eq!(run1, run2, "real SDK generation must be byte-identical across runs");
        assert!(run1.stats.classes >= 16);
        assert!(run1.stats.fields >= 1000);
        assert!(run1.stats.ufuncs >= 500);
    }
}
