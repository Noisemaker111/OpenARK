//! Built-in diagnostic fixtures representing:
//! 1. `phase_2e_ps2_scene_fixture()` — reproduces every root cause that made Phase 2E look
//!    like PS2 (triggering `E001`–`E008`).
//! 2. `clean_1to1_scene_fixture()` — represents a 1:1 parity `TheIsland_WP` capture (`0` errors,
//!    `0` warnings).

use crate::audit::{
    ChannelStatus, ClutterReferenceSource, CutoverAudit, FrameCompositionReceipt,
    LandscapeTileAuditEntry, LightingState, MapNameSource, MaterialAuditEntry,
    MaterialBindingProvenance, MeshAuditEntry, MeshGeometrySource, NormalYConvention,
    PresentOutcome, RenderParityAudit, SceneLightingAudit, SectionEvidence, ShaderCheckProvenance,
    ShaderInvariantsAudit, SlateRtMode, StrictCutoverAudit, StrictLandscapeTileAuditEntry,
    StrictMaterialAuditEntry, StrictMeshAuditEntry, StrictParityAudit, StrictSceneLightingAudit,
    StrictShaderInvariantsAudit, StrictTextureAuditEntry, TangentProvenance, TextureAuditEntry,
    TextureAuditStatus, TextureDimsProvenance, TypedSlateFormat, WeightmapSource,
    AUDIT_SCHEMA_VERSION, REQUIRED_LIGHTING_PRESENT_FLAGS, SCENE_LIGHTING_HAS_SKY_ATMOSPHERE,
    STRICT_AUDIT_SCHEMA_VERSION,
};

/// Diagnostic fixture capturing every visual regression present in the Phase 2E `TheIsland_WP`
/// cutover snapshot (blocky Nanite fallback rocks, flat plastic materials, low-res VT mips +
/// BC5 sRGB bug, synthetic slope sand, 0 beach clutter, hardcoded WGSL lighting/atmosphere/fog/
/// clouds/exposure/water, R10G10B10A2 2-bit alpha Slate fallback, and OpenGL+Y / missing tangents
/// / unskinned skeletal invariants).
#[must_use]
pub fn phase_2e_ps2_scene_fixture() -> RenderParityAudit {
    RenderParityAudit {
        schema_version: AUDIT_SCHEMA_VERSION,
        capture_id: "phase2e-island-south1-ps2".to_string(),
        map_name: "TheIsland_WP".to_string(),
        engine_version: "UE 5.8.3 (ARK 98.15)".to_string(),
        frame_index: 412,
        resolution: [1920, 1080],
        meshes: vec![
            MeshAuditEntry {
                asset_name: "SM_Island_CliffBoulder_04".to_string(),
                has_nanite_resources: true,
                nanite_input_tris: 248_000,
                decoded_tris: 1_840,
                source: MeshGeometrySource::Lod0Fallback,
                fallback_reason: Some("FNaniteResources leaf page decoder not wired".to_string()),
                instance_count: 142,
                has_tangents: false,
                uses_normal_map: true,
                screen_coverage_pct: Some(24.5),
            },
            MeshAuditEntry {
                asset_name: "SM_BeachRock_Cluster_02".to_string(),
                has_nanite_resources: true,
                nanite_input_tris: 112_500,
                decoded_tris: 2_210,
                source: MeshGeometrySource::NaniteRootOnly,
                fallback_reason: Some("StreamablePages not decoded (RootData only)".to_string()),
                instance_count: 318,
                has_tangents: false,
                uses_normal_map: true,
                screen_coverage_pct: Some(14.2),
            },
            MeshAuditEntry {
                asset_name: "SM_PalmTree_Tropical_A".to_string(),
                has_nanite_resources: true,
                nanite_input_tris: 86_400,
                decoded_tris: 3_120,
                source: MeshGeometrySource::Lod0Fallback,
                fallback_reason: Some("Coarse fallback proxy bound".to_string()),
                instance_count: 96,
                has_tangents: true,
                uses_normal_map: true,
                screen_coverage_pct: Some(18.0),
            },
        ],
        materials: vec![
            MaterialAuditEntry {
                material_name: "MI_Island_BeachRock_Wet".to_string(),
                parent_name: Some("MM_Rock_Triplanar_Master".to_string()),
                shading_model: "DefaultLit".to_string(),
                blend_mode: "Opaque".to_string(),
                albedo_status: ChannelStatus::Mapped,
                normal_status: ChannelStatus::Missing,
                orm_status: ChannelStatus::FallbackConstant,
                emissive_status: ChannelStatus::NotUsed,
                subsurface_status: ChannelStatus::NotUsed,
                opacity_status: ChannelStatus::NotUsed,
                unmapped_params: vec![
                    "WetnessRoughnessBias".to_string(),
                    "DetailNormalTiling".to_string(),
                    "MossMaskHeight".to_string(),
                ],
                fallback_reason: Some("ORM & DetailNormal dropped to constant roughness=0.65".to_string()),
                instance_count: 460,
            },
            MaterialAuditEntry {
                material_name: "MI_PalmFrond_Canopy".to_string(),
                parent_name: Some("MM_Foliage_Master".to_string()),
                shading_model: "TwoSidedFoliage".to_string(),
                blend_mode: "Masked".to_string(),
                albedo_status: ChannelStatus::Mapped,
                normal_status: ChannelStatus::FallbackConstant,
                orm_status: ChannelStatus::FallbackConstant,
                emissive_status: ChannelStatus::NotUsed,
                subsurface_status: ChannelStatus::Missing,
                opacity_status: ChannelStatus::Mapped,
                unmapped_params: vec!["SubsurfaceColor".to_string(), "WindFlutterWeight".to_string()],
                fallback_reason: Some("Subsurface transmission not bound".to_string()),
                instance_count: 96,
            },
        ],
        textures: vec![
            TextureAuditEntry {
                texture_name: "T_BeachRock_04_BC".to_string(),
                pixel_format: "BC7".to_string(),
                is_virtual_texture: true,
                source_dim: [2048, 2048],
                decoded_dim: [128, 128],
                is_srgb_gpu: true,
                is_normal_map: false,
                status: TextureAuditStatus::MipDegraded,
                usage_count: 318,
            },
            TextureAuditEntry {
                texture_name: "T_BeachRock_04_N".to_string(),
                pixel_format: "BC5".to_string(),
                is_virtual_texture: true,
                source_dim: [2048, 2048],
                decoded_dim: [128, 128],
                is_srgb_gpu: true,
                is_normal_map: true,
                status: TextureAuditStatus::MipDegraded,
                usage_count: 318,
            },
            TextureAuditEntry {
                texture_name: "T_Island_Sand_Detail_ORM".to_string(),
                pixel_format: "BC7".to_string(),
                is_virtual_texture: true,
                source_dim: [1024, 1024],
                decoded_dim: [1, 1],
                is_srgb_gpu: false,
                is_normal_map: false,
                status: TextureAuditStatus::GpuOnlyUnreadable,
                usage_count: 52,
            },
        ],
        landscape: vec![
            LandscapeTileAuditEntry {
                tile_key: "LandscapeTile_X-4_Y8".to_string(),
                weightmap_source: WeightmapSource::SyntheticSlopeFallback,
                layer_names: vec![
                    "BeachSand".to_string(),
                    "WetSand".to_string(),
                    "JungleGrass".to_string(),
                    "CliffRock".to_string(),
                ],
                missing_layer_textures: vec!["T_WetSand_Pebbles_N".to_string()],
                ue_grass_varieties: 9,
                ue_foliage_instances: 28_400,
                drawn_clutter_instances: 0,
                culled_by_proj_ratio: 1.0,
            },
            LandscapeTileAuditEntry {
                tile_key: "LandscapeTile_X-3_Y8".to_string(),
                weightmap_source: WeightmapSource::SyntheticSlopeFallback,
                layer_names: vec![
                    "BeachSand".to_string(),
                    "JungleGrass".to_string(),
                    "CliffRock".to_string(),
                ],
                missing_layer_textures: vec![],
                ue_grass_varieties: 7,
                ue_foliage_instances: 19_800,
                drawn_clutter_instances: 0,
                culled_by_proj_ratio: 1.0,
            },
        ],
        scene_lighting: SceneLightingAudit {
            ue_truth: LightingState {
                sun_dir: [0.412, -0.585, 0.699],
                sun_intensity: 11.4,
                sun_color: [1.0, 0.94, 0.84],
                sky_intensity: 1.35,
                fog_density: 0.018,
                fog_height_falloff: 0.22,
                cloud_bottom_km: 1.60,
                cloud_height_km: 4.50,
                exposure_ev100: 0.45,
                water_level_z: -14455.2,
            },
            vulkan_uniforms: LightingState {
                sun_dir: [0.577, -0.577, 0.577],
                sun_intensity: 4.2,
                sun_color: [1.0, 1.0, 1.0],
                sky_intensity: 0.60,
                fog_density: 0.004,
                fog_height_falloff: 0.08,
                cloud_bottom_km: 0.0,
                cloud_height_km: 0.0,
                exposure_ev100: -0.50,
                water_level_z: -14420.0,
            },
        },
        cutover: CutoverAudit {
            slate_format: "R10G10B10A2_UNORM".to_string(),
            slate_rt_mode: SlateRtMode::BackbufferCopyFallback,
            slate_draws_redirected: 0,
            fallback_reason: Some("OMSetRenderTargets hook fell back to HDR swapchain copy".to_string()),
            interop_errors: 0,
        },
        shader_invariants: ShaderInvariantsAudit {
            normal_y_convention: NormalYConvention::OpenGLPlusY,
            srgb_albedo_decoded_linear: true,
            linear_orm_no_srgb: false,
            nan_uniform_count: 0,
            inf_uniform_count: 0,
            unskinned_skeletal_draws: 3,
            total_skeletal_draws: 88,
        },
    }
}

/// Clean 1:1 parity fixture on `TheIsland_WP` where every pillar passes with 0 errors & 0 warnings.
#[must_use]
pub fn clean_1to1_scene_fixture() -> RenderParityAudit {
    RenderParityAudit {
        schema_version: AUDIT_SCHEMA_VERSION,
        capture_id: "island-south1-parity-clean".to_string(),
        map_name: "TheIsland_WP".to_string(),
        engine_version: "UE 5.8.3 (ARK 98.15)".to_string(),
        frame_index: 1024,
        resolution: [1920, 1080],
        meshes: vec![
            MeshAuditEntry {
                asset_name: "SM_Island_CliffBoulder_04".to_string(),
                has_nanite_resources: true,
                nanite_input_tris: 248_000,
                decoded_tris: 214_600,
                source: MeshGeometrySource::NaniteLeafPages,
                fallback_reason: None,
                instance_count: 142,
                has_tangents: true,
                uses_normal_map: true,
                screen_coverage_pct: Some(24.5),
            },
            MeshAuditEntry {
                asset_name: "SM_BeachRock_Cluster_02".to_string(),
                has_nanite_resources: true,
                nanite_input_tris: 112_500,
                decoded_tris: 98_200,
                source: MeshGeometrySource::NaniteLeafPages,
                fallback_reason: None,
                instance_count: 318,
                has_tangents: true,
                uses_normal_map: true,
                screen_coverage_pct: Some(14.2),
            },
        ],
        materials: vec![
            MaterialAuditEntry {
                material_name: "MI_Island_BeachRock_Wet".to_string(),
                parent_name: Some("MM_Rock_Triplanar_Master".to_string()),
                shading_model: "DefaultLit".to_string(),
                blend_mode: "Opaque".to_string(),
                albedo_status: ChannelStatus::Mapped,
                normal_status: ChannelStatus::Mapped,
                orm_status: ChannelStatus::Mapped,
                emissive_status: ChannelStatus::NotUsed,
                subsurface_status: ChannelStatus::NotUsed,
                opacity_status: ChannelStatus::NotUsed,
                unmapped_params: vec![],
                fallback_reason: None,
                instance_count: 460,
            },
            MaterialAuditEntry {
                material_name: "MI_PalmFrond_Canopy".to_string(),
                parent_name: Some("MM_Foliage_Master".to_string()),
                shading_model: "TwoSidedFoliage".to_string(),
                blend_mode: "Masked".to_string(),
                albedo_status: ChannelStatus::Mapped,
                normal_status: ChannelStatus::Mapped,
                orm_status: ChannelStatus::Mapped,
                emissive_status: ChannelStatus::NotUsed,
                subsurface_status: ChannelStatus::Mapped,
                opacity_status: ChannelStatus::Mapped,
                unmapped_params: vec![],
                fallback_reason: None,
                instance_count: 96,
            },
        ],
        textures: vec![
            TextureAuditEntry {
                texture_name: "T_BeachRock_04_BC".to_string(),
                pixel_format: "BC7".to_string(),
                is_virtual_texture: true,
                source_dim: [2048, 2048],
                decoded_dim: [2048, 2048],
                is_srgb_gpu: true,
                is_normal_map: false,
                status: TextureAuditStatus::FullRes,
                usage_count: 318,
            },
            TextureAuditEntry {
                texture_name: "T_BeachRock_04_N".to_string(),
                pixel_format: "BC5".to_string(),
                is_virtual_texture: true,
                source_dim: [2048, 2048],
                decoded_dim: [2048, 2048],
                is_srgb_gpu: false,
                is_normal_map: true,
                status: TextureAuditStatus::FullRes,
                usage_count: 318,
            },
            TextureAuditEntry {
                texture_name: "T_Island_Sand_Detail_ORM".to_string(),
                pixel_format: "BC7".to_string(),
                is_virtual_texture: true,
                source_dim: [1024, 1024],
                decoded_dim: [1024, 1024],
                is_srgb_gpu: false,
                is_normal_map: false,
                status: TextureAuditStatus::FullRes,
                usage_count: 52,
            },
        ],
        landscape: vec![
            LandscapeTileAuditEntry {
                tile_key: "LandscapeTile_X-4_Y8".to_string(),
                weightmap_source: WeightmapSource::RealUeWeightmap,
                layer_names: vec![
                    "BeachSand".to_string(),
                    "WetSand".to_string(),
                    "JungleGrass".to_string(),
                    "CliffRock".to_string(),
                ],
                missing_layer_textures: vec![],
                ue_grass_varieties: 9,
                ue_foliage_instances: 28_400,
                drawn_clutter_instances: 27_950,
                culled_by_proj_ratio: 0.08,
            },
            LandscapeTileAuditEntry {
                tile_key: "LandscapeTile_X-3_Y8".to_string(),
                weightmap_source: WeightmapSource::RealUeWeightmap,
                layer_names: vec![
                    "BeachSand".to_string(),
                    "JungleGrass".to_string(),
                    "CliffRock".to_string(),
                ],
                missing_layer_textures: vec![],
                ue_grass_varieties: 7,
                ue_foliage_instances: 19_800,
                drawn_clutter_instances: 19_300,
                culled_by_proj_ratio: 0.11,
            },
        ],
        scene_lighting: SceneLightingAudit {
            ue_truth: LightingState {
                sun_dir: [0.412, -0.585, 0.699],
                sun_intensity: 11.4,
                sun_color: [1.0, 0.94, 0.84],
                sky_intensity: 1.35,
                fog_density: 0.018,
                fog_height_falloff: 0.22,
                cloud_bottom_km: 1.60,
                cloud_height_km: 4.50,
                exposure_ev100: 0.45,
                water_level_z: -14455.2,
            },
            vulkan_uniforms: LightingState {
                sun_dir: [0.413, -0.585, 0.698],
                sun_intensity: 11.35,
                sun_color: [0.998, 0.939, 0.841],
                sky_intensity: 1.34,
                fog_density: 0.0181,
                fog_height_falloff: 0.221,
                cloud_bottom_km: 1.60,
                cloud_height_km: 4.50,
                exposure_ev100: 0.46,
                water_level_z: -14455.2,
            },
        },
        cutover: CutoverAudit {
            slate_format: "R8G8B8A8_UNORM".to_string(),
            slate_rt_mode: SlateRtMode::DedicatedRgba8Redirect,
            slate_draws_redirected: 412,
            fallback_reason: None,
            interop_errors: 0,
        },
        shader_invariants: ShaderInvariantsAudit {
            normal_y_convention: NormalYConvention::DirectXMinusY,
            srgb_albedo_decoded_linear: true,
            linear_orm_no_srgb: true,
            nan_uniform_count: 0,
            inf_uniform_count: 0,
            unskinned_skeletal_draws: 0,
            total_skeletal_draws: 88,
        },
    }
}

/// Strict v2 clean 1:1 parity fixture with complete verified provenance across all pillars
/// (`0` errors, `0` warnings under `lint_strict_audit`).
#[must_use]
pub fn clean_strict_1to1_scene_fixture() -> StrictParityAudit {
    let base = clean_1to1_scene_fixture();
    StrictParityAudit {
        schema_version: STRICT_AUDIT_SCHEMA_VERSION,
        capture_id: base.capture_id,
        map_name: base.map_name,
        map_name_source: Some(MapNameSource::LiveWorld),
        engine_version: base.engine_version,
        frame_index: base.frame_index,
        resolution: base.resolution,
        section_evidence: SectionEvidence::all_present(),
        missing_audit_file: None,
        meshes: base
            .meshes
            .iter()
            .map(|m| {
                let mut s = StrictMeshAuditEntry::from(m);
                s.nanite_streamable_pages_decoded = Some(12);
                s.nanite_total_streamable_pages = Some(12);
                s.static_triangle_cap_applied = Some(false);
                s.tangent_provenance = Some(TangentProvenance::VerifiedPerVertexStream);
                s
            })
            .collect(),
        materials: base
            .materials
            .iter()
            .map(|m| {
                let mut s = StrictMaterialAuditEntry::from(m);
                s.binding_provenance = Some(MaterialBindingProvenance::VerifiedDrawBindings);
                s.neutral_view_substituted = Some(false);
                s.obelisk_or_name_exemption = Some(false);
                s
            })
            .collect(),
        textures: base
            .textures
            .iter()
            .map(|t| {
                let mut s = StrictTextureAuditEntry::from(t);
                s.dims_provenance = Some(TextureDimsProvenance::VerifiedSourceAndGpuView);
                s.neutral_view_bound = Some(false);
                s
            })
            .collect(),
        landscape: base
            .landscape
            .iter()
            .map(|l| {
                let mut s = StrictLandscapeTileAuditEntry::from(l);
                s.used_fallback_weights = Some(false);
                s.weightmap_truncated_layers = Some(0);
                s.clutter_reference_source = Some(ClutterReferenceSource::UePublishedInstanceBuffers);
                s.host_scatter_capped = Some(false);
                s
            })
            .collect(),
        scene_lighting: Some(StrictSceneLightingAudit {
            ue_truth: base.scene_lighting.ue_truth,
            vulkan_uniforms: base.scene_lighting.vulkan_uniforms,
            ue_present_flags: Some(
                REQUIRED_LIGHTING_PRESENT_FLAGS | SCENE_LIGHTING_HAS_SKY_ATMOSPHERE,
            ),
            ue_truth_overwritten_from_fallback: Some(false),
            post_shader_clamps: Vec::new(),
            post_shader_clamps_verified_none: Some(true),
            scene_epoch_matched: Some(true),
        }),
        cutover: Some(StrictCutoverAudit {
            slate_format: base.cutover.slate_format,
            slate_rt_mode: base.cutover.slate_rt_mode,
            slate_draws_redirected: base.cutover.slate_draws_redirected,
            fallback_reason: base.cutover.fallback_reason,
            interop_errors: base.cutover.interop_errors,
            composition_receipt: Some(FrameCompositionReceipt {
                frame_index: base.frame_index,
                typed_slate_format: TypedSlateFormat::R8G8B8A8Unorm,
                frame_slate_draws: 48,
                present_outcome: PresentOutcome::CompositedPresented,
                from_client_telemetry: true,
            }),
        }),
        shader_invariants: Some(StrictShaderInvariantsAudit {
            normal_y_convention: base.shader_invariants.normal_y_convention,
            srgb_albedo_decoded_linear: base.shader_invariants.srgb_albedo_decoded_linear,
            linear_orm_no_srgb: base.shader_invariants.linear_orm_no_srgb,
            nan_uniform_count: base.shader_invariants.nan_uniform_count,
            inf_uniform_count: base.shader_invariants.inf_uniform_count,
            unskinned_skeletal_draws: base.shader_invariants.unskinned_skeletal_draws,
            total_skeletal_draws: base.shader_invariants.total_skeletal_draws,
            normal_y_provenance: Some(ShaderCheckProvenance::VerifiedFromExecutableOrGpuState),
            srgb_albedo_provenance: Some(ShaderCheckProvenance::VerifiedFromExecutableOrGpuState),
            linear_orm_provenance: Some(ShaderCheckProvenance::VerifiedFromExecutableOrGpuState),
            wgsl_source_excerpt: Some(
                "fn decode_tangent_normal(xy_in: vec2<f32>) -> vec3<f32> { var xy = xy_in * 2.0 - 1.0; xy.y = -xy.y; return vec3<f32>(xy, sqrt(max(0.0, 1.0 - dot(xy, xy)))); }".to_string(),
            ),
        }),
    }
}

/// Strict v2 Phase 2E PS2 diagnostic fixture triggering `E001`–`E008`.
#[must_use]
pub fn phase_2e_ps2_strict_fixture() -> StrictParityAudit {
    let mut strict = StrictParityAudit::from_legacy(&phase_2e_ps2_scene_fixture());
    strict.schema_version = STRICT_AUDIT_SCHEMA_VERSION;
    strict.map_name_source = Some(MapNameSource::LiveWorld);
    strict
}
