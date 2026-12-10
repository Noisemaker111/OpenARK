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
    generate_sdk, BuildFingerprint, GeneratedFiles, DEFAULT_CLIENT_CVARS, DEFAULT_CORE_CLASSES,
    DEFAULT_SERVER_CVARS,
};
use crate::pak::ShippedIniGroundTruth;
use crate::sdk_json::SdkDb;

pub const DEFAULT_SERVER_EXE: &str =
    r"C:\Users\Jk101\asa-server\server\ShooterGame\Binaries\Win64\ArkAscendedServer.exe";
pub const DEFAULT_CLIENT_EXE: &str =
    r"C:\Program Files (x86)\Steam\steamapps\common\ARK Survival Ascended\ShooterGame\Binaries\Win64\ArkAscended.exe";
pub const DEFAULT_CLIENT_PAK: &str =
    r"C:\Program Files (x86)\Steam\steamapps\common\ARK Survival Ascended\ShooterGame\Content\Paks\pakchunk0-Windows.pak";
pub const DEFAULT_SERVER_PAK: &str =
    r"C:\Users\Jk101\asa-server\server\ShooterGame\Content\Paks\pakchunk0-WindowsServer.pak";

#[derive(Debug, Clone)]
pub struct GenConfig {
    pub sdk_path: PathBuf,
    pub client_index_path: Option<PathBuf>,
    pub server_index_path: Option<PathBuf>,
    pub client_exe_path: Option<PathBuf>,
    pub server_exe_path: Option<PathBuf>,
    pub client_pak_path: Option<PathBuf>,
    pub server_pak_path: Option<PathBuf>,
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

        Self {
            sdk_path,
            client_index_path,
            server_index_path,
            client_exe_path: client_exe.exists().then_some(client_exe),
            server_exe_path: server_exe.exists().then_some(server_exe),
            client_pak_path: client_pak.exists().then_some(client_pak),
            server_pak_path: server_pak.exists().then_some(server_pak),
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
            let cvars = idx.resolve_cvars(
                DEFAULT_CLIENT_CVARS,
                cfg.client_exe_path.as_deref(),
                &client_ini,
            );
            (cvars, idx.header.timestamp, idx.header.size_of_image)
        }
        _ => (Vec::new(), 0, 0),
    };

    let (server_cvars, server_ts, server_size) = match &cfg.server_index_path {
        Some(path) if path.exists() => {
            let idx = AsaIndexReader::open(path)?;
            let cvars = idx.resolve_cvars(
                DEFAULT_SERVER_CVARS,
                cfg.server_exe_path.as_deref(),
                &server_ini,
            );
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
            ecvf_flags: 0x60,
            help_text: "Texture streaming pool size".to_owned(),
            write_controller_rvas: vec![],
            provenance: crate::provenance::ProvenanceDecision {
                class: crate::provenance::ProvenanceClass::PoolBudget,
                reason: "r.Streaming.* texture/mesh residency & eviction budget subsystem"
                    .to_owned(),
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
        assert!(run1.classes_rs.contains("pub unsafe fn targeting_team(ptr: *const u8) -> Option<i32>"));
        assert!(run1.classes_rs.contains("pub const ENABLE_DLSS: usize = 0x0834;"));
        assert!(run1.classes_rs.contains("pub const SUPER_RESOLUTION_QUALITY_LEVEL: usize = 0x0844;"));
        assert!(run1.ufuncs_rs.contains("pub const ABORT_CURRENT_MOVE_TO: u32 = 0x04F3_E450;"));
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
        let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
        let repo_root = manifest_dir.parent().unwrap().parent().unwrap();
        let cfg = GenConfig::discover_defaults(repo_root);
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

        let ini_gt = ShippedIniGroundTruth::load_from_pak(pak_path)
            .expect("load shipped INIs from pakchunk0-Windows.pak");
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
            ("r.VolumetricCloud.EmptySpaceSkipping", crate::asaindex::CvarRustType::I32),
            ("r.VolumetricRenderTarget.Mode", crate::asaindex::CvarRustType::I32),
            ("r.VolumetricFog.ConservativeDepth", crate::asaindex::CvarRustType::I32),
            ("fx.Niagara.Scalability.VisibilityCulling", crate::asaindex::CvarRustType::I32),
            ("fx.Niagara.AllowVisibilityCullingForDynamicBounds", crate::asaindex::CvarRustType::I32),
            ("r.Streaming.LimitPoolSizeToVRAM", crate::asaindex::CvarRustType::I32),
            ("D3D12.AdjustTexturePoolSizeBasedOnBudget", crate::asaindex::CvarRustType::I32),
            ("wp.Runtime.ForceRuntimeSpatialHashZCulling", crate::asaindex::CvarRustType::I32),
            ("r.LumenScene.GlobalSDF.Resolution", crate::asaindex::CvarRustType::I32),
            ("r.AOGlobalDistanceField.NumClipmaps", crate::asaindex::CvarRustType::I32),
            ("r.RenderTargetPoolMin", crate::asaindex::CvarRustType::I32),
            ("r.LumenScene.SurfaceCache.AtlasSize", crate::asaindex::CvarRustType::I32),
            ("r.LumenScene.SurfaceCache.NumFramesToKeepUnusedPages", crate::asaindex::CvarRustType::I32),
            ("r.Shadow.Virtual.SMRT.RayCountDirectional", crate::asaindex::CvarRustType::I32),
            ("r.Shadow.Virtual.SMRT.RayCountLocal", crate::asaindex::CvarRustType::I32),
            ("r.VolumetricCloud.ViewRaySampleMaxCount", crate::asaindex::CvarRustType::F32),
            ("r.VolumetricCloud.StepSizeOnZeroConservativeDensity", crate::asaindex::CvarRustType::I32),
            ("r.VT.PoolSizeScale", crate::asaindex::CvarRustType::F32),
            ("r.Nanite.Streaming.StreamingPoolSize", crate::asaindex::CvarRustType::I32),
            ("r.Nanite.CoarseStreamingMeshMemoryPoolSizeInMB", crate::asaindex::CvarRustType::I32),
            ("r.Shadow.Virtual.Clipmap.WPODisableDistance.LodBias", crate::asaindex::CvarRustType::I32),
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
            ("r.VolumetricRenderTarget.PreferAsyncCompute", crate::asaindex::CvarRustType::I32),
            ("r.VolumetricCloud.ApplyFogLate", crate::asaindex::CvarRustType::I32),
            ("r.Lumen.WaveOps", crate::asaindex::CvarRustType::I32),
            ("r.Lumen.AsyncCompute", crate::asaindex::CvarRustType::I32),
            ("r.Lumen.DiffuseIndirect.AsyncCompute", crate::asaindex::CvarRustType::I32),
            ("r.Lumen.Reflections.AsyncCompute", crate::asaindex::CvarRustType::I32),
            ("r.LumenScene.Lighting.AsyncCompute", crate::asaindex::CvarRustType::I32),
            ("r.LumenScene.SurfaceCache.CullUndergroundTexels", crate::asaindex::CvarRustType::I32),
            ("r.LumenScene.SurfaceCache.MeshCardsCullFaces", crate::asaindex::CvarRustType::I32),
            ("r.Lumen.TranslucencyReflections.HZBOcclusionTest", crate::asaindex::CvarRustType::I32),
            ("r.Lumen.RadianceCache.SortTraceTiles", crate::asaindex::CvarRustType::I32),
            ("r.Shadow.Virtual.Cache.InvalidateUseHZB", crate::asaindex::CvarRustType::I32),
            ("r.Shadow.Virtual.Cache.CPUCullInvalidationsOutsideLightRadius", crate::asaindex::CvarRustType::I32),
            ("r.Shadow.Virtual.Cache.ForceInvalidateDirectional", crate::asaindex::CvarRustType::I32),
            ("r.Shadow.Virtual.UseReceiverMaskLocal", crate::asaindex::CvarRustType::I32),
            ("r.Shadow.Virtual.NonNanite.UseHZB", crate::asaindex::CvarRustType::I32),
            // Wave 9 queue-scheduling candidates (probed live by `ASA_GPU_PASS_PROBE`).
            ("r.RDG.AsyncCompute", crate::asaindex::CvarRustType::I32),
            ("r.RDG.AsyncComputeTransientAliasing", crate::asaindex::CvarRustType::I32),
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
            &[("r.LumenScene.SurfaceCache.CardMaxTexelDensity", crate::asaindex::CvarRustType::F32)],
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
