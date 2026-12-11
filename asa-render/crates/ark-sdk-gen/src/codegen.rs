// codegen.rs — Deterministic zero-dependency Rust SDK emitter (classes.rs, ufuncs.rs, cvars.rs, mod.rs).

use std::collections::{BTreeMap, HashSet};
use std::fmt::Write as _;

use crate::asaindex::{CvarRustType, ResolvedCvar};
use crate::sdk_json::{SdkDb, SdkField, SdkFunc, SdkType};

/// Default curated set of core gameplay/perf/server/client UE 5.8.3 classes (`--preset core`, default for `--target server`).
/// Any subset (or additional classes from the 12,345 UClasses) can be selected via `--classes`, `--preset`, or `--all-classes`.
pub const DEFAULT_CORE_CLASSES: &[&str] = &[
    "PrimalDinoCharacter",
    "PrimalActor",
    "ShooterGameUserSettings",
    "ShooterCharacter",
    "ShooterPlayerController",
    "ShooterGameMode",
    "ShooterGameState",
    "PrimalWorldSettings",
    "WorldSettings",
    "HibernationManager",
    "NPCZoneManager",
    "WorldPartition",
    "CharacterMovementComponent",
    "PrimitiveComponent",
    "SkeletalMeshComponent",
    "RecastNavMesh",
    "PrimalStructure",
];

/// Full client rendering/world/streaming/animation/networking UE 5.8.3 preset (`--preset renderer`, default for `--target client`).
/// Covers every reflected UObject class needed by the Vulkan renderer, scene extractor, animation/physics/net bridges, and settings UI.
pub const DEFAULT_RENDERER_CLASSES: &[&str] = &[
    // Engine, World, Level, Actor
    "Engine",
    "GameEngine",
    "World",
    "Level",
    "Actor",
    "WorldSettings",
    "PrimalWorldSettings",
    "WorldPartition",
    // Scene & Primitive Components
    "ActorComponent",
    "SceneComponent",
    "PrimitiveComponent",
    "MeshComponent",
    // Static & Instanced Meshes
    "StaticMeshComponent",
    "InstancedStaticMeshComponent",
    "HierarchicalInstancedStaticMeshComponent",
    "StaticMesh",
    // Skeletal & Skinned Meshes + Animation
    "SkinnedMeshComponent",
    "SkeletalMeshComponent",
    "SkeletalMesh",
    "AnimInstance",
    // Landscape & Water
    "LandscapeProxy",
    "LandscapeComponent",
    "LandscapeHeightfieldCollisionComponent",
    "WaterMeshComponent",
    // Lighting
    "LightComponentBase",
    "LightComponent",
    "LocalLightComponent",
    "DirectionalLightComponent",
    "PointLightComponent",
    "SpotLightComponent",
    "SkyLightComponent",
    // Materials & Textures
    "MaterialInterface",
    "Material",
    "MaterialInstance",
    "Texture",
    "Texture2D",
    // Settings, Character, Movement, Networking
    "GameUserSettings",
    "ShooterGameUserSettings",
    "CharacterMovementComponent",
    "NetDriver",
    "ActorChannel",
    "PrimalActor",
    "PrimalDinoCharacter",
    "ShooterCharacter",
    "ShooterPlayerController",
];

/// Default core client CVars extracted directly from `ArkAscended-*.asaindex` (zero manual wrapper RVAs).
/// Includes active Tier 0/1/2 CVars plus historical regression CVars so their non-`SchedulingOrCache`
/// compile-time phantom types are statically verified in `asa-sdk`.
pub const DEFAULT_CLIENT_CVARS: &[(&str, CvarRustType)] = &[
    // Data / Texture & Mesh Streaming / VRAM stability
    ("r.Streaming.PoolSize", CvarRustType::I32),
    ("r.Streaming.UseFixedPoolSize", CvarRustType::I32),
    ("r.Streaming.LimitPoolSizeToVRAM", CvarRustType::I32),
    ("r.Streaming.HiddenPrimitiveScale", CvarRustType::F32),
    ("r.Streaming.FramesForFullUpdate", CvarRustType::I32),
    ("r.Streaming.DropMips", CvarRustType::I32),
    ("r.Streaming.MaxTempMemoryAllowed", CvarRustType::I32),
    ("r.Streaming.PoolSizeForMeshes", CvarRustType::I32),
    ("D3D12.AdjustTexturePoolSizeBasedOnBudget", CvarRustType::I32),
    ("r.VT.PoolSizeScale", CvarRustType::F32),
    ("r.Nanite.Streaming.StreamingPoolSize", CvarRustType::I32),
    ("r.Nanite.CoarseStreamingMeshMemoryPoolSizeInMB", CvarRustType::I32),
    ("r.RenderTargetPoolMin", CvarRustType::I32),
    ("s.IoDispatcherCacheSizeMB", CvarRustType::I32),
    ("wp.Runtime.ForceRuntimeSpatialHashZCulling", CvarRustType::I32),
    // Tensor DLSS / Upscaling / AA / FSR Frame Gen / Reflex
    ("r.ScreenPercentage", CvarRustType::F32),
    ("r.NGX.Enable", CvarRustType::I32),
    ("r.NGX.DLSS.Enable", CvarRustType::I32),
    ("r.NGX.DLSS.Preset", CvarRustType::I32),
    ("r.FidelityFX.FI.Enabled", CvarRustType::I32),
    ("r.FidelityFX.FI.OverrideSwapChainDX12", CvarRustType::I32),
    ("r.FidelityFX.FI.UpdateGlobalFrameTime", CvarRustType::I32),
    ("r.FidelityFX.FI.AllowAsyncWorkloads", CvarRustType::I32),
    ("t.Streamline.Reflex.Enable", CvarRustType::I32),
    ("t.Streamline.Reflex.Mode", CvarRustType::I32),
    ("r.AntiAliasingMethod", CvarRustType::I32),
    ("r.TemporalAA.Upscaler", CvarRustType::I32),
    ("r.TemporalAA.Upsampling", CvarRustType::I32),
    // GPU Visibility / HZB / Clouds / Bloom / Lumen / VSM
    ("r.HZBOcclusion", CvarRustType::I32),
    ("r.SceneDepthHZBAsyncCompute", CvarRustType::I32),
    ("r.Bloom.AsyncCompute", CvarRustType::I32),
    ("r.VolumetricRenderTarget.PreferAsyncCompute", CvarRustType::I32),
    ("r.VolumetricRenderTarget.Mode", CvarRustType::I32),
    ("r.VolumetricCloud.ApplyFogLate", CvarRustType::I32),
    ("r.VolumetricCloud.EmptySpaceSkipping", CvarRustType::I32),
    ("r.VolumetricCloud.ViewRaySampleMaxCount", CvarRustType::F32),
    ("r.VolumetricCloud.StepSizeOnZeroConservativeDensity", CvarRustType::I32),
    ("r.VolumetricFog.ConservativeDepth", CvarRustType::I32),
    ("r.Lumen.WaveOps", CvarRustType::I32),
    ("r.Lumen.AsyncCompute", CvarRustType::I32),
    ("r.Lumen.DiffuseIndirect.AsyncCompute", CvarRustType::I32),
    ("r.Lumen.Reflections.AsyncCompute", CvarRustType::I32),
    ("r.LumenScene.Lighting.AsyncCompute", CvarRustType::I32),
    ("r.LumenScene.SurfaceCache.CullUndergroundTexels", CvarRustType::I32),
    ("r.LumenScene.SurfaceCache.MeshCardsCullFaces", CvarRustType::I32),
    ("r.LumenScene.SurfaceCache.Feedback", CvarRustType::I32),
    ("r.LumenScene.SurfaceCache.AtlasSize", CvarRustType::I32),
    ("r.LumenScene.SurfaceCache.NumFramesToKeepUnusedPages", CvarRustType::I32),
    ("r.LumenScene.GlobalSDF.Resolution", CvarRustType::I32),
    ("r.AOGlobalDistanceField.NumClipmaps", CvarRustType::I32),
    ("r.Lumen.TranslucencyReflections.HZBOcclusionTest", CvarRustType::I32),
    ("r.Lumen.ScreenProbeGather.ShortRangeAO.HorizonSearch", CvarRustType::I32),
    ("r.Lumen.RadianceCache.SortTraceTiles", CvarRustType::I32),
    ("r.Shadow.Virtual.Cache.InvalidateUseHZB", CvarRustType::I32),
    ("r.Shadow.Virtual.Cache.CPUCullInvalidationsOutsideLightRadius", CvarRustType::I32),
    ("r.Shadow.Virtual.Cache.ForceInvalidateDirectional", CvarRustType::I32),
    ("r.Shadow.Virtual.UseReceiverMaskLocal", CvarRustType::I32),
    ("r.Shadow.Virtual.NonNanite.UseHZB", CvarRustType::I32),
    ("r.Shadow.Virtual.DynamicHZB", CvarRustType::I32),
    ("r.Shadow.Virtual.SMRT.RayCountDirectional", CvarRustType::I32),
    ("r.Shadow.Virtual.SMRT.RayCountLocal", CvarRustType::I32),
    ("r.Shadow.Virtual.Clipmap.WPODisableDistance", CvarRustType::I32),
    ("r.Shadow.Virtual.Clipmap.WPODisableDistance.LodBias", CvarRustType::I32),
    ("r.Shadow.Virtual.Cache.FramesStaticThreshold", CvarRustType::I32),
    // Niagara simulation culling (historically regressed foliage/fluid sims -> non-SchedulingOrCache)
    ("fx.Niagara.Scalability.VisibilityCulling", CvarRustType::I32),
    ("fx.Niagara.AllowVisibilityCullingForDynamicBounds", CvarRustType::I32),
    // Animations / URO / Budget Allocator
    ("a.URO.Enable", CvarRustType::I32),
    ("a.Budget.Enabled", CvarRustType::I32),
    ("a.Budget.ComponentsWithZeroSigAreNonRendered", CvarRustType::I32),
    ("a.Budget.MaintainReduceWorkWhenOffScreen", CvarRustType::I32),
    ("a.Budget.ForceTickWhenComponentExitsOffScreen", CvarRustType::I32),
];

/// Default core dedicated-server CVars extracted directly from `ArkAscendedServer-*.asaindex`.
pub const DEFAULT_SERVER_CVARS: &[(&str, CvarRustType)] = &[
    ("s.IoDispatcherCacheSizeMB", CvarRustType::I32),
    ("s.IoDispatcherBufferMemoryMB", CvarRustType::I32),
    ("s.IoDispatcherBufferSizeKB", CvarRustType::I32),
    ("s.IoDispatcherDecompressOnIdle", CvarRustType::I32),
    ("TaskGraph.OversubscriptionRatio", CvarRustType::F32),
    ("TaskGraph.NumForegroundWorkers", CvarRustType::I32),
    ("ark.OnLoadResyncHibernation", CvarRustType::I32),
    ("structurehibernation.AwakenMaxFrameMs", CvarRustType::F32),
    ("structurehibernation.AwakenNearRadius", CvarRustType::F32),
    ("structurehibernation.AwakenBudgetScale", CvarRustType::F32),
    ("wp.Runtime.ForceRuntimeSpatialHashZCulling", CvarRustType::I32),
    ("gc.TimeBetweenPurgingPendingKillObjects", CvarRustType::F32),
    ("gc.TimeBetweenPurgingPendingKillObjectsOnIdleServerMultiplier", CvarRustType::F32),
    ("p.Chaos.Solver.UseCCD", CvarRustType::Bool),
    ("p.Chaos.Solver.UseMACD", CvarRustType::Bool),
    ("a.URO.Enable", CvarRustType::I32),
];

#[derive(Debug, Clone)]
pub struct BuildFingerprint {
    pub ue_version: String,
    pub server_exe_timestamp: u32,
    pub server_exe_size: u32,
    pub client_exe_timestamp: u32,
    pub client_exe_size: u32,
    pub sdk_class_count: usize,
    pub sdk_struct_count: usize,
    pub sdk_prop_count: usize,
    pub sdk_ufunc_count: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GeneratedFiles {
    pub mod_rs: String,
    pub classes_rs: String,
    pub ufuncs_rs: String,
    pub cvars_rs: String,
    pub stats: GenStats,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct GenStats {
    pub classes: usize,
    pub fields: usize,
    pub typed_accessors: usize,
    pub ufuncs: usize,
    pub client_cvars: usize,
    pub server_cvars: usize,
}

/// Convert UE PascalCase / dotted CVar names into clean Rust `snake_case`.
pub fn to_snake_case(input: &str) -> String {
    let chars: Vec<char> = input.chars().collect();
    let mut out = String::with_capacity(input.len() + 8);
    let mut prev_is_sep = true;

    for i in 0..chars.len() {
        let c = chars[i];
        if !c.is_ascii_alphanumeric() {
            if !prev_is_sep && !out.is_empty() {
                out.push('_');
                prev_is_sep = true;
            }
            continue;
        }
        if c.is_ascii_uppercase() {
            let prev = if i > 0 { Some(chars[i - 1]) } else { None };
            let next = if i + 1 < chars.len() {
                Some(chars[i + 1])
            } else {
                None
            };
            let need_sep = !prev_is_sep
                && !out.is_empty()
                && match prev {
                    Some(p) if p.is_ascii_lowercase() => true,
                    Some(p) if p.is_ascii_uppercase() => {
                        matches!(next, Some(n) if n.is_ascii_lowercase())
                    }
                    Some(p) if p.is_ascii_digit() => {
                        // Keep `D3D12` together as `d3d12`, split `3DWorld` -> `3d_world`
                        matches!(next, Some(n) if n.is_ascii_lowercase())
                    }
                    _ => false,
                };
            if need_sep {
                out.push('_');
            }
            out.push(c.to_ascii_lowercase());
            prev_is_sep = false;
        } else {
            out.push(c.to_ascii_lowercase());
            prev_is_sep = false;
        }
    }

    let trimmed = out.trim_matches('_').to_owned();
    if trimmed.is_empty() {
        return "unnamed".to_owned();
    }
    if trimmed.as_bytes()[0].is_ascii_digit() {
        return format!("_{trimmed}");
    }
    escape_rust_keyword(&trimmed)
}

pub fn to_screaming_snake(input: &str) -> String {
    let s = to_snake_case(input).to_ascii_uppercase();
    // Handle keywords that collide even in uppercase (SELF)
    match s.as_str() {
        "SELF" => "SELF_".to_owned(),
        _ => s,
    }
}

pub fn sanitize_type_ident(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for c in input.chars() {
        if c.is_ascii_alphanumeric() || c == '_' {
            out.push(c);
        } else {
            out.push('_');
        }
    }
    if out.is_empty() {
        return "UnnamedType".to_owned();
    }
    if out.as_bytes()[0].is_ascii_digit() {
        out.insert(0, '_');
    }
    if out == "Self" {
        out.push('_');
    }
    out
}

fn escape_rust_keyword(ident: &str) -> String {
    match ident {
        "as" | "async" | "await" | "become" | "box" | "break" | "const" | "continue" | "crate"
        | "do" | "dyn" | "else" | "enum" | "extern" | "false" | "final" | "fn" | "for" | "if"
        | "impl" | "in" | "let" | "loop" | "macro" | "match" | "mod" | "move" | "mut"
        | "override" | "priv" | "pub" | "ref" | "return" | "self" | "static" | "struct"
        | "super" | "trait" | "true" | "try" | "type" | "typeof" | "unsafe" | "unsized" | "use"
        | "virtual" | "where" | "while" | "yield" | "abstract" | "gen" => format!("{ident}_"),
        _ => ident.to_owned(),
    }
}

fn fmt_hex_u32(v: u32) -> String {
    let hi = (v >> 16) & 0xFFFF;
    let lo = v & 0xFFFF;
    format!("0x{hi:04X}_{lo:04X}")
}

fn fmt_hex_usize(v: usize) -> String {
    if v <= 0xFFFF {
        format!("0x{v:04X}")
    } else {
        let hi = v >> 16;
        let lo = v & 0xFFFF;
        format!("0x{hi:X}_{lo:04X}")
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum MappedFieldKind {
    Scalar(&'static str),
    Bool { byte_off: usize, mask: u8 },
    Opaque,
}

fn classify_field(f: &SdkField) -> MappedFieldKind {
    if f.offset < 0 || f.array_dim != 1 {
        return MappedFieldKind::Opaque;
    }
    match f.prop_type.as_str() {
        "BoolProperty" if f.bool_mask >= 0 => {
            let byte_off = ((f.bool_mask >> 8) & 0xFF) as usize;
            let mask = (f.bool_mask & 0xFF) as u8;
            if mask == 0 {
                MappedFieldKind::Opaque
            } else {
                MappedFieldKind::Bool { byte_off, mask }
            }
        }
        "IntProperty" if f.size == 4 => MappedFieldKind::Scalar("i32"),
        "UInt32Property" if f.size == 4 => MappedFieldKind::Scalar("u32"),
        "Int64Property" if f.size == 8 => MappedFieldKind::Scalar("i64"),
        "UInt64Property" if f.size == 8 => MappedFieldKind::Scalar("u64"),
        "Int16Property" if f.size == 2 => MappedFieldKind::Scalar("i16"),
        "UInt16Property" if f.size == 2 => MappedFieldKind::Scalar("u16"),
        "Int8Property" if f.size == 1 => MappedFieldKind::Scalar("i8"),
        "ByteProperty" if f.size == 1 => MappedFieldKind::Scalar("u8"),
        "FloatProperty" if f.size == 4 => MappedFieldKind::Scalar("f32"),
        "DoubleProperty" if f.size == 8 => MappedFieldKind::Scalar("f64"),
        "EnumProperty" => match f.size {
            1 => MappedFieldKind::Scalar("u8"),
            2 => MappedFieldKind::Scalar("u16"),
            4 => MappedFieldKind::Scalar("u32"),
            8 => MappedFieldKind::Scalar("u64"),
            _ => MappedFieldKind::Opaque,
        },
        "ObjectProperty" | "ClassProperty" if f.size == 8 => MappedFieldKind::Scalar("*mut u8"),
        "NameProperty" if f.size == 8 => MappedFieldKind::Scalar("crate::FName"),
        "ArrayProperty" if f.size == 16 => MappedFieldKind::Scalar("crate::TArrayRaw"),
        "StructProperty" => match (f.sub_type.as_str(), f.size) {
            ("Vector", 24) => MappedFieldKind::Scalar("crate::FVector"),
            ("Rotator", 24) => MappedFieldKind::Scalar("crate::FRotator"),
            ("Quat", 32) => MappedFieldKind::Scalar("crate::FQuat"),
            _ => MappedFieldKind::Opaque,
        },
        _ => MappedFieldKind::Opaque,
    }
}

/// Resolve all fields (own + inherited via SuperStruct chain, child-wins on duplicate name),
/// sorted deterministically by `(offset, bool_mask, name)`.
fn collect_class_fields<'a>(db: &'a SdkDb, ty: &'a SdkType) -> Vec<(&'a str, &'a SdkField)> {
    let mut seen_lower = HashSet::new();
    let mut out = Vec::new();
    for ancestor in db.super_chain(ty) {
        for f in &ancestor.fields {
            if f.offset < 0 {
                continue;
            }
            if seen_lower.insert(f.name.to_ascii_lowercase()) {
                out.push((ancestor.name.as_str(), f));
            }
        }
    }
    out.sort_by(|a, b| {
        a.1.offset
            .cmp(&b.1.offset)
            .then_with(|| a.1.bool_mask.cmp(&b.1.bool_mask))
            .then_with(|| a.1.name.cmp(&b.1.name))
    });
    out
}

/// Resolve own native UFunctions (`rva != 0`), sorted deterministically by `(name, rva)`.
fn collect_class_ufuncs<'a>(ty: &'a SdkType) -> Vec<&'a SdkFunc> {
    let mut out: Vec<&SdkFunc> = ty.funcs.iter().filter(|u| u.rva != 0).collect();
    out.sort_by(|a, b| a.name.cmp(&b.name).then_with(|| a.rva.cmp(&b.rva)));
    out
}

/// Resolve a requested UE class name in `SdkDb`, accepting both reflection names (`StaticMeshComponent`)
/// and C++ prefix names (`UStaticMeshComponent`, `ALandscapeProxy`).
fn resolve_class_in_db<'a>(db: &'a SdkDb, requested: &str) -> Option<&'a SdkType> {
    if let Some(ty) = db.get_exact(requested) {
        return Some(ty);
    }
    let bytes = requested.as_bytes();
    if bytes.len() >= 2
        && matches!(bytes[0], b'U' | b'A')
        && bytes[1].is_ascii_uppercase()
    {
        return db.get_exact(&requested[1..]);
    }
    None
}

/// Generate all 4 deterministic Rust SDK source files in memory (server target formatting).
pub fn generate_sdk(
    db: &SdkDb,
    selected_classes: &[String],
    client_cvars: &[ResolvedCvar],
    server_cvars: &[ResolvedCvar],
    fp: &BuildFingerprint,
) -> Result<GeneratedFiles, String> {
    generate_sdk_for_target(db, selected_classes, false, client_cvars, server_cvars, fp, "server")
}

/// Generate all 4 deterministic Rust SDK source files in memory for `"server"` or `"client"`.
/// When `all_classes` is `true`, emits every `kind == "class"` present in `db` in deterministic sorted order.
pub fn generate_sdk_for_target(
    db: &SdkDb,
    selected_classes: &[String],
    all_classes: bool,
    client_cvars: &[ResolvedCvar],
    server_cvars: &[ResolvedCvar],
    fp: &BuildFingerprint,
    target_name: &str,
) -> Result<GeneratedFiles, String> {
    // Resolve requested classes in exact deterministic order (deduplicating case-insensitively).
    let mut classes: Vec<&SdkType> = Vec::new();
    let mut seen_cls = HashSet::new();
    if all_classes {
        let mut all: Vec<&SdkType> = db.types.iter().filter(|t| t.kind == "class").collect();
        all.sort_by(|a, b| a.name.cmp(&b.name));
        for ty in all {
            if seen_cls.insert(ty.name.to_ascii_lowercase()) {
                classes.push(ty);
            }
        }
    } else {
        for name in selected_classes {
            if let Some(ty) = resolve_class_in_db(db, name) {
                if seen_cls.insert(ty.name.to_ascii_lowercase()) {
                    classes.push(ty);
                }
            }
        }
    }

    let mut stats = GenStats {
        classes: classes.len(),
        client_cvars: client_cvars.len(),
        server_cvars: server_cvars.len(),
        ..Default::default()
    };

    let classes_rs = emit_classes_rs(db, &classes, &mut stats);
    let ufuncs_rs = emit_ufuncs_rs(&classes, &mut stats);
    let cvars_rs = emit_cvars_rs(client_cvars, server_cvars);
    let mod_rs = emit_mod_rs(fp, &stats, target_name);

    Ok(GeneratedFiles {
        mod_rs,
        classes_rs,
        ufuncs_rs,
        cvars_rs,
        stats,
    })
}

fn emit_mod_rs(fp: &BuildFingerprint, stats: &GenStats, target_name: &str) -> String {
    let mut s = String::with_capacity(2048);
    let (regen_cmd, sdk_file) = if target_name == "client" {
        (
            "cargo run --release -p ark-sdk-gen -- --target client",
            "sdk-client.json",
        )
    } else {
        ("cargo run --release -p ark-sdk-gen", "sdk-server.json")
    };
    writeln!(
        s,
        "// @generated by ark-sdk-gen — DO NOT EDIT BY HAND.\n\
         // Regenerate in <1 s: `{regen_cmd}`\n\
         \n\
         #![allow(dead_code, clippy::all)]\n\
         \n\
         pub mod classes;\n\
         pub mod cvars;\n\
         pub mod ufuncs;\n\
         \n\
         /// Unreal Engine version string recorded in `{sdk_file}`.\n\
         pub const UE_VERSION: &str = {:?};\n\
         /// PE32+ `TimeDateStamp` of `ArkAscendedServer.exe`.\n\
         pub const SERVER_EXE_TIMESTAMP: u32 = {};\n\
         /// PE32+ `SizeOfImage` of `ArkAscendedServer.exe`.\n\
         pub const SERVER_EXE_SIZE: u32 = {};\n\
         /// PE32+ `TimeDateStamp` of `ArkAscended.exe`.\n\
         pub const CLIENT_EXE_TIMESTAMP: u32 = {};\n\
         /// PE32+ `SizeOfImage` of `ArkAscended.exe`.\n\
         pub const CLIENT_EXE_SIZE: u32 = {};\n\
         \n\
         /// Total UE reflection inventory present in `{sdk_file}`.\n\
         pub const SDK_CLASS_COUNT: usize = {};\n\
         pub const SDK_STRUCT_COUNT: usize = {};\n\
         pub const SDK_PROP_COUNT: usize = {};\n\
         pub const SDK_UFUNC_COUNT: usize = {};\n\
         \n\
         /// Counts emitted into this generated Rust SDK crate.\n\
         pub const GENERATED_CLASS_COUNT: usize = {};\n\
         pub const GENERATED_FIELD_COUNT: usize = {};\n\
         pub const GENERATED_TYPED_ACCESSOR_COUNT: usize = {};\n\
         pub const GENERATED_UFUNC_COUNT: usize = {};\n\
         pub const GENERATED_CLIENT_CVAR_COUNT: usize = {};\n\
         pub const GENERATED_SERVER_CVAR_COUNT: usize = {};",
        fp.ue_version,
        fmt_hex_u32(fp.server_exe_timestamp),
        fmt_hex_u32(fp.server_exe_size),
        fmt_hex_u32(fp.client_exe_timestamp),
        fmt_hex_u32(fp.client_exe_size),
        fp.sdk_class_count,
        fp.sdk_struct_count,
        fp.sdk_prop_count,
        fp.sdk_ufunc_count,
        stats.classes,
        stats.fields,
        stats.typed_accessors,
        stats.ufuncs,
        stats.client_cvars,
        stats.server_cvars,
    )
    .unwrap();
    s
}

fn emit_classes_rs(db: &SdkDb, classes: &[&SdkType], stats: &mut GenStats) -> String {
    let mut s = String::with_capacity(512 * 1024);
    s.push_str(
        "// @generated by ark-sdk-gen — DO NOT EDIT BY HAND.\n\
         // Typed UE 5.8.3 class wrappers, exact byte offsets, and null-checked field accessors.\n\n\
         #![allow(dead_code, non_snake_case, non_upper_case_globals, clippy::all)]\n\n",
    );

    let mut used_structs: HashSet<String> = HashSet::with_capacity(classes.len());
    for &ty in classes {
        let mut struct_ident = sanitize_type_ident(&ty.name);
        if !used_structs.insert(struct_ident.clone()) {
            let mut n = 2usize;
            while !used_structs.insert(format!("{struct_ident}_{n}")) {
                n += 1;
            }
            struct_ident = format!("{struct_ident}_{n}");
        }
        let chain: Vec<&str> = db
            .super_chain(ty)
            .into_iter()
            .map(|c| c.name.as_str())
            .collect();
        let fields = collect_class_fields(db, ty);
        stats.fields += fields.len();

        writeln!(
            s,
            "/// UE 5.8.3 `{}` (`size=0x{:X}`, `align={}`, chain: `{}`).\n\
             #[repr(transparent)]\n\
             #[derive(Debug, Clone, Copy, PartialEq, Eq)]\n\
             pub struct {struct_ident}(pub *mut u8);\n\n\
             impl {struct_ident} {{\n\
             \x20   pub const CLASS_NAME: &'static str = {:?};\n\
             \x20   pub const SUPER_NAME: &'static str = {:?};\n\
             \x20   pub const SIZE: usize = {};\n\
             \x20   pub const ALIGN: usize = {};\n\n\
             \x20   #[inline]\n\
             \x20   pub fn from_ptr(ptr: *mut u8) -> Option<Self> {{\n\
             \x20       if ptr.is_null() {{ None }} else {{ Some(Self(ptr)) }}\n\
             \x20   }}\n\n\
             \x20   #[inline]\n\
             \x20   pub const fn as_ptr(self) -> *mut u8 {{\n\
             \x20       self.0\n\
             \x20   }}\n",
            ty.name,
            ty.size,
            ty.align,
            chain.join(" : "),
            ty.name,
            ty.super_name,
            fmt_hex_usize(ty.size.max(0) as usize),
            ty.align,
        )
        .unwrap();

        let mut used_consts: HashSet<String> = HashSet::from([
            "CLASS_NAME".into(),
            "SUPER_NAME".into(),
            "SIZE".into(),
            "ALIGN".into(),
        ]);
        let mut used_methods: HashSet<String> =
            HashSet::from(["from_ptr".into(), "as_ptr".into()]);

        for (owner, f) in fields {
            let kind = classify_field(f);
            let effective_offset = match kind {
                MappedFieldKind::Bool { byte_off, .. } => (f.offset as usize) + byte_off,
                _ => f.offset as usize,
            };

            let mut const_name = to_screaming_snake(&f.name);
            if !used_consts.insert(const_name.clone()) {
                const_name = format!("{const_name}_AT_{effective_offset:X}");
                let mut n = 2usize;
                while !used_consts.insert(const_name.clone()) {
                    const_name = format!("{const_name}_{n}");
                    n += 1;
                }
            }

            let mut method_name = to_snake_case(&f.name);
            if used_methods.contains(&method_name)
                || used_methods.contains(&format!("set_{method_name}"))
                || used_methods.contains(&format!("{method_name}_ptr"))
            {
                method_name = format!("{method_name}_at_{effective_offset:x}");
                let mut n = 2usize;
                while used_methods.contains(&method_name) {
                    method_name = format!("{method_name}_{n}");
                    n += 1;
                }
            }

            let owner_note = if owner != ty.name {
                format!(" [inherited from {owner}]")
            } else {
                String::new()
            };

            match kind {
                MappedFieldKind::Scalar(rust_ty) => {
                    stats.typed_accessors += 1;
                    used_methods.insert(method_name.clone());
                    let setter = format!("set_{method_name}");
                    used_methods.insert(setter.clone());

                    writeln!(
                        s,
                        "    /// `{}::{}` (`{}`, sz={}){owner_note}\n\
                         \x20   pub const {const_name}: usize = {};\n\
                         \x20   #[inline]\n\
                         \x20   pub unsafe fn {method_name}(ptr: *const u8) -> Option<{rust_ty}> {{\n\
                         \x20       crate::read_field::<{rust_ty}>(ptr, Self::{const_name})\n\
                         \x20   }}\n\
                         \x20   #[inline]\n\
                         \x20   pub unsafe fn {setter}(ptr: *mut u8, value: {rust_ty}) -> bool {{\n\
                         \x20       crate::write_field::<{rust_ty}>(ptr, Self::{const_name}, value)\n\
                         \x20   }}",
                        ty.name,
                        f.name,
                        f.prop_type,
                        f.size,
                        fmt_hex_usize(effective_offset),
                    )
                    .unwrap();
                }
                MappedFieldKind::Bool { mask, .. } => {
                    stats.typed_accessors += 1;
                    let mut mask_const = format!("{const_name}_MASK");
                    if !used_consts.insert(mask_const.clone()) {
                        mask_const = format!("{const_name}_BITMASK_{mask:02X}");
                        used_consts.insert(mask_const.clone());
                    }
                    used_methods.insert(method_name.clone());
                    let setter = format!("set_{method_name}");
                    used_methods.insert(setter.clone());

                    writeln!(
                        s,
                        "    /// `{}::{}` (`BoolProperty`, mask=0x{mask:02X}){owner_note}\n\
                         \x20   pub const {const_name}: usize = {};\n\
                         \x20   pub const {mask_const}: u8 = 0x{mask:02X};\n\
                         \x20   #[inline]\n\
                         \x20   pub unsafe fn {method_name}(ptr: *const u8) -> Option<bool> {{\n\
                         \x20       crate::read_bool_bit(ptr, Self::{const_name}, Self::{mask_const})\n\
                         \x20   }}\n\
                         \x20   #[inline]\n\
                         \x20   pub unsafe fn {setter}(ptr: *mut u8, value: bool) -> bool {{\n\
                         \x20       crate::write_bool_bit(ptr, Self::{const_name}, Self::{mask_const}, value)\n\
                         \x20   }}",
                        ty.name,
                        f.name,
                        fmt_hex_usize(effective_offset),
                    )
                    .unwrap();
                }
                MappedFieldKind::Opaque => {
                    let ptr_fn = format!("{method_name}_ptr");
                    used_methods.insert(ptr_fn.clone());
                    writeln!(
                        s,
                        "    /// `{}::{}` (`{}`, sz={}, dim={}){owner_note}\n\
                         \x20   pub const {const_name}: usize = {};\n\
                         \x20   #[inline]\n\
                         \x20   pub unsafe fn {ptr_fn}(ptr: *const u8) -> Option<*const u8> {{\n\
                         \x20       crate::field_ptr(ptr, Self::{const_name})\n\
                         \x20   }}",
                        ty.name,
                        f.name,
                        f.prop_type,
                        f.size,
                        f.array_dim,
                        fmt_hex_usize(effective_offset),
                    )
                    .unwrap();
                }
            }
        }

        s.push_str("}\n\n");
    }

    s
}

fn emit_ufuncs_rs(classes: &[&SdkType], stats: &mut GenStats) -> String {
    let mut s = String::with_capacity(256 * 1024);
    s.push_str(
        "// @generated by ark-sdk-gen — DO NOT EDIT BY HAND.\n\
         // Verified UE 5.8.3 native UFunction RVAs & signatures.\n\n\
         #![allow(dead_code, non_snake_case, non_upper_case_globals, clippy::all)]\n\n",
    );
    if !classes.is_empty() {
        s.push_str("use crate::UFuncSpec;\n\n");
    }

    let mut used_structs: HashSet<String> = HashSet::with_capacity(classes.len());
    for &ty in classes {
        let ufuncs = collect_class_ufuncs(ty);
        let mut struct_ident = sanitize_type_ident(&ty.name);
        if !used_structs.insert(struct_ident.clone()) {
            let mut n = 2usize;
            while !used_structs.insert(format!("{struct_ident}_{n}")) {
                n += 1;
            }
            struct_ident = format!("{struct_ident}_{n}");
        }
        stats.ufuncs += ufuncs.len();

        writeln!(
            s,
            "/// Native `UFunction` RVAs & metadata for `{}` ({} native functions).\n\
             pub struct {struct_ident};\n\n\
             impl {struct_ident} {{",
            ty.name,
            ufuncs.len()
        )
        .unwrap();

        let mut used: HashSet<String> = HashSet::from(["ALL".into()]);
        let mut spec_names: Vec<String> = Vec::with_capacity(ufuncs.len());

        for u in &ufuncs {
            let mut cname = to_screaming_snake(&u.name);
            if !used.insert(cname.clone()) {
                cname = format!("{cname}_{:08X}", u.rva);
                let mut n = 2usize;
                while !used.insert(cname.clone()) {
                    cname = format!("{cname}_{n}");
                    n += 1;
                }
            }
            let mut spec_const = format!("{cname}_SPEC");
            if !used.insert(spec_const.clone()) {
                spec_const = format!("{cname}_SPEC_{:08X}", u.rva);
                used.insert(spec_const.clone());
            }

            writeln!(
                s,
                "    /// `{}::{}` (`parms={}`, `flags=0x{:08X}`)\n\
                 \x20   pub const {cname}: u32 = {};\n\
                 \x20   pub const {spec_const}: UFuncSpec = UFuncSpec {{\n\
                 \x20       class_name: {:?},\n\
                 \x20       name: {:?},\n\
                 \x20       rva: {},\n\
                 \x20       flags: 0x{:08X},\n\
                 \x20       parms_size: {},\n\
                 \x20   }};",
                ty.name,
                u.name,
                u.parms_size,
                u.flags,
                fmt_hex_u32(u.rva),
                ty.name,
                u.name,
                fmt_hex_u32(u.rva),
                u.flags,
                u.parms_size,
            )
            .unwrap();
            spec_names.push(spec_const);
        }

        s.push_str("    pub const ALL: &'static [UFuncSpec] = &[\n");
        for sp in &spec_names {
            writeln!(s, "        Self::{sp},").unwrap();
        }
        s.push_str("    ];\n}\n\n");
    }

    s
}

fn emit_cvars_rs(client_cvars: &[ResolvedCvar], server_cvars: &[ResolvedCvar]) -> String {
    let mut s = String::with_capacity(96 * 1024);
    s.push_str(
        "// @generated by ark-sdk-gen — DO NOT EDIT BY HAND.\n\
         // Provenance-typed UE 5.8.3 CVar descriptors (`CvarSpec<T, Class>`) extracted from\n\
         // `.asaindex`, PE64 static constructors, `.text` controller xrefs, and shipped Pak INIs.\n\n\
         #![allow(dead_code, non_snake_case, non_upper_case_globals, clippy::all)]\n\n\
         use crate::{\n\
         \x20   AnyCvarSpec, CvarKind, CvarSpec, CvarTarget, Experimental, PoolBudget,\n\
         \x20   QualityOrScalability, SchedulingOrCache, WildcardControlled, WorldTopology,\n\
         };\n\n",
    );

    emit_cvar_module(&mut s, "client", "CvarTarget::Client", client_cvars);
    emit_cvar_module(&mut s, "server", "CvarTarget::Server", server_cvars);

    // Re-export client CVars at `cvars::*` so `asa_sdk::cvars::r_streaming_pool_size()` works ergonomically,
    // while `cvars::client::*` and `cvars::server::*` provide explicit target disambiguation.
    s.push_str("pub use client::*;\n");
    s
}

fn emit_cvar_module(out: &mut String, mod_name: &str, target_expr: &str, cvars: &[ResolvedCvar]) {
    // Sort deterministically by CVar name
    let mut sorted: BTreeMap<String, &ResolvedCvar> = BTreeMap::new();
    for c in cvars {
        sorted.insert(c.name.clone(), c);
    }

    writeln!(out, "pub mod {mod_name} {{").unwrap();
    writeln!(out, "    use super::*;\n").unwrap();

    let mut used_consts: HashSet<String> = HashSet::from(["ALL".into()]);
    let mut used_fns: HashSet<String> = HashSet::new();
    let mut all_entries: Vec<(String, &'static str)> = Vec::with_capacity(sorted.len());

    for c in sorted.values() {
        let mut cname = to_screaming_snake(&c.name);
        if !used_consts.insert(cname.clone()) {
            cname = format!("{cname}_{:08X}", c.wrapper_rva);
            used_consts.insert(cname.clone());
        }
        let mut fname = to_snake_case(&c.name);
        if !used_fns.insert(fname.clone()) {
            fname = format!("{fname}_{:08x}", c.wrapper_rva);
            used_fns.insert(fname.clone());
        }
        let rust_ty = c.value_type.rust_ty();
        let prov_ty = c.provenance.class.rust_marker();
        let kind_expr = match c.value_type {
            CvarRustType::I32 => "CvarKind::I32",
            CvarRustType::F32 => "CvarKind::F32",
            CvarRustType::Bool => "CvarKind::Bool",
        };

        writeln!(
            out,
            "    /// `{}` (`wrapper_rva={}`, `ctor_rva={}`, `ecvf=0x{:X}`, class=`{prov_ty}`: {})\n\
             \x20   pub const {cname}: CvarSpec<{rust_ty}, {prov_ty}> = CvarSpec::new(\n\
             \x20       {:?},\n\
             \x20       {target_expr},\n\
             \x20       {},\n\
             \x20       {},\n\
             \x20       {},\n\
             \x20       {},\n\
             \x20       0x{:X},\n\
             \x20       {:?},\n\
             \x20   );\n\
             \x20   #[inline]\n\
             \x20   pub const fn {fname}() -> CvarSpec<{rust_ty}, {prov_ty}> {{\n\
             \x20       {cname}\n\
             \x20   }}",
            c.name,
            fmt_hex_u32(c.wrapper_rva),
            fmt_hex_u32(c.ctor_rva),
            c.ecvf_flags,
            c.provenance.reason,
            c.name,
            fmt_hex_u32(c.wrapper_rva),
            fmt_hex_u32(c.ctor_rva),
            fmt_hex_u32(c.str_rva),
            fmt_hex_u32(c.ref_global_rva),
            c.ecvf_flags,
            c.provenance.reason,
        )
        .unwrap();
        all_entries.push((cname, kind_expr));
    }

    out.push_str("\n    pub const ALL: &'static [AnyCvarSpec] = &[\n");
    for (cname, kind_expr) in &all_entries {
        writeln!(out, "        {cname}.erased({kind_expr}),").unwrap();
    }
    out.push_str("    ];\n}\n\n");
}
