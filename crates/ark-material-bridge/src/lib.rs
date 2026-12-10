//! Universal "Black-Box" UE5 Material & Workshop Mod Translator (`ark-material-bridge`).
//!
//! Maps any Unreal Engine 5 `UMaterialInterface` / `UMaterialInstance` / `FMaterialResource`
//! snapshot (base game, DLC biomes, or arbitrary unseen Workshop mods) into:
//! 1. Standardized 7-channel bindless PBR texture bindings (`Albedo`, `Normal`, `ORM`,
//!    `Emissive`, `Subsurface`, `DetailNormal`, `AlphaMask`).
//! 2. Compact 144-byte `#[repr(C, align(16))]` [`UniversalMaterialGpu`] descriptors suitable
//!    for direct WGSL `var<storage, read>` buffers with deterministic deduplication.
//! 3. Drop-in WGSL evaluation library ([`UNIVERSAL_PBR_WGSL`]) verified offline by `naga`.
//!
//! Strictly `#![forbid(unsafe_code)]` with zero hardcoded map/mod allowlists.

#![forbid(unsafe_code)]

pub mod classifier;
pub mod descriptor;
pub mod mod_compat;
pub mod schema;
pub mod shader_eval;

pub use classifier::{
    detect_orm_swizzle, extract_asset_leaf, sanitize_f32, tokenize_ident, translate_material,
    SwitchGates, TranslatedMaterial,
};
pub use descriptor::{
    pack_blend_and_shading, pack_vt_layers, BindlessTextureIndices, ChannelSource,
    MaterialFeatureFlags, MaterialSlot, MaterialTableBuilder, OrmChannelSwizzle,
    UniversalMaterialGpu, INVALID_TEXTURE_INDEX,
};
pub use mod_compat::{build_archetype_corpus, run_compat_suite, CompatSuiteReport, MaterialArchetypeCase};
pub use schema::{
    DoubleVectorParam, MaterialChannel, RawUeMaterialSnapshot, ResolvedChannelTexture,
    ResolvedTextureChannels, ScalarParam, StaticSwitchEntry, TextureCompression,
    TexturePixelFormat, TextureSlot, UeBlendMode, UeShadingModel, VectorParam,
};
pub use shader_eval::{
    combined_validation_wgsl, cpu_blend_detail_normal_udn, cpu_decode_tangent_normal,
    cpu_eval_wind_wpo, cpu_triplanar_blend_weights, cpu_unpack_orm_swizzle, FieldOffsetExpectation,
    RUST_UNIVERSAL_MATERIAL_LAYOUT, UNIVERSAL_PBR_WGSL, WGSL_VALIDATION_HARNESS,
};
