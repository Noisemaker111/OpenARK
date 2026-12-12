// lib.rs — Public library entry point for ark-sdk-gen (deterministic UE 5.8.3 Rust SDK generator).

pub mod asaindex;
pub mod codegen;
pub mod pak;
pub mod provenance;
pub mod sdk_json;

use std::fs;
use std::path::{Path, PathBuf};

use crate::asaindex::AsaIndexReader;
use crate::codegen::{
    generate_sdk_for_target, BuildFingerprint, GeneratedFiles, DEFAULT_CLIENT_CVARS, DEFAULT_CORE_CLASSES,
    DEFAULT_RENDERER_CLASSES, DEFAULT_SERVER_CVARS,
};
use crate::pak::ShippedIniGroundTruth;
use crate::sdk_json::SdkDb;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GenTarget {
    Server,
    Client,
}

impl GenTarget {
    pub fn parse(s: &str) -> Result<Self, String> {
        match s.to_ascii_lowercase().as_str() {
            "server" => Ok(Self::Server),
            "client" => Ok(Self::Client),
            other => Err(format!("invalid --target '{other}' (expected 'server' or 'client')")),
        }
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Server => "server",
            Self::Client => "client",
        }
    }

    pub const fn crate_name(self) -> &'static str {
        match self {
            Self::Server => "asa-sdk",
            Self::Client => "asa-client-sdk",
        }
    }

    pub const fn sdk_filename(self) -> &'static str {
        match self {
            Self::Server => "sdk-server.json",
            Self::Client => "sdk-client.json",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClassPreset {
    Core,
    Renderer,
    All,
}

impl ClassPreset {
    pub fn parse(s: &str) -> Result<Self, String> {
        match s.to_ascii_lowercase().as_str() {
            "core" => Ok(Self::Core),
            "renderer" | "client" => Ok(Self::Renderer),
            "all" => Ok(Self::All),
            other => Err(format!(
                "invalid --preset '{other}' (expected 'core', 'renderer', or 'all')"
            )),
        }
    }
}

pub const DEFAULT_SERVER_EXE: &str =
    r"C:\Users\Jk101\asa-server\server\ShooterGame\Binaries\Win64\ArkAscendedServer.exe";
pub const DEFAULT_CLIENT_EXE: &str =
    r"C:\Program Files (x86)\Steam\steamapps\common\ARK Survival Ascended\ShooterGame\Binaries\Win64\ArkAscended.exe";
pub const DEFAULT_CLIENT_PAK: &str = r"C:\Program Files (x86)\Steam\steamapps\common\ARK Survival Ascended\ShooterGame\Content\Paks\pakchunk0-Windows.pak";
pub const DEFAULT_SERVER_PAK: &str =
    r"C:\Users\Jk101\asa-server\server\ShooterGame\Content\Paks\pakchunk0-WindowsServer.pak";

#[derive(Debug, Clone)]
pub struct GenConfig {
    pub target: GenTarget,
    pub sdk_path: PathBuf,
    pub client_index_path: Option<PathBuf>,
    pub server_index_path: Option<PathBuf>,
    pub client_exe_path: Option<PathBuf>,
    pub server_exe_path: Option<PathBuf>,
    pub client_pak_path: Option<PathBuf>,
    pub server_pak_path: Option<PathBuf>,
    pub out_dir: PathBuf,
    pub classes: Vec<String>,
    pub all_classes: bool,
    pub bootstrap_stub: bool,
    pub check_only: bool,
}

impl GenConfig {
    pub fn discover_defaults(repo_root: &Path) -> Self {
        Self::discover_for_target(repo_root, GenTarget::Server)
    }

    pub fn discover_for_target(repo_root: &Path, target: GenTarget) -> Self {
        let index_dir = std::env::var("ASATOOL_INDEX_DIR")
            .ok()
            .filter(|v| !v.trim().is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| repo_root.join("target").join("asatool-index"));

        let sdk_path = index_dir.join(target.sdk_filename());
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
        let client_pak = std::env::var("ASA_CLIENT_PAK")
            .ok()
            .filter(|v| !v.trim().is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from(DEFAULT_CLIENT_PAK));
        let server_pak = std::env::var("ASA_SERVER_PAK")
            .ok()
            .filter(|v| !v.trim().is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from(DEFAULT_SERVER_PAK));

        let default_classes = match target {
            GenTarget::Server => DEFAULT_CORE_CLASSES,
            GenTarget::Client => DEFAULT_RENDERER_CLASSES,
        };

        Self {
            target,
            sdk_path,
            client_index_path,
            server_index_path,
            client_exe_path: client_exe.exists().then_some(client_exe),
            server_exe_path: server_exe.exists().then_some(server_exe),
            client_pak_path: client_pak.exists().then_some(client_pak),
            server_pak_path: server_pak.exists().then_some(server_pak),
            out_dir: repo_root
                .join("games")
                .join("ascended")
                .join(target.crate_name())
                .join("src")
                .join("generated"),
            classes: default_classes.iter().map(|s| (*s).to_owned()).collect(),
            all_classes: false,
            bootstrap_stub: false,
            check_only: false,
        }
    }

    pub fn apply_preset(&mut self, preset: ClassPreset) {
        match preset {
            ClassPreset::Core => {
                self.all_classes = false;
                self.classes = DEFAULT_CORE_CLASSES.iter().map(|s| (*s).to_owned()).collect();
            }
            ClassPreset::Renderer => {
                self.all_classes = false;
                self.classes = DEFAULT_RENDERER_CLASSES.iter().map(|s| (*s).to_owned()).collect();
            }
            ClassPreset::All => {
                self.all_classes = true;
            }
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
    let db = if cfg.bootstrap_stub && !cfg.sdk_path.exists() {
        SdkDb::empty(cfg.target.as_str(), "5.8.3")
    } else {
        SdkDb::load(&cfg.sdk_path).map_err(|e| {
            if cfg.target == GenTarget::Client && !cfg.sdk_path.exists() {
                format!(
                    "{e}\n  Hint: dump client reflection once with `ASA_DUMP_SDK=1` (via `asa_sdk_dump::dump_if_requested(CLIENT_98_15_CONFIG)`), then re-run `ark-sdk-gen --target client` (or pass `--bootstrap-stub` for CVars-only bootstrap)."
                )
            } else {
                e
            }
        })?
    };

    let client_ini = cfg
        .client_pak_path
        .as_deref()
        .or(cfg.server_pak_path.as_deref())
        .and_then(|p| ShippedIniGroundTruth::load_from_pak(p).ok())
        .unwrap_or_default();

    let server_ini = cfg
        .server_pak_path
        .as_deref()
        .or(cfg.client_pak_path.as_deref())
        .and_then(|p| ShippedIniGroundTruth::load_from_pak(p).ok())
        .unwrap_or_default();

    let (client_cvars, client_ts, client_size) = match &cfg.client_index_path {
        Some(path) if path.exists() => {
            let idx = AsaIndexReader::open(path)?;
            let cvars = idx.resolve_cvars(DEFAULT_CLIENT_CVARS, cfg.client_exe_path.as_deref(), &client_ini);
            (cvars, idx.header.timestamp, idx.header.size_of_image)
        }
        _ => (
            Vec::new(),
            if cfg.target == GenTarget::Client {
                db.exe_timestamp
            } else {
                0
            },
            if cfg.target == GenTarget::Client {
                db.exe_size
            } else {
                0
            },
        ),
    };

    let (server_cvars, server_ts, server_size) = match &cfg.server_index_path {
        Some(path) if path.exists() => {
            let idx = AsaIndexReader::open(path)?;
            let cvars = idx.resolve_cvars(DEFAULT_SERVER_CVARS, cfg.server_exe_path.as_deref(), &server_ini);
            (cvars, idx.header.timestamp, idx.header.size_of_image)
        }
        _ => (
            Vec::new(),
            if cfg.target == GenTarget::Server {
                db.exe_timestamp
            } else {
                0
            },
            if cfg.target == GenTarget::Server {
                db.exe_size
            } else {
                0
            },
        ),
    };

    let fp = BuildFingerprint {
        ue_version: db.ue_version.clone(),
        server_exe_timestamp: if server_ts != 0 {
            server_ts
        } else if cfg.target == GenTarget::Server {
            db.exe_timestamp
        } else {
            0
        },
        server_exe_size: if server_size != 0 {
            server_size
        } else if cfg.target == GenTarget::Server {
            db.exe_size
        } else {
            0
        },
        client_exe_timestamp: if client_ts != 0 {
            client_ts
        } else if cfg.target == GenTarget::Client {
            db.exe_timestamp
        } else {
            0
        },
        client_exe_size: if client_size != 0 {
            client_size
        } else if cfg.target == GenTarget::Client {
            db.exe_size
        } else {
            0
        },
        sdk_class_count: db.stats.classes,
        sdk_struct_count: db.stats.structs,
        sdk_prop_count: db.stats.fields,
        sdk_ufunc_count: db.stats.ufuncs,
    };

    let files = generate_sdk_for_target(
        &db,
        &cfg.classes,
        cfg.all_classes,
        &client_cvars,
        &server_cvars,
        &fp,
        cfg.target.as_str(),
    )?;

    if cfg.check_only {
        verify_generated_dir(&cfg.out_dir, &files)?;
    } else {
        write_generated_dir(&cfg.out_dir, &files)?;
    }
    Ok(files)
}

pub fn write_generated_dir(out_dir: &Path, files: &GeneratedFiles) -> Result<(), String> {
    fs::create_dir_all(out_dir).map_err(|e| format!("create_dir_all {}: {e}", out_dir.display()))?;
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
        let actual =
            fs::read_to_string(&p).map_err(|e| format!("missing/unreadable generated file {}: {e}", p.display()))?;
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
    use crate::codegen::{generate_sdk, to_screaming_snake, to_snake_case};

    /// Repo root = nearest ancestor of this crate containing `.git`
    /// (games/ascended/<crate> -> repo root); falls back to `../../..`.
    fn repo_root() -> PathBuf {
        let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
        manifest_dir
            .ancestors()
            .find(|p| p.join(".git").exists())
            .map(PathBuf::from)
            .unwrap_or_else(|| {
                manifest_dir
                    .parent()
                    .unwrap()
                    .parent()
                    .unwrap()
                    .parent()
                    .unwrap()
                    .to_path_buf()
            })
    }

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
        assert_eq!(to_snake_case("r.Streaming.PoolSize"), "r_streaming_pool_size");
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
        let classes = vec!["PrimalDinoCharacter".to_owned(), "ShooterGameUserSettings".to_owned()];
        let client_cvars = vec![ResolvedCvar {
            name: "r.Streaming.PoolSize".to_owned(),
            str_rva: 0x0B4A_90A8,
            wrapper_rva: 0x0DDB_2008,
            ctor_rva: 0x0115_5EE0,
            ref_global_rva: 0,
            value_type: crate::asaindex::CvarRustType::I32,
            ecvf_flags: 0x60,
            help_text: "Texture streaming pool size".to_owned(),
            write_controller_rvas: vec![],
            provenance: crate::provenance::ProvenanceDecision {
                class: crate::provenance::ProvenanceClass::PoolBudget,
                reason: "r.Streaming.* texture/mesh residency & eviction budget subsystem".to_owned(),
            },
        }];
        let server_cvars = vec![ResolvedCvar {
            name: "s.IoDispatcherCacheSizeMB".to_owned(),
            str_rva: 0x0909_1770,
            wrapper_rva: 0x0C1C_69C8,
            ctor_rva: 0x0101_B910,
            ref_global_rva: 0x0C1B_EA48,
            value_type: crate::asaindex::CvarRustType::I32,
            ecvf_flags: 0,
            help_text: "IoDispatcher cache memory size (in megabytes).".to_owned(),
            write_controller_rvas: vec![],
            provenance: crate::provenance::ProvenanceDecision {
                class: crate::provenance::ProvenanceClass::SchedulingOrCache,
                reason: "verified equivalence-preserving scheduling/HZB/async-compute/I-O cache CVar".to_owned(),
            },
        }];

        let run1 = generate_sdk(&db, &classes, &client_cvars, &server_cvars, &fp).unwrap();
        let run2 = generate_sdk(&db, &classes, &client_cvars, &server_cvars, &fp).unwrap();
        assert_eq!(run1, run2, "codegen must be 100% deterministic");

        assert!(run1.classes_rs.contains("pub const TARGETING_TEAM: usize = 0x01A8;"));
        assert!(run1
            .classes_rs
            .contains("pub unsafe fn targeting_team(ptr: *const u8) -> Option<i32>"));
        assert!(run1.classes_rs.contains("pub const ENABLE_DLSS: usize = 0x0834;"));
        assert!(run1
            .classes_rs
            .contains("pub const SUPER_RESOLUTION_QUALITY_LEVEL: usize = 0x0844;"));
        assert!(run1
            .ufuncs_rs
            .contains("pub const ABORT_CURRENT_MOVE_TO: u32 = 0x04F3_E450;"));
        assert!(run1.ufuncs_rs.contains("pub const SET_ENABLE_DLSS: u32 = 0x050D_F470;"));
        assert!(run1
            .cvars_rs
            .contains("pub const fn r_streaming_pool_size() -> CvarSpec<i32, PoolBudget>"));
        assert!(run1
            .cvars_rs
            .contains("pub const fn s_io_dispatcher_cache_size_mb() -> CvarSpec<i32, SchedulingOrCache>"));
        assert!(run1.mod_rs.contains("pub const SDK_CLASS_COUNT: usize = 12345;"));
    }

    #[test]
    fn falsification_zero_blacklist_rejects_all_historical_bad_cvars_from_real_binary_and_pak() {
        let repo_root = repo_root();
        let cfg = GenConfig::discover_defaults(&repo_root);
        let (Some(idx_path), Some(exe_path), Some(pak_path)) = (
            cfg.client_index_path.as_deref(),
            cfg.client_exe_path.as_deref(),
            cfg.client_pak_path.as_deref(),
        ) else {
            return;
        };
        if !idx_path.exists() || !exe_path.exists() || !pak_path.exists() {
            return;
        }

        let ini_gt =
            ShippedIniGroundTruth::load_from_pak(pak_path).expect("load shipped INIs from pakchunk0-Windows.pak");
        assert!(
            ini_gt.scalability_cvars.len() >= 180,
            "expected >= 180 CVars in BaseScalability.ini + DefaultScalability.ini, got {}",
            ini_gt.scalability_cvars.len()
        );
        assert!(
            ini_gt.wildcard_engine_cvars.len() >= 50,
            "expected >= 50 CVars in DefaultEngine.ini + WindowsEngine.ini, got {}",
            ini_gt.wildcard_engine_cvars.len()
        );

        // ALL 17+ historical bad CVars (Wave 6+8 cuts, experimental cloud/fog flags, Niagara
        // visibility culling, VRAM sawtooth trio, WorldPartition Z-culling, GlobalSDF/Clipmaps,
        // RenderTargetPoolMin, Nanite/VT/SurfaceCache pool cuts, WPO LodBias).
        let historical_bad: &[(&str, crate::asaindex::CvarRustType)] = &[
            (
                "r.VolumetricCloud.EmptySpaceSkipping",
                crate::asaindex::CvarRustType::I32,
            ),
            ("r.VolumetricRenderTarget.Mode", crate::asaindex::CvarRustType::I32),
            ("r.VolumetricFog.ConservativeDepth", crate::asaindex::CvarRustType::I32),
            (
                "fx.Niagara.Scalability.VisibilityCulling",
                crate::asaindex::CvarRustType::I32,
            ),
            (
                "fx.Niagara.AllowVisibilityCullingForDynamicBounds",
                crate::asaindex::CvarRustType::I32,
            ),
            ("r.Streaming.LimitPoolSizeToVRAM", crate::asaindex::CvarRustType::I32),
            (
                "D3D12.AdjustTexturePoolSizeBasedOnBudget",
                crate::asaindex::CvarRustType::I32,
            ),
            (
                "wp.Runtime.ForceRuntimeSpatialHashZCulling",
                crate::asaindex::CvarRustType::I32,
            ),
            ("r.LumenScene.GlobalSDF.Resolution", crate::asaindex::CvarRustType::I32),
            (
                "r.AOGlobalDistanceField.NumClipmaps",
                crate::asaindex::CvarRustType::I32,
            ),
            ("r.RenderTargetPoolMin", crate::asaindex::CvarRustType::I32),
            (
                "r.LumenScene.SurfaceCache.AtlasSize",
                crate::asaindex::CvarRustType::I32,
            ),
            (
                "r.LumenScene.SurfaceCache.NumFramesToKeepUnusedPages",
                crate::asaindex::CvarRustType::I32,
            ),
            (
                "r.Shadow.Virtual.SMRT.RayCountDirectional",
                crate::asaindex::CvarRustType::I32,
            ),
            (
                "r.Shadow.Virtual.SMRT.RayCountLocal",
                crate::asaindex::CvarRustType::I32,
            ),
            (
                "r.VolumetricCloud.ViewRaySampleMaxCount",
                crate::asaindex::CvarRustType::F32,
            ),
            (
                "r.VolumetricCloud.StepSizeOnZeroConservativeDensity",
                crate::asaindex::CvarRustType::I32,
            ),
            ("r.VT.PoolSizeScale", crate::asaindex::CvarRustType::F32),
            (
                "r.Nanite.Streaming.StreamingPoolSize",
                crate::asaindex::CvarRustType::I32,
            ),
            (
                "r.Nanite.CoarseStreamingMeshMemoryPoolSizeInMB",
                crate::asaindex::CvarRustType::I32,
            ),
            (
                "r.Shadow.Virtual.Clipmap.WPODisableDistance.LodBias",
                crate::asaindex::CvarRustType::I32,
            ),
            ("r.Streaming.DropMips", crate::asaindex::CvarRustType::I32),
            ("r.Streaming.HiddenPrimitiveScale", crate::asaindex::CvarRustType::F32),
            ("r.Streaming.FramesForFullUpdate", crate::asaindex::CvarRustType::I32),
            // Wave 9 recon: async by name, but help text says it disables atmosphere shadow sampling.
            ("r.SkyAtmosphereAsyncCompute", crate::asaindex::CvarRustType::I32),
        ];

        let idx = AsaIndexReader::open(idx_path).expect("open client .asaindex");
        let resolved = idx.resolve_cvars(historical_bad, Some(exe_path), &ini_gt);
        assert_eq!(
            resolved.len(),
            historical_bad.len(),
            "every historical bad CVar must resolve in ArkAscended.exe"
        );
        for c in &resolved {
            assert!(
                !c.provenance.class.is_tier0_safe(),
                "FALSIFICATION FAILURE: historical bad CVar '{}' was classified SchedulingOrCache! (reason: {})",
                c.name,
                c.provenance.reason
            );
        }

        // Verify genuinely safe scheduling/HZB/async-compute/IO-cache CVars DO classify as SchedulingOrCache.
        let safe_tier0: &[(&str, crate::asaindex::CvarRustType)] = &[
            ("s.IoDispatcherCacheSizeMB", crate::asaindex::CvarRustType::I32),
            ("r.HZBOcclusion", crate::asaindex::CvarRustType::I32),
            ("r.SceneDepthHZBAsyncCompute", crate::asaindex::CvarRustType::I32),
            (
                "r.VolumetricRenderTarget.PreferAsyncCompute",
                crate::asaindex::CvarRustType::I32,
            ),
            ("r.VolumetricCloud.ApplyFogLate", crate::asaindex::CvarRustType::I32),
            ("r.Lumen.WaveOps", crate::asaindex::CvarRustType::I32),
            ("r.Lumen.AsyncCompute", crate::asaindex::CvarRustType::I32),
            (
                "r.Lumen.DiffuseIndirect.AsyncCompute",
                crate::asaindex::CvarRustType::I32,
            ),
            ("r.Lumen.Reflections.AsyncCompute", crate::asaindex::CvarRustType::I32),
            ("r.LumenScene.Lighting.AsyncCompute", crate::asaindex::CvarRustType::I32),
            (
                "r.LumenScene.SurfaceCache.CullUndergroundTexels",
                crate::asaindex::CvarRustType::I32,
            ),
            (
                "r.LumenScene.SurfaceCache.MeshCardsCullFaces",
                crate::asaindex::CvarRustType::I32,
            ),
            (
                "r.Lumen.TranslucencyReflections.HZBOcclusionTest",
                crate::asaindex::CvarRustType::I32,
            ),
            (
                "r.Lumen.RadianceCache.SortTraceTiles",
                crate::asaindex::CvarRustType::I32,
            ),
            (
                "r.Shadow.Virtual.Cache.InvalidateUseHZB",
                crate::asaindex::CvarRustType::I32,
            ),
            (
                "r.Shadow.Virtual.Cache.CPUCullInvalidationsOutsideLightRadius",
                crate::asaindex::CvarRustType::I32,
            ),
            (
                "r.Shadow.Virtual.Cache.ForceInvalidateDirectional",
                crate::asaindex::CvarRustType::I32,
            ),
            (
                "r.Shadow.Virtual.UseReceiverMaskLocal",
                crate::asaindex::CvarRustType::I32,
            ),
            ("r.Shadow.Virtual.NonNanite.UseHZB", crate::asaindex::CvarRustType::I32),
            // Wave 9 queue-scheduling candidates (probed live by `ASA_GPU_PASS_PROBE`).
            ("r.RDG.AsyncCompute", crate::asaindex::CvarRustType::I32),
            (
                "r.RDG.AsyncComputeTransientAliasing",
                crate::asaindex::CvarRustType::I32,
            ),
            ("r.StochasticLighting.AsyncCompute", crate::asaindex::CvarRustType::I32),
            ("r.Forward.LightGridAsyncCompute", crate::asaindex::CvarRustType::I32),
            ("r.DFShadowAsyncCompute", crate::asaindex::CvarRustType::I32),
            ("r.SkinCache.AsyncCompute", crate::asaindex::CvarRustType::I32),
        ];
        let resolved_safe = idx.resolve_cvars(safe_tier0, Some(exe_path), &ini_gt);
        assert_eq!(resolved_safe.len(), safe_tier0.len());
        for c in &resolved_safe {
            assert_eq!(
                c.provenance.class,
                crate::provenance::ProvenanceClass::SchedulingOrCache,
                "Tier 0 CVar '{}' misclassified as {:?} ({})",
                c.name,
                c.provenance.class,
                c.provenance.reason
            );
        }

        // Verify Wildcard's runtime biome controller (`0x064D2857`) is auto-detected too!
        let biome_cvar = idx.resolve_cvars(
            &[(
                "r.LumenScene.SurfaceCache.CardMaxTexelDensity",
                crate::asaindex::CvarRustType::F32,
            )],
            Some(exe_path),
            &ini_gt,
        );
        assert_eq!(biome_cvar.len(), 1);
        assert_eq!(
            biome_cvar[0].provenance.class,
            crate::provenance::ProvenanceClass::WildcardControlled
        );
        assert!(
            biome_cvar[0].write_controller_rvas.contains(&0x064D_2857),
            "expected biome controller 0x064D2857 in write_controller_rvas, got {:X?}",
            biome_cvar[0].write_controller_rvas
        );
    }

    #[test]
    fn real_index_regeneration_is_deterministic_when_present() {
        let repo_root = repo_root();
        let cfg = GenConfig::discover_defaults(&repo_root);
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

    #[test]
    fn client_target_and_renderer_preset_generate_all_renderer_classes_deterministically() {
        // Representative client reflection JSON containing the key UE 5.8.3 rendering/world/streaming hierarchy
        // with client-verified shifts (e.g. USkinnedMeshComponent +0x18, USkeletalMeshComponent +0x10).
        const CLIENT_RENDER_SDK_JSON: &str = r#"{
  "schema": 1,
  "target": "client",
  "exe_timestamp": "0x8B49AECB",
  "exe_size": "0x0EE81000",
  "ue_version": "5.8.3",
  "stats": {"live_objects": 285000, "classes": 12800, "structs": 9400, "fields": 178000, "ufuncs": 38000},
  "types": [
    {"name": "Object", "kind": "class", "super": "", "size": 40, "align": 8, "flags": 0, "fields": [], "funcs": []},
    {"name": "World", "kind": "class", "super": "Object", "size": 3544, "align": 8, "flags": 0, "fields": [
      {"name": "PersistentLevel", "type": "ObjectProperty", "sub": "Level", "off": 768, "size": 8, "dim": 1, "flags": 0, "bit": -1},
      {"name": "Levels", "type": "ArrayProperty", "sub": "ObjectProperty", "off": 1176, "size": 16, "dim": 1, "flags": 0, "bit": -1},
      {"name": "TimeSeconds", "type": "DoubleProperty", "sub": "", "off": 2872, "size": 8, "dim": 1, "flags": 0, "bit": -1}
    ], "funcs": []},
    {"name": "Level", "kind": "class", "super": "Object", "size": 1304, "align": 8, "flags": 0, "fields": [
      {"name": "OwningWorld", "type": "ObjectProperty", "sub": "World", "off": 424, "size": 8, "dim": 1, "flags": 0, "bit": -1},
      {"name": "WorldSettings", "type": "ObjectProperty", "sub": "WorldSettings", "off": 920, "size": 8, "dim": 1, "flags": 0, "bit": -1}
    ], "funcs": []},
    {"name": "Actor", "kind": "class", "super": "Object", "size": 1152, "align": 8, "flags": 0, "fields": [
      {"name": "bHidden", "type": "BoolProperty", "sub": "", "off": 560, "size": 1, "dim": 1, "flags": 0, "bit": 128},
      {"name": "RootComponent", "type": "ObjectProperty", "sub": "SceneComponent", "off": 936, "size": 8, "dim": 1, "flags": 0, "bit": -1}
    ], "funcs": []},
    {"name": "SceneComponent", "kind": "class", "super": "Object", "size": 704, "align": 16, "flags": 0, "fields": [
      {"name": "RelativeLocation", "type": "StructProperty", "sub": "Vector", "off": 384, "size": 24, "dim": 1, "flags": 0, "bit": -1},
      {"name": "bVisible", "type": "BoolProperty", "sub": "", "off": 484, "size": 1, "dim": 1, "flags": 0, "bit": 32},
      {"name": "bHiddenInGame", "type": "BoolProperty", "sub": "", "off": 485, "size": 1, "dim": 1, "flags": 0, "bit": 8}
    ], "funcs": [
      {"name": "K2_GetComponentLocation", "rva": "0x02CF2FF0", "flags": 1417806851, "parms": 24}
    ]},
    {"name": "PrimitiveComponent", "kind": "class", "super": "SceneComponent", "size": 1680, "align": 16, "flags": 0, "fields": [
      {"name": "BoundsScale", "type": "FloatProperty", "sub": "", "off": 864, "size": 4, "dim": 1, "flags": 0, "bit": -1}
    ], "funcs": []},
    {"name": "MeshComponent", "kind": "class", "super": "PrimitiveComponent", "size": 1760, "align": 16, "flags": 0, "fields": [
      {"name": "OverrideMaterials", "type": "ArrayProperty", "sub": "ObjectProperty", "off": 1712, "size": 16, "dim": 1, "flags": 0, "bit": -1}
    ], "funcs": []},
    {"name": "StaticMeshComponent", "kind": "class", "super": "MeshComponent", "size": 2048, "align": 16, "flags": 0, "fields": [
      {"name": "StaticMesh", "type": "ObjectProperty", "sub": "StaticMesh", "off": 1832, "size": 8, "dim": 1, "flags": 0, "bit": -1}
    ], "funcs": []},
    {"name": "InstancedStaticMeshComponent", "kind": "class", "super": "StaticMeshComponent", "size": 2304, "align": 16, "flags": 0, "fields": [
      {"name": "PerInstanceSMData", "type": "ArrayProperty", "sub": "StructProperty", "off": 2048, "size": 16, "dim": 1, "flags": 0, "bit": -1},
      {"name": "InstanceStartCullDistance", "type": "IntProperty", "sub": "", "off": 2228, "size": 4, "dim": 1, "flags": 0, "bit": -1},
      {"name": "InstanceEndCullDistance", "type": "IntProperty", "sub": "", "off": 2232, "size": 4, "dim": 1, "flags": 0, "bit": -1}
    ], "funcs": []},
    {"name": "HierarchicalInstancedStaticMeshComponent", "kind": "class", "super": "InstancedStaticMeshComponent", "size": 2560, "align": 16, "flags": 0, "fields": [], "funcs": []},
    {"name": "SkinnedMeshComponent", "kind": "class", "super": "MeshComponent", "size": 2600, "align": 16, "flags": 0, "fields": [
      {"name": "SkeletalMesh", "type": "ObjectProperty", "sub": "SkeletalMesh", "off": 1832, "size": 8, "dim": 1, "flags": 0, "bit": -1},
      {"name": "SkinnedAsset", "type": "ObjectProperty", "sub": "SkinnedAsset", "off": 1840, "size": 8, "dim": 1, "flags": 0, "bit": -1}
    ], "funcs": []},
    {"name": "SkeletalMeshComponent", "kind": "class", "super": "SkinnedMeshComponent", "size": 3400, "align": 16, "flags": 0, "fields": [
      {"name": "AnimScriptInstance", "type": "ObjectProperty", "sub": "AnimInstance", "off": 2816, "size": 8, "dim": 1, "flags": 0, "bit": -1},
      {"name": "GlobalAnimRateScale", "type": "FloatProperty", "sub": "", "off": 3184, "size": 4, "dim": 1, "flags": 0, "bit": -1}
    ], "funcs": []},
    {"name": "LandscapeProxy", "kind": "class", "super": "Actor", "size": 2000, "align": 8, "flags": 0, "fields": [
      {"name": "LandscapeMaterial", "type": "ObjectProperty", "sub": "MaterialInterface", "off": 1616, "size": 8, "dim": 1, "flags": 0, "bit": -1},
      {"name": "LandscapeComponents", "type": "ArrayProperty", "sub": "ObjectProperty", "off": 1672, "size": 16, "dim": 1, "flags": 0, "bit": -1}
    ], "funcs": []},
    {"name": "LandscapeComponent", "kind": "class", "super": "PrimitiveComponent", "size": 2200, "align": 16, "flags": 0, "fields": [
      {"name": "SectionBaseX", "type": "IntProperty", "sub": "", "off": 1712, "size": 4, "dim": 1, "flags": 0, "bit": -1},
      {"name": "SectionBaseY", "type": "IntProperty", "sub": "", "off": 1716, "size": 4, "dim": 1, "flags": 0, "bit": -1},
      {"name": "ComponentSizeQuads", "type": "IntProperty", "sub": "", "off": 1720, "size": 4, "dim": 1, "flags": 0, "bit": -1},
      {"name": "HeightmapTexture", "type": "ObjectProperty", "sub": "Texture2D", "off": 1976, "size": 8, "dim": 1, "flags": 0, "bit": -1}
    ], "funcs": []},
    {"name": "LandscapeHeightfieldCollisionComponent", "kind": "class", "super": "PrimitiveComponent", "size": 1920, "align": 16, "flags": 0, "fields": [], "funcs": []},
    {"name": "LightComponent", "kind": "class", "super": "SceneComponent", "size": 1024, "align": 16, "flags": 0, "fields": [
      {"name": "Temperature", "type": "FloatProperty", "sub": "", "off": 784, "size": 4, "dim": 1, "flags": 0, "bit": -1}
    ], "funcs": []},
    {"name": "DirectionalLightComponent", "kind": "class", "super": "LightComponent", "size": 1280, "align": 16, "flags": 0, "fields": [
      {"name": "LightSourceAngle", "type": "FloatProperty", "sub": "", "off": 1144, "size": 4, "dim": 1, "flags": 0, "bit": -1}
    ], "funcs": []},
    {"name": "PointLightComponent", "kind": "class", "super": "LightComponent", "size": 1200, "align": 16, "flags": 0, "fields": [], "funcs": []},
    {"name": "MaterialInterface", "kind": "class", "super": "Object", "size": 256, "align": 8, "flags": 0, "fields": [], "funcs": []},
    {"name": "MaterialInstance", "kind": "class", "super": "MaterialInterface", "size": 768, "align": 8, "flags": 0, "fields": [
      {"name": "Parent", "type": "ObjectProperty", "sub": "MaterialInterface", "off": 368, "size": 8, "dim": 1, "flags": 0, "bit": -1}
    ], "funcs": []},
    {"name": "Texture2D", "kind": "class", "super": "Object", "size": 512, "align": 8, "flags": 0, "fields": [], "funcs": [
      {"name": "Blueprint_GetSizeX", "rva": "0x036BCFF0", "flags": 1409418241, "parms": 4}
    ]},
    {"name": "StaticMesh", "kind": "class", "super": "Object", "size": 640, "align": 8, "flags": 0, "fields": [
      {"name": "StaticMaterials", "type": "ArrayProperty", "sub": "StructProperty", "off": 360, "size": 16, "dim": 1, "flags": 0, "bit": -1}
    ], "funcs": []},
    {"name": "SkeletalMesh", "kind": "class", "super": "Object", "size": 800, "align": 8, "flags": 0, "fields": [], "funcs": []},
    {"name": "GameUserSettings", "kind": "class", "super": "Object", "size": 512, "align": 8, "flags": 0, "fields": [], "funcs": []},
    {"name": "ShooterGameUserSettings", "kind": "class", "super": "GameUserSettings", "size": 2440, "align": 8, "flags": 0, "fields": [
      {"name": "EnableDLSS", "type": "IntProperty", "sub": "", "off": 2100, "size": 4, "dim": 1, "flags": 0, "bit": -1}
    ], "funcs": []}
  ]
}"#;

        let db = SdkDb::parse_json(CLIENT_RENDER_SDK_JSON.as_bytes()).expect("parse client sdk");
        let fp = BuildFingerprint {
            ue_version: db.ue_version.clone(),
            server_exe_timestamp: 0x374B_DDC8,
            server_exe_size: 0x0D24_7000,
            client_exe_timestamp: db.exe_timestamp,
            client_exe_size: db.exe_size,
            sdk_class_count: db.stats.classes,
            sdk_struct_count: db.stats.structs,
            sdk_prop_count: db.stats.fields,
            sdk_ufunc_count: db.stats.ufuncs,
        };
        let preset: Vec<String> = DEFAULT_RENDERER_CLASSES.iter().map(|s| (*s).to_owned()).collect();
        let gen1 = generate_sdk_for_target(&db, &preset, false, &[], &[], &fp, "client").unwrap();
        let gen2 = generate_sdk_for_target(&db, &preset, false, &[], &[], &fp, "client").unwrap();
        assert_eq!(gen1, gen2, "client SDK codegen must be 100% deterministic");
        assert_eq!(gen1.stats.classes, 24);
        assert!(gen1.mod_rs.contains("sdk-client.json"));
        assert!(gen1
            .mod_rs
            .contains("pub const CLIENT_EXE_TIMESTAMP: u32 = 0x8B49_AECB;"));
        assert!(gen1.classes_rs.contains("pub struct StaticMeshComponent"));
        assert!(gen1.classes_rs.contains("pub const STATIC_MESH: usize = 0x0728;"));
        assert!(gen1.classes_rs.contains("pub struct LandscapeComponent"));
        assert!(gen1.classes_rs.contains("pub const HEIGHTMAP_TEXTURE: usize = 0x07B8;"));
        assert!(gen1.classes_rs.contains("pub struct SkeletalMeshComponent"));
        assert!(gen1
            .classes_rs
            .contains("pub const ANIM_SCRIPT_INSTANCE: usize = 0x0B00;"));
        assert!(gen1.classes_rs.contains("pub const SKELETAL_MESH: usize = 0x0728;"));
        assert!(gen1
            .ufuncs_rs
            .contains("pub const K2_GET_COMPONENT_LOCATION: u32 = 0x02CF_2FF0;"));
        assert!(gen1
            .ufuncs_rs
            .contains("pub const BLUEPRINT_GET_SIZE_X: u32 = 0x036B_CFF0;"));

        // Verify C++ `U`/`A` prefix names resolve cleanly when passed to `--classes`.
        let prefixed = vec![
            "UStaticMeshComponent".to_owned(),
            "ALandscapeProxy".to_owned(),
            "UTexture2D".to_owned(),
        ];
        let gen_pref = generate_sdk_for_target(&db, &prefixed, false, &[], &[], &fp, "client").unwrap();
        assert_eq!(gen_pref.stats.classes, 3);
        assert!(gen_pref.classes_rs.contains("pub struct StaticMeshComponent"));
        assert!(gen_pref.classes_rs.contains("pub struct LandscapeProxy"));
        assert!(gen_pref.classes_rs.contains("pub struct Texture2D"));

        // Verify `--all-classes` emits every class in the reflection DB.
        let gen_all = generate_sdk_for_target(&db, &[], true, &[], &[], &fp, "client").unwrap();
        assert_eq!(gen_all.stats.classes, 25); // includes Object
    }

    #[test]
    fn real_server_sdk_covers_all_default_renderer_classes_and_all_classes_mode() {
        let repo_root = repo_root();
        let cfg = GenConfig::discover_defaults(&repo_root);
        if !cfg.sdk_path.exists() {
            return;
        }
        let db = SdkDb::load(&cfg.sdk_path).expect("load real sdk-server.json");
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
        let renderer: Vec<String> = DEFAULT_RENDERER_CLASSES.iter().map(|s| (*s).to_owned()).collect();
        let out = generate_sdk_for_target(&db, &renderer, false, &[], &[], &fp, "client")
            .expect("generate renderer preset from real reflection schema");
        assert!(
            out.stats.classes >= 40,
            "expected >= 40 renderer classes resolved, got {}",
            out.stats.classes
        );
        assert!(out.stats.fields >= 5000);
        assert!(out.classes_rs.contains("pub struct LandscapeComponent"));
        assert!(out.classes_rs.contains("pub struct StaticMeshComponent"));
        assert!(out.classes_rs.contains("pub struct InstancedStaticMeshComponent"));
        assert!(out
            .classes_rs
            .contains("pub struct HierarchicalInstancedStaticMeshComponent"));
        assert!(out.classes_rs.contains("pub struct DirectionalLightComponent"));
        assert!(out.classes_rs.contains("pub struct MaterialInstance"));
        assert!(out.classes_rs.contains("pub struct Texture2D"));
    }
}
