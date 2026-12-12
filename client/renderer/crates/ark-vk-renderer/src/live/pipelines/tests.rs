use std::mem::offset_of;

use super::*;
use crate::live::LiveFrameUniform;

#[test]
fn cloud_half_res_wgsl_parses_and_validates_with_naga() {
    for (label, src) in [
        ("depth downsample", cloud_depth_downsample_wgsl()),
        ("upsample", cloud_upsample_wgsl()),
    ] {
        let module = wgpu::naga::front::wgsl::parse_str(&src)
            .unwrap_or_else(|e| panic!("{label} WGSL parse failed:\n{}", e.emit_to_string(&src)));
        let mut validator = wgpu::naga::valid::Validator::new(
            wgpu::naga::valid::ValidationFlags::all(),
            wgpu::naga::valid::Capabilities::all(),
        );
        validator
            .validate(&module)
            .unwrap_or_else(|e| panic!("{label} WGSL naga validation failed:\n{e:#?}"));
    }
}

#[test]
fn live_wgsl_parses_validates_with_naga_all_flags_and_matches_frame_uniform_layout() {
    let composed = compose_live_wgsl(include_str!("../../live.wgsl"));
    let module = wgpu::naga::front::wgsl::parse_str(&composed)
        .unwrap_or_else(|e| panic!("live.wgsl parse failed:\n{}", e.emit_to_string(&composed)));

    let mut validator = wgpu::naga::valid::Validator::new(
        wgpu::naga::valid::ValidationFlags::all(),
        wgpu::naga::valid::Capabilities::all(),
    );
    validator
        .validate(&module)
        .unwrap_or_else(|e| panic!("live.wgsl naga validation failed:\n{e:#?}"));

    let entry_names: Vec<&str> = module.entry_points.iter().map(|e| e.name.as_str()).collect();
    for required in [
        "vs_shadow",
        "vs_shadow_near",
        "vs_skinned_shadow",
        "vs_skinned_shadow_near",
        "vs_shadow_masked",
        "vs_shadow_masked_near",
        "fs_shadow_masked",
        "vs_terrain",
        "fs_terrain",
        "vs_main",
        "vs_skinned_main",
        "fs_main",
        "fs_main_opaque",
        "fs_zprepass_masked",
        "vs_sky",
        "fs_sky",
        "vs_water",
        "fs_water",
        "vs_post",
        "fs_post",
        "fs_post_composite",
    ] {
        assert!(
            entry_names.contains(&required),
            "missing WGSL entry point `{required}` (found {entry_names:?})"
        );
    }

    // Verify WGSL `struct FrameUniform` matches Rust `LiveFrameUniform` byte-for-byte!
    let frame_ty = module
        .types
        .iter()
        .find_map(|(_, ty)| (ty.name.as_deref() == Some("FrameUniform")).then_some(ty))
        .expect("FrameUniform struct must exist in live.wgsl");
    let wgpu::naga::TypeInner::Struct { members, span } = &frame_ty.inner else {
        panic!("FrameUniform must be a WGSL struct");
    };
    assert_eq!(
        *span as usize,
        std::mem::size_of::<LiveFrameUniform>(),
        "WGSL FrameUniform span must match Rust size_of::<LiveFrameUniform>()"
    );
    let expected: &[(&str, usize)] = &[
        ("view_proj", offset_of!(LiveFrameUniform, view_proj)),
        ("inv_view_proj", offset_of!(LiveFrameUniform, inv_view_proj)),
        ("sun_view_proj", offset_of!(LiveFrameUniform, sun_view_proj)),
        ("sun_view_proj_near", offset_of!(LiveFrameUniform, sun_view_proj_near)),
        ("sun_dir_intensity", offset_of!(LiveFrameUniform, sun_dir_intensity)),
        ("sun_color_exposure", offset_of!(LiveFrameUniform, sun_color_exposure)),
        ("sky_zenith_time", offset_of!(LiveFrameUniform, sky_zenith_time)),
        ("sky_horizon_fog", offset_of!(LiveFrameUniform, sky_horizon_fog)),
        ("water_and_cam", offset_of!(LiveFrameUniform, water_and_cam)),
        ("viewport_and_lights", offset_of!(LiveFrameUniform, viewport_and_lights)),
        (
            "sky_lower_hemi_intensity",
            offset_of!(LiveFrameUniform, sky_lower_hemi_intensity),
        ),
        (
            "fog_inscatter_falloff",
            offset_of!(LiveFrameUniform, fog_inscatter_falloff),
        ),
        (
            "fog_start_cloud_bounds",
            offset_of!(LiveFrameUniform, fog_start_cloud_bounds),
        ),
        ("post_params", offset_of!(LiveFrameUniform, post_params)),
        ("sky_sh", offset_of!(LiveFrameUniform, sky_sh)),
        ("sky_atmo_params", offset_of!(LiveFrameUniform, sky_atmo_params)),
    ];
    assert_eq!(members.len(), expected.len());
    for (m, (name, off)) in members.iter().zip(expected.iter()) {
        assert_eq!(m.name.as_deref(), Some(*name));
        assert_eq!(m.offset as usize, *off, "FrameUniform offset mismatch for `{name}`");
    }

    // Verify vertex layouts carry real 16-byte tangents (48 B LiveVertex, 80 B LiveSkinnedVertex).
    assert_eq!(std::mem::size_of::<LiveVertex>(), 48);
    assert_eq!(offset_of!(LiveVertex, tangent), 32);
    assert_eq!(std::mem::size_of::<LiveSkinnedVertex>(), 80);
    assert_eq!(offset_of!(LiveSkinnedVertex, tangent), 32);
    assert_eq!(offset_of!(LiveSkinnedVertex, joints), 48);
    assert_eq!(offset_of!(LiveSkinnedVertex, weights), 64);
}

#[test]
fn early_z_prepass_and_opaque_shading_depth_config() {
    // Pass 2A: vertex-only, zero color targets (no fragment execution).
    assert!(!Z_PREPASS_HAS_FRAGMENT);
    assert_eq!(Z_PREPASS_COLOR_TARGET_COUNT, 0);
    let prepass = z_prepass_depth_state(wgpu::TextureFormat::Depth32Float);
    assert_eq!(prepass.format, wgpu::TextureFormat::Depth32Float);
    assert_eq!(prepass.depth_write_enabled, Some(true));
    assert_eq!(prepass.depth_compare, Some(wgpu::CompareFunction::GreaterEqual));

    // Pass 2B opaque terrain/static AND masked static shading share the exact-match
    // Early-Z state (`Equal`, no depth write) against Pass 2A / 2A-masked.
    let opaque = opaque_shading_depth_state(wgpu::TextureFormat::Depth32Float);
    assert_eq!(opaque.format, wgpu::TextureFormat::Depth32Float);
    assert_eq!(opaque.depth_write_enabled, Some(false));
    assert_eq!(opaque.depth_compare, Some(wgpu::CompareFunction::Equal));

    // Stage U3.1 zero-discard split: both Pass 2B static pipelines use
    // `fs_main_opaque`, whose body (and `shade_mesh_no_discard`) contain no
    // discard statement, so hardware Early-Z stays enabled on NVIDIA.
    let wgsl = include_str!("../../live.wgsl");
    assert_eq!(wgsl.matches("fs_main_opaque").count(), 1, "entry-point definition");
    let opaque_body = wgsl
        .split("@fragment fn fs_main_opaque")
        .nth(1)
        .expect("fs_main_opaque entry point")
        .split("@fragment")
        .next()
        .expect("fs_main_opaque body");
    assert!(
        !opaque_body.contains("discard;"),
        "fs_main_opaque must not discard: {opaque_body}"
    );
    let shade_body = wgsl
        .split("fn shade_mesh_no_discard")
        .nth(1)
        .expect("shade_mesh_no_discard helper")
        .split("@fragment fn fs_main_opaque")
        .next()
        .expect("shade_mesh_no_discard body");
    assert!(
        !shade_body.contains("discard;"),
        "shade_mesh_no_discard must contain zero discard statements"
    );
    assert!(wgsl.contains("fn should_discard_mesh"), "shared alpha-clip helper");
    assert!(
        wgsl.contains("@fragment fn fs_zprepass_masked"),
        "2A-masked entry point"
    );
    assert!(
        wgsl.contains("eval_alpha_mask"),
        "universal alpha-clip via eval_alpha_mask"
    );

    // Pass 2B skinned shading: tests against prepass, still writes depth.
    let writing = depth_writing_shading_depth_state(wgpu::TextureFormat::Depth32Float);
    assert_eq!(writing.format, wgpu::TextureFormat::Depth32Float);
    assert_eq!(writing.depth_write_enabled, Some(true));
    assert_eq!(writing.depth_compare, Some(wgpu::CompareFunction::GreaterEqual));
}
