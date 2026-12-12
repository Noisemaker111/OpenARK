use std::collections::HashMap;

use ark_material_bridge::{MaterialFeatureFlags, OrmChannelSwizzle};
use ark_ue_bridge::live_mesh::material_vt::{AlbedoMipSummary, ResolvedMaterialPbr};
use ark_ue_bridge::live_mesh::{BlendModeKind, PixelFormatKind};
use ark_ue_bridge::SliceMemory;
use ark_vk_renderer::live::LiveTextureFormat;

use super::super::cache_mesh::CachedMeshMeta;
use super::*;

use super::classify::{classify_material_flags, is_character_or_skin_material_name, is_solid_wood_material_name};
use super::shading::build_cached_material_info;

fn make_meta(foliage: bool) -> CachedMeshMeta {
    CachedMeshMeta {
        center: [0.0; 3],
        extent: [100.0; 3],
        radius: 173.0,
        near_sections: Vec::new(),
        mid_sections: None,
        far_sections: None,
        material_ptrs: Vec::new(),
        mesh_name: if foliage {
            "SM_PalmTree_Fronds".into()
        } else {
            "SM_Cliff_Rock".into()
        },
        skip_as_volume: false,
        is_water_plane: false,
        is_hlod: false,
        is_underwater_prop: false,
        is_foliage_name: foliage,
        is_rock_name: !foliage,
        is_bark_name: false,
        is_obelisk_name: false,
        has_tangents: true,
    }
}

#[test]
fn trees_r_foliage_tint_and_subsurface_produce_warm_sunlit_lime_green() {
    let meta = make_meta(true);
    let ident = [[1.0, 0.0, 0.0, 0.0], [0.0, 1.0, 0.0, 0.0], [0.0, 0.0, 1.0, 0.0]];
    let mat = CachedMaterialInfo {
        blend_mode: BlendModeKind::Masked,
        two_sided: true,
        opacity_mask_clip: 0.38,
        base_color: Some([0.85, 1.25, 0.42, 1.0]),
        albedo_texture_ptr: 0xABCD,
        has_gpu_texture: true,
        skip_material: false,
        is_foliage: true,
        is_obelisk: false,
        shading_model: ShadingModelKind::TwoSidedFoliage,
        normal_texture_ptr: 0xBCDE,
        normal_vt_layer: None,
        orm_texture_ptr: 0,
        orm_vt_layer: None,
        orm_layout: OrmChannelLayout::Orm,
        emissive_texture_ptr: 0,
        subsurface_texture_ptr: 0,
        has_normal_texture: true,
        has_orm_texture: false,
        has_emissive_texture: false,
        albedo_dims: [1024, 1024],
        albedo_is_vt: true,
        color_tint: None,
        foliage_tint: Some([0.85, 1.25, 0.42, 1.0]),
        subsurface_color: Some([0.65, 0.95, 0.20, 1.0]),
        emissive_color: None,
        roughness: 0.56,
        metallic: 0.0,
        ao: 1.0,
        subsurface: 0.72,
        emissive_intensity: 0.0,
        normal_strength: 1.0,
        universal_slot: 1,
        universal_flags: 0,
        orm_swizzle: OrmChannelSwizzle::Orm,
        gpu_material_bind_key: 0,
    };
    let (inst, alpha_masked, two_sided, tex_key) = build_instance_shading(ident, &meta, Some(&mat), true);
    assert!(alpha_masked);
    assert!(two_sided);
    assert_eq!(tex_key, 0xABCD);
    assert!(
        inst.tint[1] > 1.15,
        "green channel should be sunlit lime: {:?}",
        inst.tint
    );
    assert!(
        inst.tint[0] > inst.tint[2] * 1.5,
        "warm yellow-green > blue: {:?}",
        inst.tint
    );
    assert!((inst.tint[3] - 0.38).abs() < 1e-5);
    assert!((inst.material_params[0] - 0.56).abs() < 1e-5);
    assert!((inst.material_params[2] - 0.72).abs() < 1e-5);

    // Untextured foliage fallback should also be warm sunlit lime-green (not dark olive)
    let (fallback, _, _, _) = build_instance_shading(ident, &meta, None, true);
    assert!(fallback.tint[1] >= 0.40 && fallback.tint[0] > fallback.tint[2] * 2.0);
}

/// Stage 3H.4 regression: palm trunks rendered bright green because
/// (a) `MI_cut_surface_FoliageInteraction` was rejected as solid wood by
/// its "foliage" substring, (b) Masked/TwoSidedFoliage forced bark to
/// foliage, and (c) `build_instance_shading` OR-ed the mesh's
/// `is_foliage_name` over the bark material's own classification.

#[test]
fn palm_bark_and_cut_surface_never_classify_as_foliage_even_on_foliage_meshes() {
    // (a) FoliageInteraction is dino-walk bend on wood, not leaves.
    assert!(is_solid_wood_material_name("mi_cut_surface_foliageinteraction"));
    assert!(is_solid_wood_material_name("mi_cut_surface_foliage_interaction"));
    assert!(is_solid_wood_material_name("mi_bigpalm_bark"));
    assert!(!is_solid_wood_material_name("mi_bigpalm_leaves"));

    // (b) Solid wood stays non-foliage even when Masked + TwoSidedFoliage.
    for name in [
        "MI_cut_surface_FoliageInteraction",
        "MI_BigPalm_cut_surface",
        "MI_BigPalm_Bark",
    ] {
        let mut resolved = ResolvedMaterialPbr::default();
        resolved.base.material_name = name.into();
        resolved.base.blend_mode = BlendModeKind::Masked;
        resolved.shading_model = ShadingModelKind::TwoSidedFoliage;
        let (_, is_foliage, _) = classify_material_flags(&resolved);
        assert!(!is_foliage, "{name} is solid wood, not foliage");
    }
    // Real leaves still classify as foliage.
    let mut leaves = ResolvedMaterialPbr::default();
    leaves.base.material_name = "MI_BigPalm_Leaves".into();
    leaves.base.blend_mode = BlendModeKind::Masked;
    leaves.shading_model = ShadingModelKind::TwoSidedFoliage;
    let (_, is_foliage_leaves, _) = classify_material_flags(&leaves);
    assert!(is_foliage_leaves);

    // (c) The resolved material wins over the mesh's foliage name.
    let mut meta = make_meta(true);
    meta.mesh_name = "BigPalm_SM".into();
    assert!(meta.is_foliage_name);
    let ident = [[1.0, 0.0, 0.0, 0.0], [0.0, 1.0, 0.0, 0.0], [0.0, 0.0, 1.0, 0.0]];
    let bark = CachedMaterialInfo {
        blend_mode: BlendModeKind::Opaque,
        two_sided: false,
        opacity_mask_clip: 0.333,
        base_color: None,
        albedo_texture_ptr: 0,
        has_gpu_texture: false,
        skip_material: false,
        is_foliage: false,
        is_obelisk: false,
        shading_model: ShadingModelKind::DefaultLit,
        normal_texture_ptr: 0,
        normal_vt_layer: None,
        orm_texture_ptr: 0,
        orm_vt_layer: None,
        orm_layout: OrmChannelLayout::Orm,
        emissive_texture_ptr: 0,
        subsurface_texture_ptr: 0,
        has_normal_texture: false,
        has_orm_texture: false,
        has_emissive_texture: false,
        albedo_dims: [0, 0],
        albedo_is_vt: false,
        color_tint: None,
        foliage_tint: None,
        subsurface_color: None,
        emissive_color: None,
        roughness: 0.84,
        metallic: 0.0,
        ao: 1.0,
        subsurface: 0.0,
        emissive_intensity: 0.0,
        normal_strength: 1.0,
        universal_slot: 0,
        universal_flags: 0,
        orm_swizzle: OrmChannelSwizzle::Orm,
        gpu_material_bind_key: 0,
    };
    let (bark_inst, _, bark_two_sided, _) = build_instance_shading(ident, &meta, Some(&bark), true);
    assert!(!bark_two_sided, "bark on BigPalm_SM must not become two-sided foliage");
    assert_eq!(
        bark_inst.material_params[2], 0.0,
        "bark must not get foliage subsurface"
    );
    assert!(
        bark_inst.tint[1] < bark_inst.tint[0],
        "bark tint must be brown, not foliage lime-green: {:?}",
        bark_inst.tint
    );

    // Leaves on the same mesh still shade as foliage.
    let mut leaf_mat = bark.clone();
    leaf_mat.is_foliage = true;
    leaf_mat.subsurface = 0.62;
    let (leaf_inst, _, leaf_two_sided, _) = build_instance_shading(ident, &meta, Some(&leaf_mat), true);
    assert!(leaf_two_sided, "leaves on BigPalm_SM must stay two-sided foliage");
    assert_eq!(leaf_inst.material_params[2], 0.62);

    // No material at all: the mesh-name fallback still applies.
    let (fallback, _, fallback_two_sided, _) = build_instance_shading(ident, &meta, None, true);
    assert!(fallback_two_sided);
    assert!(
        fallback.tint[1] >= 0.40,
        "foliage-name fallback tint: {:?}",
        fallback.tint
    );
}

/// Stage 3J.1 regression: 1P character hands/skin/dinos are `Masked`
/// (and sometimes borrow `TwoSidedFoliage`), but must never classify as
/// foliage; real masked leaves still must.

#[test]
fn character_skin_masked_and_subsurface_never_classify_as_foliage() {
    assert!(is_character_or_skin_material_name(
        "mid_human_female_fpv_colorized_basemic"
    ));
    assert!(is_character_or_skin_material_name("female_underwear_mic"));
    assert!(is_character_or_skin_material_name("female_implant_mic"));
    assert!(is_character_or_skin_material_name(
        "mi_eyerefractive_femalehuman_customization"
    ));
    assert!(!is_character_or_skin_material_name("mi_bigpalm_leaves"));
    assert!(!is_character_or_skin_material_name("mi_eyebright_leaves"));

    for (name, shading_model) in [
        ("MID_Human_Female_FPV_Colorized_BASEMIC", ShadingModelKind::Subsurface),
        ("Human_Female_FPV_Colorized_BASEMIC", ShadingModelKind::Subsurface),
        ("MI_Human_Female_FacialCustomization", ShadingModelKind::Subsurface),
        (
            "MI_EyeRefractive_FemaleHuman_Customization",
            ShadingModelKind::DefaultLit,
        ),
        // UE shading model came through as TwoSidedFoliage; the character
        // name must still force non-foliage.
        ("Female_Underwear_MIC", ShadingModelKind::TwoSidedFoliage),
        ("Female_implant_MIC", ShadingModelKind::TwoSidedFoliage),
        ("Female_implant_MIC", ShadingModelKind::Subsurface),
    ] {
        let mut resolved = ResolvedMaterialPbr::default();
        resolved.base.material_name = name.into();
        resolved.base.blend_mode = BlendModeKind::Masked;
        resolved.shading_model = shading_model;
        let (_, is_foliage, _) = classify_material_flags(&resolved);
        assert!(!is_foliage, "{name} ({shading_model:?}) is character/skin, not foliage");
    }

    // `Subsurface` shading alone (character skin SSS, not leaf SSS) blocks
    // the Masked -> foliage promotion even without a character keyword.
    let mut subsurface_only = ResolvedMaterialPbr::default();
    subsurface_only.base.material_name = "MI_GenericSurface_01".into();
    subsurface_only.base.blend_mode = BlendModeKind::Masked;
    subsurface_only.shading_model = ShadingModelKind::Subsurface;
    let (_, is_foliage_subsurface, _) = classify_material_flags(&subsurface_only);
    assert!(!is_foliage_subsurface);

    // Real masked leaves still classify as foliage.
    for name in ["MI_BigPalm_Leaves", "MI_Jungle_Fern"] {
        let mut leaves = ResolvedMaterialPbr::default();
        leaves.base.material_name = name.into();
        leaves.base.blend_mode = BlendModeKind::Masked;
        leaves.shading_model = ShadingModelKind::DefaultLit;
        let (_, is_foliage_leaves, _) = classify_material_flags(&leaves);
        assert!(is_foliage_leaves, "{name} masked leaves must stay foliage");
    }
    let mut palm = ResolvedMaterialPbr::default();
    palm.base.material_name = "MI_BigPalm_Leaves".into();
    palm.base.blend_mode = BlendModeKind::Masked;
    palm.shading_model = ShadingModelKind::TwoSidedFoliage;
    let (_, is_foliage_palm, _) = classify_material_flags(&palm);
    assert!(is_foliage_palm);
}

/// Stage 3J.1: coastal `UnderWaterRock_01` boulders match the warm Island
/// rock calibration (neutral-grey albedo gets the warm sandstone tint),
/// while snow/coral exclusions still reject.

#[test]
fn underwater_and_coastal_rocks_match_warm_island_rock_and_calibrate() {
    assert!(is_warm_island_rock_material("UnderWaterRock_01", "", &[]));
    assert!(is_warm_island_rock_material(
        "MI_UnderWaterRock_01",
        "T_Rock_01_Albedo",
        &[]
    ));
    assert!(is_warm_island_rock_material("MI_CoastalRock_01", "", &[]));
    assert!(is_warm_island_rock_material("MI_Rock_01", "", &[]));
    assert!(!is_warm_island_rock_material("MI_UnderWaterCoralRock", "", &[]));
    assert!(!is_warm_island_rock_material("MI_Snow_Rocks", "T_Rock_01_Albedo", &[]));

    let mut rock = ResolvedMaterialPbr::default();
    rock.base.material_name = "UnderWaterRock_01".into();
    let neutral_grey = AlbedoMipSummary {
        mean_rgb: [0.58, 0.57, 0.56],
        mean_alpha: 1.0,
        saturation: 0.03,
        luma_stddev: 0.11,
    };
    assert!(maybe_calibrate_neutral_rock_tint(
        &mut rock,
        &RecoveredMaterialExtras::default(),
        false,
        false,
        Some(neutral_grey),
    ));
    assert_eq!(rock.color_tint, Some(WARM_ISLAND_SANDSTONE_TINT));
}

#[test]
fn translate_resolved_material_routes_ord_triplanar_emissive_and_vt_key_namespaces() {
    // 1. Collision-free GPU texture keys even on same multi-layer VT pointer!
    const VT_PTR: u64 = 0x0000_0234_5678_9000;
    let k_alb = VT_PTR;
    let k_nrm_l1 = channel_tex_key(VT_PTR, NORMAL_TEX_KEY_BIT, 1);
    let k_orm_l2 = channel_tex_key(VT_PTR, ORM_TEX_KEY_BIT, 2);
    let k_emi = channel_tex_key(VT_PTR, EMISSIVE_TEX_KEY_BIT, 0);
    let k_mat = material_bind_key(VT_PTR);
    let keys = [k_alb, k_nrm_l1, k_orm_l2, k_emi, k_mat];
    let unique: HashSet<u64> = keys.into_iter().collect();
    assert_eq!(unique.len(), 5, "all channel/material GPU keys must be distinct");

    // 2. World-aligned cliff rock with Megascans ORD layout -> TRIPLANAR + Ord swizzle
    let mut cliff = ResolvedMaterialPbr::default();
    cliff.base.material_name = "MI_WorldAligned_CliffRock_01".into();
    cliff.base.texture_name = "T_CliffRock_D".into();
    cliff.base.albedo_texture_ptr = 0x1111;
    cliff.normal_texture_ptr = 0x2222;
    cliff.normal_texture_name = "T_CliffRock_N".into();
    cliff.orm_texture_ptr = 0x3333;
    cliff.orm_texture_name = "T_CliffRock_ORD".into();
    cliff.orm_layout = OrmChannelLayout::Ord;
    let tr_cliff = translate_resolved_material(
        0xAAAA,
        &cliff,
        false,
        false,
        &RecoveredMaterialExtras::default(),
        &MaterialBridgeChannels {
            albedo_dims: [1024, 1024],
            albedo_format: Some(PixelFormatKind::Bc7),
            albedo_is_vt: true,
            albedo_vt_layers: vec![PixelFormatKind::Bc7],
            has_albedo: true,
            normal_ptr: 0x2222,
            normal_vt_layer: None,
            normal_dims: [1024, 1024],
            normal_format: Some(PixelFormatKind::Bc5),
            has_normal: true,
            orm_ptr: 0x3333,
            orm_vt_layer: None,
            orm_dims: [1024, 1024],
            orm_format: Some(PixelFormatKind::Bc1),
            has_orm: true,
            orm_summary: Some(OrmChannelSummary {
                mean_ao: 0.85,
                mean_roughness: 0.78,
                mean_metallic: 0.0,
            }),
            emissive_dims: [0, 0],
            emissive_format: None,
            has_emissive: false,
            emissive_color: None,
        },
    );
    assert!(tr_cliff
        .feature_flags
        .contains(MaterialFeatureFlags::TRIPLANAR_WORLD_ALIGNED));
    assert!(tr_cliff.feature_flags.contains(MaterialFeatureFlags::HAS_NORMAL_TEX));
    assert!(tr_cliff.feature_flags.contains(MaterialFeatureFlags::HAS_ORM_TEX));
    assert_eq!(tr_cliff.orm_swizzle, OrmChannelSwizzle::Ord);
    assert_eq!(tr_cliff.gpu.orm_swizzle(), OrmChannelSwizzle::Ord);
    assert!(tr_cliff.gpu.all_scalars_finite());

    // 3. Emissive Obelisk / Workshop mod glowing rune material
    let mut tek = ResolvedMaterialPbr::default();
    tek.base.material_name = "MI_Obelisk_TekRunes".into();
    tek.emissive_texture_ptr = 0x4444;
    tek.emissive_texture_name = "T_Obelisk_Glow_E".into();
    tek.emissive_color = Some([0.2, 0.8, 1.0, 1.0]);
    tek.emissive_intensity = Some(6.0);
    let tr_tek = translate_resolved_material(
        0xBBBB,
        &tek,
        false,
        true,
        &RecoveredMaterialExtras::default(),
        &MaterialBridgeChannels {
            albedo_dims: [0, 0],
            albedo_format: None,
            albedo_is_vt: false,
            albedo_vt_layers: Vec::new(),
            has_albedo: false,
            normal_ptr: 0,
            normal_vt_layer: None,
            normal_dims: [0, 0],
            normal_format: None,
            has_normal: false,
            orm_ptr: 0,
            orm_vt_layer: None,
            orm_dims: [0, 0],
            orm_format: None,
            has_orm: false,
            orm_summary: None,
            emissive_dims: [1024, 1024],
            emissive_format: Some(PixelFormatKind::Rgba8),
            has_emissive: true,
            emissive_color: Some([0.2, 0.8, 1.0, 1.0]),
        },
    );
    assert!(tr_tek.feature_flags.contains(MaterialFeatureFlags::HAS_EMISSIVE_TEX));
    assert!(!tr_tek.feature_flags.contains(MaterialFeatureFlags::HAS_ALBEDO_TEX));
    assert!((tr_tek.gpu.emissive_color_intensity[3] - 6.0).abs() < 1e-4);
    assert!((tr_tek.gpu.pbr_scalars[1] - 0.75).abs() < 1e-4);

    // 4. Table builder deduplication + sentinel slot 0
    let mut table = new_material_table_with_sentinel();
    let s1 = table.insert(0xAAAA, tr_cliff.gpu);
    let s2 = table.insert(0xBBBB, tr_tek.gpu);
    let s1_dup = table.insert(0xCCCC, tr_cliff.gpu);
    assert_eq!(s1.0, 1);
    assert_eq!(s2.0, 2);
    assert_eq!(s1_dup, s1);
    assert_eq!(table.len(), 3);
    assert_eq!(table.to_gpu_bytes().len(), 3 * 144);
}

#[test]
fn hardware_linear_bc_format_mappers_cover_bc1_bc3_bc4_bc5_bc7_and_reject_unaligned() {
    // Normal maps: hardware linear BC5/BC7/BC3/BC1 when 4x4 aligned; None when unaligned or BGRA8.
    assert_eq!(
        map_linear_normal_pixel_format(PixelFormatKind::Bc5, 1024, 1024),
        Some(LiveTextureFormat::Bc5Unorm)
    );
    assert_eq!(
        map_linear_normal_pixel_format(PixelFormatKind::Bc7, 512, 512),
        Some(LiveTextureFormat::Bc7Unorm)
    );
    assert_eq!(
        map_linear_normal_pixel_format(PixelFormatKind::Bc3, 256, 256),
        Some(LiveTextureFormat::Bc3Unorm)
    );
    assert_eq!(
        map_linear_normal_pixel_format(PixelFormatKind::Bc1, 128, 128),
        Some(LiveTextureFormat::Bc1Unorm)
    );
    assert_eq!(
        map_linear_normal_pixel_format(PixelFormatKind::Rgba8, 64, 64),
        Some(LiveTextureFormat::Rgba8Unorm)
    );
    assert_eq!(
        map_linear_normal_pixel_format(PixelFormatKind::Bgra8, 64, 64),
        None,
        "BGRA8 linear normals must fall back to CPU RGBA8 unpack"
    );
    assert_eq!(
        map_linear_normal_pixel_format(PixelFormatKind::Bc5, 6, 6),
        None,
        "non-4x4-aligned BC5 mip must fall back cleanly"
    );

    // ORM maps: hardware linear BC1/BC3/BC4/BC5/BC7 + R8Unorm for G8.
    assert_eq!(
        map_linear_orm_pixel_format(PixelFormatKind::Bc1, 1024, 1024),
        Some(LiveTextureFormat::Bc1Unorm)
    );
    assert_eq!(
        map_linear_orm_pixel_format(PixelFormatKind::Bc3, 512, 512),
        Some(LiveTextureFormat::Bc3Unorm)
    );
    assert_eq!(
        map_linear_orm_pixel_format(PixelFormatKind::Bc4, 512, 512),
        Some(LiveTextureFormat::Bc4Unorm)
    );
    assert_eq!(
        map_linear_orm_pixel_format(PixelFormatKind::Bc5, 512, 512),
        Some(LiveTextureFormat::Bc5Unorm)
    );
    assert_eq!(
        map_linear_orm_pixel_format(PixelFormatKind::Bc7, 1024, 1024),
        Some(LiveTextureFormat::Bc7Unorm)
    );
    assert_eq!(
        map_linear_orm_pixel_format(PixelFormatKind::G8, 256, 256),
        Some(LiveTextureFormat::R8Unorm)
    );
    assert_eq!(map_linear_orm_pixel_format(PixelFormatKind::Bc7, 3, 3), None);

    // Single-channel BC4 ORM translates to SingleChannelRoughness (reading `.r`, matching Bc4Unorm)
    // and BC5 normal sets NORMAL_IS_BC5!
    let mut rock = ResolvedMaterialPbr::default();
    rock.base.material_name = "MI_TestRock".into();
    rock.base.texture_name = "T_TestRock_D".into();
    rock.base.albedo_texture_ptr = 0x1001;
    rock.normal_texture_ptr = 0x1002;
    rock.normal_texture_name = "T_TestRock_N".into();
    rock.orm_texture_ptr = 0x1003;
    rock.orm_texture_name = "T_TestRock_R".into();
    let tr = translate_resolved_material(
        0x2000,
        &rock,
        false,
        false,
        &RecoveredMaterialExtras::default(),
        &MaterialBridgeChannels {
            albedo_dims: [1024, 1024],
            albedo_format: Some(PixelFormatKind::Bc7),
            albedo_is_vt: false,
            albedo_vt_layers: Vec::new(),
            has_albedo: true,
            normal_ptr: 0x1002,
            normal_vt_layer: None,
            normal_dims: [1024, 1024],
            normal_format: Some(PixelFormatKind::Bc5),
            has_normal: true,
            orm_ptr: 0x1003,
            orm_vt_layer: None,
            orm_dims: [1024, 1024],
            orm_format: Some(PixelFormatKind::Bc4),
            has_orm: true,
            orm_summary: None,
            emissive_dims: [0, 0],
            emissive_format: None,
            has_emissive: false,
            emissive_color: None,
        },
    );
    assert!(tr.feature_flags.contains(MaterialFeatureFlags::NORMAL_IS_BC5));
    assert_eq!(tr.orm_swizzle, OrmChannelSwizzle::SingleChannelRoughness);
}

#[test]
fn mi_shared_rocks_grey_vector_param_still_calibrates_warm_sandstone() {
    // Stage 3.1: an authored mid-grey UE5 base-color vector parameter
    // ([0.8, 0.8, 0.8]) is achromatic and must not block warm calibration.
    let mut rocks = ResolvedMaterialPbr::default();
    rocks.base.material_name = "MI_Shared_Rocks".into();
    rocks.base.texture_name = "T_Rock_01_Albedo".into();
    rocks.base.base_color = Some([0.8, 0.8, 0.8, 1.0]);
    let neutral_grey = AlbedoMipSummary {
        mean_rgb: [0.58, 0.57, 0.56],
        mean_alpha: 1.0,
        saturation: 0.03,
        luma_stddev: 0.11,
    };
    assert!(maybe_calibrate_neutral_rock_tint(
        &mut rocks,
        &RecoveredMaterialExtras::default(),
        false,
        false,
        Some(neutral_grey),
    ));
    assert_eq!(rocks.color_tint, Some(WARM_ISLAND_SANDSTONE_TINT));
}

#[test]
fn non_pbr_utility_textures_evicted_from_all_channels_for_e003() {
    let mem = SliceMemory::new(0x10_0000, &[0u8; 0x1000]);
    let mut resolved = ResolvedMaterialPbr::default();
    resolved.base.material_name = "MI_Coral_Table".into();
    resolved.base.albedo_texture_ptr = 0x10_0100;
    resolved.base.texture_name = "TA_NewGrass_BCR".into();
    resolved.normal_texture_ptr = 0x10_0200;
    resolved.normal_texture_name = "Heightmap".into();
    resolved.orm_texture_ptr = 0x10_0300;
    resolved.orm_texture_name = "Ripple_Sheet".into();
    resolved.emissive_texture_ptr = 0x10_0400;
    resolved.emissive_texture_name = "SM_Coral_Table_E_RGB_PivotPos_A_ParentIndexInt_UV2".into();
    resolved.subsurface_texture_ptr = 0x10_0500;
    resolved.subsurface_texture_name = "T_RVT_Default".into();

    let _ = recover_material_pbr_channels(&mem, 0, 0, &mut resolved);
    assert_eq!(resolved.base.albedo_texture_ptr, 0);
    assert_eq!(resolved.normal_texture_ptr, 0);
    assert_eq!(resolved.orm_texture_ptr, 0);
    assert_eq!(resolved.emissive_texture_ptr, 0);
    assert_eq!(resolved.subsurface_texture_ptr, 0);
}

#[test]
fn sibling_wood_pbr_inheritance_binds_bark_normal_and_orm_onto_bigpalm_cut_surface() {
    const BARK_MAT: u64 = 0x0000_0100_0000_1000;
    const CUT_MAT: u64 = 0x0000_0100_0000_2000;
    const BARK_NRM_TEX: u64 = 0x0000_0200_0000_0010;
    const BARK_ORM_TEX: u64 = 0x0000_0200_0000_0020;
    const CUT_ALB_TEX: u64 = 0x0000_0200_0000_0030;

    let mut table = new_material_table_with_sentinel();
    let mut bark_gpu = UniversalMaterialGpu::default();
    let bark_flags = MaterialFeatureFlags::HAS_ALBEDO_TEX
        .union(MaterialFeatureFlags::HAS_NORMAL_TEX)
        .union(MaterialFeatureFlags::NORMAL_IS_BC5)
        .union(MaterialFeatureFlags::HAS_ORM_TEX);
    bark_gpu.flags_and_swizzle[0] = bark_flags.bits();
    bark_gpu.flags_and_swizzle[1] = OrmChannelSwizzle::Ord.pack_u32();
    let bark_slot = table.insert(BARK_MAT, bark_gpu);

    let mut cut_gpu = UniversalMaterialGpu::default();
    cut_gpu.flags_and_swizzle[0] = MaterialFeatureFlags::HAS_ALBEDO_TEX.bits();
    let cut_slot = table.insert(CUT_MAT, cut_gpu);

    let mut bark_resolved = ResolvedMaterialPbr::default();
    bark_resolved.base.material_name = "MI_BigPalm_Bark".into();
    bark_resolved.base.albedo_texture_ptr = 0x0000_0200_0000_0001;
    bark_resolved.orm_layout = OrmChannelLayout::Ord;
    let bark_info = build_cached_material_info(
        bark_resolved,
        false,
        false,
        false,
        true,
        [1024, 1024],
        false,
        BARK_NRM_TEX,
        None,
        true,
        BARK_ORM_TEX,
        None,
        true,
        Some(OrmChannelSummary {
            mean_ao: 0.82,
            mean_roughness: 0.88,
            mean_metallic: 0.0,
        }),
        false,
        None,
        bark_slot.0,
        bark_flags.bits(),
        OrmChannelSwizzle::Ord,
        material_bind_key(BARK_MAT),
    );

    let mut cut_resolved = ResolvedMaterialPbr::default();
    cut_resolved.base.material_name = "MI_BigPalm_cut_surface".into();
    cut_resolved.base.albedo_texture_ptr = CUT_ALB_TEX;
    let cut_info = build_cached_material_info(
        cut_resolved,
        false,
        false,
        false,
        true,
        [1024, 1024],
        false,
        0,
        None,
        false,
        0,
        None,
        false,
        None,
        false,
        None,
        cut_slot.0,
        MaterialFeatureFlags::HAS_ALBEDO_TEX.bits(),
        OrmChannelSwizzle::Orm,
        material_bind_key(CUT_MAT),
    );

    let mut materials = HashMap::new();
    materials.insert(BARK_MAT, bark_info);
    materials.insert(CUT_MAT, cut_info);

    let named = vec![
        (BARK_MAT, "MI_BigPalm_Bark".to_string()),
        (CUT_MAT, "MI_BigPalm_cut_surface".to_string()),
    ];
    let rebinds = apply_sibling_wood_pbr_inheritance(&named, &mut materials, &mut table);
    assert_eq!(rebinds.len(), 1);
    let (rebound_ptr, binding) = rebinds[0];
    assert_eq!(rebound_ptr, CUT_MAT);
    assert_eq!(binding.albedo_tex_key, CUT_ALB_TEX);
    assert_eq!(
        binding.normal_tex_key,
        channel_tex_key(BARK_NRM_TEX, NORMAL_TEX_KEY_BIT, 0)
    );
    assert_eq!(binding.orm_tex_key, channel_tex_key(BARK_ORM_TEX, ORM_TEX_KEY_BIT, 0));

    let updated_cut = &materials[&CUT_MAT];
    assert!(updated_cut.has_normal_texture);
    assert!(updated_cut.has_orm_texture);
    assert_eq!(updated_cut.normal_texture_ptr, BARK_NRM_TEX);
    assert_eq!(updated_cut.orm_texture_ptr, BARK_ORM_TEX);
    assert_eq!(updated_cut.orm_swizzle, OrmChannelSwizzle::Ord);
    let flags = MaterialFeatureFlags::from_bits_truncate(updated_cut.universal_flags);
    assert!(flags.contains(MaterialFeatureFlags::HAS_NORMAL_TEX));
    assert!(flags.contains(MaterialFeatureFlags::NORMAL_IS_BC5));
    assert!(flags.contains(MaterialFeatureFlags::HAS_ORM_TEX));
}
