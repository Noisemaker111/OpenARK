//! Resource unit tests: `E008` sRGB-vs-linear channel contract and fail-closed
//! OOM-scoped linear BC texture upload — split out of `live/resources.rs` tests.
use super::buffers::try_create_texture;
use super::*;
use crate::live::{LiveBackend, LiveMaterialBinding, LiveTextureFormat, LiveTextureUpload};

#[test]
fn e008_fallback_and_channel_texture_formats_enforce_srgb_vs_linear_contract() {
    // 1. Every persistent 1x1 fallback texture must satisfy its role's color-space contract.
    for (role, fmt) in fallback_pbr_texture_formats() {
        assert!(
            is_wgpu_format_valid_for_role(role, fmt),
            "E008 violation: fallback texture role {role:?} has mismatched format {fmt:?}"
        );
    }

    // 2. Albedo & Emissive accept ONLY sRGB formats and reject linear formats.
    for srgb_fmt in [
        LiveTextureFormat::Rgba8Srgb,
        LiveTextureFormat::Bgra8Srgb,
        LiveTextureFormat::Bc1Srgb,
        LiveTextureFormat::Bc2Srgb,
        LiveTextureFormat::Bc3Srgb,
        LiveTextureFormat::Bc7Srgb,
    ] {
        let wf = wgpu_format_for_live_texture(srgb_fmt);
        assert!(is_wgpu_format_valid_for_role(TextureChannelRole::Albedo, wf));
        assert!(is_wgpu_format_valid_for_role(TextureChannelRole::Emissive, wf));
        assert!(
            !is_wgpu_format_valid_for_role(TextureChannelRole::Normal, wf),
            "Normal map must NEVER accept sRGB format {wf:?}"
        );
        assert!(
            !is_wgpu_format_valid_for_role(TextureChannelRole::Orm, wf),
            "ORM map must NEVER accept sRGB format {wf:?}"
        );
        assert!(
            !is_wgpu_format_valid_for_role(TextureChannelRole::LandscapeWeightmap, wf),
            "Landscape weightmap must NEVER accept sRGB format {wf:?}"
        );
    }

    // 3. Normal, ORM, LandscapeWeightmap, and Cloud LUTs accept ONLY linear formats
    // (including hardware linear BC1/BC3/BC4/BC5/BC7 for 4-8x VRAM savings!).
    for lin_fmt in [
        LiveTextureFormat::Rgba8Unorm,
        LiveTextureFormat::R8Unorm,
        LiveTextureFormat::Bc1Unorm,
        LiveTextureFormat::Bc3Unorm,
        LiveTextureFormat::Bc4Unorm,
        LiveTextureFormat::Bc5Unorm,
        LiveTextureFormat::Bc7Unorm,
    ] {
        let wf = wgpu_format_for_live_texture(lin_fmt);
        assert!(is_wgpu_format_valid_for_role(TextureChannelRole::Normal, wf));
        assert!(is_wgpu_format_valid_for_role(TextureChannelRole::Orm, wf));
        assert!(is_wgpu_format_valid_for_role(
            TextureChannelRole::LandscapeWeightmap,
            wf
        ));
        assert!(is_wgpu_format_valid_for_role(TextureChannelRole::CloudVolume3D, wf));
        assert!(is_wgpu_format_valid_for_role(TextureChannelRole::CloudWeather2D, wf));
        assert!(is_wgpu_format_valid_for_role(TextureChannelRole::CloudBlueNoise2D, wf));
        assert!(!is_wgpu_format_valid_for_role(TextureChannelRole::Albedo, wf));
        assert!(!is_wgpu_format_valid_for_role(TextureChannelRole::Emissive, wf));
    }
}

#[test]
fn linear_bc_textures_upload_and_oom_error_scopes_fail_closed_without_panicking() {
    let Ok(mut backend) = LiveBackend::new(64, 64) else {
        return; // Skip if no Vulkan adapter available.
    };

    // 1. Hardware linear BC1/BC3/BC4/BC5/BC7 upload cleanly with 4-8x smaller payloads than RGBA8.
    let bc8_bytes = [0u8; 8 * 4]; // 8x8 -> 2x2 blocks * 8 B = 32 B (vs 256 B RGBA8 = 8x smaller)
    let bc16_bytes = [0u8; 16 * 4]; // 8x8 -> 2x2 blocks * 16 B = 64 B (vs 256 B RGBA8 = 4x smaller)
    if backend.supports_bc {
        for (key, fmt, bytes) in [
            (501u64, LiveTextureFormat::Bc1Unorm, &bc8_bytes[..]),
            (502, LiveTextureFormat::Bc3Unorm, &bc16_bytes[..]),
            (503, LiveTextureFormat::Bc4Unorm, &bc8_bytes[..]),
            (504, LiveTextureFormat::Bc5Unorm, &bc16_bytes[..]),
            (505, LiveTextureFormat::Bc7Unorm, &bc16_bytes[..]),
        ] {
            assert!(
                backend.upload_texture(
                    key,
                    LiveTextureUpload {
                        width: 8,
                        height: 8,
                        format: fmt,
                        bytes,
                    },
                ),
                "linear hardware BC format {fmt:?} must upload cleanly on Vulkan"
            );
            assert!(backend.has_texture(key));
        }
        // Bind BC5 normal + BC7 ORM into a material bind group without panicking.
        assert!(backend.register_material_binding(
            777,
            LiveMaterialBinding {
                material_slot: 0,
                feature_flags: 0,
                albedo_tex_key: 0,
                normal_tex_key: 504,
                orm_tex_key: 505,
                emissive_tex_key: 0,
            },
        ));
        assert!(backend.has_material_binding(777));
    }

    // 2. Error-scoped allocation rejects impossible GPU texture dimensions cleanly without panicking!
    let bad_tex = try_create_texture(
        &backend.device,
        &wgpu::TextureDescriptor {
            label: Some("impossible oversized texture"),
            size: wgpu::Extent3d {
                width: 65_536,
                height: 65_536,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba8Unorm,
            usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
            view_formats: &[],
        },
    );
    assert!(
        bad_tex.is_err(),
        "oversized GPU texture allocation must return Err via error scope instead of panicking"
    );
    assert!(
        !backend.upload_mesh(999, &[], &[]),
        "empty mesh upload must return false"
    );
}
