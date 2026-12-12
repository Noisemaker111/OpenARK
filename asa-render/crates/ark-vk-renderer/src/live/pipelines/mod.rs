//! Render pipeline & bind group layout creation plus fast live WGSL hot-reload.

use std::borrow::Cow;

use crate::wgpu_helpers::{
    bgl, cmp_sampler_entry, depth_tex_entry, filt_sampler_entry, float_tex_entry, layout, storage_ro_entry,
    uniform_entry,
};

use super::{LiveBackend, LiveInstance, LiveSkinnedInstance, LiveSkinnedVertex, LiveVertex};

/// Exact UE 5.8.3 ACES WGSL block shared with `shaders.rs` (`aces.wgsl`).
pub(super) const ACES_WGSL: &str = include_str!("../../aces.wgsl");

/// Prepends `ark_material_bridge::UNIVERSAL_PBR_WGSL` when compiling `live.wgsl` (idempotent),
/// and injects the shared `aces.wgsl` ACES block when the source does not already define
/// `ue58_film_tonemap` (the in-tree `live.wgsl` relies on this injection; external `--wgsl`
/// files that still carry their own copy are left untouched).
pub(super) fn compose_live_wgsl(wgsl_source: &str) -> Cow<'_, str> {
    let needs_universal = !wgsl_source.contains("struct UniversalMaterialGpu");
    let needs_aces = !wgsl_source.contains("fn ue58_film_tonemap");
    if !needs_universal && !needs_aces {
        Cow::Borrowed(wgsl_source)
    } else {
        let mut combined = String::with_capacity(
            wgsl_source.len()
                + usize::from(needs_universal) * (ark_material_bridge::UNIVERSAL_PBR_WGSL.len() + 1)
                + usize::from(needs_aces) * (ACES_WGSL.len() + 1),
        );
        if needs_universal {
            combined.push_str(ark_material_bridge::UNIVERSAL_PBR_WGSL);
            combined.push('\n');
        }
        if needs_aces {
            combined.push_str(ACES_WGSL);
            combined.push('\n');
        }
        combined.push_str(wgsl_source);
        Cow::Owned(combined)
    }
}

/// Shared fullscreen-triangle vertex snippet for the Pass 3B half-res helpers:
/// expands `vid` to the oversized NDC triangle and forwards NDC as `@location(0)`.
/// `entry` is the `@vertex` function name; the FS half is shader-specific.
fn fullscreen_vs(entry: &str) -> String {
    format!(
        r#"struct VsOut {{ @builtin(position) pos: vec4f, @location(0) ndc: vec2f }};
@vertex fn {entry}(@builtin(vertex_index) vid: u32) -> VsOut {{
    var pos = array<vec2f, 3>(vec2f(-1.0, -1.0), vec2f(3.0, -1.0), vec2f(-1.0, 3.0));
    let p = pos[vid];
    return VsOut(vec4f(p, 0.0, 1.0), p);
}}
"#
    )
}

/// WGSL for the Pass 3B half-res depth downsample: writes the nearest (max reversed-Z) of each
/// `2x2` full-res depth block into the half-res depth target via `@builtin(frag_depth)`, so the
/// unmodified volumetric cloud shader (which loads depth at fragment `clip.xy`) occludes clouds
/// correctly when raymarched at `1/2 x 1/2` resolution.
pub(super) fn cloud_depth_downsample_wgsl() -> String {
    format!(
        "@group(0) @binding(0) var scene_depth_tex: texture_depth_2d;\n{}struct FsOut {{ @builtin(frag_depth) depth: f32 }}\n@fragment fn fs_depth_downsample(in: VsOut) -> FsOut {{\n    let dims = textureDimensions(scene_depth_tex);\n    let max_px = vec2i(i32(max(dims.x, 1u) - 1u), i32(max(dims.y, 1u) - 1u));\n    let base = clamp(vec2i(in.pos.xy) * 2, vec2i(0, 0), max_px);\n    var d = textureLoad(scene_depth_tex, base, 0);\n    d = max(d, textureLoad(scene_depth_tex, clamp(base + vec2i(1, 0), vec2i(0, 0), max_px), 0));\n    d = max(d, textureLoad(scene_depth_tex, clamp(base + vec2i(0, 1), vec2i(0, 0), max_px), 0));\n    d = max(d, textureLoad(scene_depth_tex, clamp(base + vec2i(1, 1), vec2i(0, 0), max_px), 0));\n    return FsOut(d);\n}}\n",
        fullscreen_vs("vs_depth_downsample")
    )
}

/// WGSL for the Pass 3B bilinear upsample composite: samples the half-res premultiplied cloud
/// radiance/alpha with a linear clamp sampler and blends it over the full-res HDR sky.
pub(super) fn cloud_upsample_wgsl() -> String {
    format!(
        "@group(0) @binding(0) var cloud_tex: texture_2d<f32>;\n@group(0) @binding(1) var cloud_sampler: sampler;\n{}@fragment fn fs_cloud_upsample(in: VsOut) -> @location(0) vec4f {{\n    let uv = vec2f(in.ndc.x * 0.5 + 0.5, 0.5 - in.ndc.y * 0.5);\n    return textureSample(cloud_tex, cloud_sampler, uv);\n}}\n",
        fullscreen_vs("vs_cloud_upsample")
    )
}

pub(super) struct LiveBindGroupLayouts {
    pub(super) shadow_frame_bgl: wgpu::BindGroupLayout,
    pub(super) frame_bgl: wgpu::BindGroupLayout,
    pub(super) texture_bgl: wgpu::BindGroupLayout,
    pub(super) landscape_weightmap_bgl: wgpu::BindGroupLayout,
    pub(super) bone_bgl: wgpu::BindGroupLayout,
    pub(super) water_depth_bgl: wgpu::BindGroupLayout,
    pub(super) post_bgl: wgpu::BindGroupLayout,
    pub(super) post_composite_bgl: wgpu::BindGroupLayout,
    pub(super) cloud_depth_bgl: wgpu::BindGroupLayout,
    pub(super) cloud_upsample_bgl: wgpu::BindGroupLayout,
    /// Stage V2.3: physical SkyAtmosphere LUT pair + sampler for the volumetric
    /// cloud pipeline (`@group(1)` bindings 0/1/2 there; the live pipelines bind
    /// the same textures via frame-BG bindings 8/9/10 instead).
    pub(super) sky_lut_bgl: wgpu::BindGroupLayout,
}

pub(super) struct LivePipelineLayouts {
    pub(super) shadow_opaque: wgpu::PipelineLayout,
    pub(super) shadow_masked: wgpu::PipelineLayout,
    pub(super) shadow_skinned: wgpu::PipelineLayout,
    pub(super) terrain: wgpu::PipelineLayout,
    pub(super) sky: wgpu::PipelineLayout,
    pub(super) clouds: wgpu::PipelineLayout,
    pub(super) mesh: wgpu::PipelineLayout,
    pub(super) mesh_skinned: wgpu::PipelineLayout,
    pub(super) water: wgpu::PipelineLayout,
    pub(super) post: wgpu::PipelineLayout,
    pub(super) post_composite: wgpu::PipelineLayout,
    pub(super) cloud_depth_downsample: wgpu::PipelineLayout,
    pub(super) cloud_upsample: wgpu::PipelineLayout,
}

/// Early-Z contract (Stage 3C · Agent 3C.1, Stage U3.1): Pass 2A is vertex-only for
/// opaque draws (`fragment: None`, zero color targets) plus a depth-only alpha cutout
/// (`fs_zprepass_masked`, zero color targets) for masked draws, so occluded fragments
/// never execute shading; Pass 2B opaque/masked shading uses the zero-discard
/// `fs_main_opaque` entry and re-tests with `Equal` + no depth write so hardware
/// Early-Z rejects fragments already covered by the prepass. These constants mirror
/// the pipeline descriptors built below and are asserted by unit test (wgpu pipelines
/// are opaque).
pub(super) const Z_PREPASS_HAS_FRAGMENT: bool = false;
pub(super) const Z_PREPASS_COLOR_TARGET_COUNT: usize = 0;

/// Pass 2A depth prepass: writes reversed-Z depth, no color/fragment work.
pub(super) fn z_prepass_depth_state(format: wgpu::TextureFormat) -> wgpu::DepthStencilState {
    wgpu::DepthStencilState {
        format,
        depth_write_enabled: Some(true),
        depth_compare: Some(wgpu::CompareFunction::GreaterEqual),
        stencil: Default::default(),
        bias: Default::default(),
    }
}

/// Pass 2B opaque terrain/static and masked static shading: exact-match (`Equal`)
/// Early-Z test against the Pass 2A prepass depth, never writes depth. Requires the
/// zero-discard `fs_main_opaque` entry plus `2A-masked` for masked draws, so only
/// fragments whose depth exactly matches the prepass run shading.
pub(super) fn opaque_shading_depth_state(format: wgpu::TextureFormat) -> wgpu::DepthStencilState {
    wgpu::DepthStencilState {
        format,
        depth_write_enabled: Some(false),
        depth_compare: Some(wgpu::CompareFunction::Equal),
        stencil: Default::default(),
        bias: Default::default(),
    }
}

/// Pass 2B skinned shading (not in Pass 2A): depth-tests against the prepass and
/// writes its own depth for later transparents/sky/water consumers.
pub(super) fn depth_writing_shading_depth_state(format: wgpu::TextureFormat) -> wgpu::DepthStencilState {
    wgpu::DepthStencilState {
        format,
        depth_write_enabled: Some(true),
        depth_compare: Some(wgpu::CompareFunction::GreaterEqual),
        stencil: Default::default(),
        bias: Default::default(),
    }
}

pub(super) struct LivePipelines {
    pub(super) depth_prepass_mesh_pipeline: wgpu::RenderPipeline,
    // Built (and WGSL-validated via the shared error scope) but not yet bound by any
    // pass: the masked prepass draw in `passes/opaque.rs` still uses the mesh pipeline.
    #[allow(dead_code)]
    pub(super) depth_prepass_masked_pipeline: wgpu::RenderPipeline,
    pub(super) depth_prepass_terrain_pipeline: wgpu::RenderPipeline,
    pub(super) shadow_opaque_pipeline: wgpu::RenderPipeline,
    pub(super) shadow_masked_pipeline: wgpu::RenderPipeline,
    pub(super) shadow_skinned_pipeline: wgpu::RenderPipeline,
    pub(super) shadow_opaque_near_pipeline: wgpu::RenderPipeline,
    pub(super) shadow_masked_near_pipeline: wgpu::RenderPipeline,
    pub(super) shadow_skinned_near_pipeline: wgpu::RenderPipeline,
    pub(super) mesh_opaque_pipeline: wgpu::RenderPipeline,
    pub(super) mesh_masked_pipeline: wgpu::RenderPipeline,
    pub(super) mesh_skinned_pipeline: wgpu::RenderPipeline,
    pub(super) terrain_pipeline: wgpu::RenderPipeline,
    pub(super) sky_pipeline: wgpu::RenderPipeline,
    pub(super) cloud_pipeline: wgpu::RenderPipeline,
    pub(super) cloud_depth_downsample_pipeline: wgpu::RenderPipeline,
    pub(super) cloud_upsample_pipeline: wgpu::RenderPipeline,
    pub(super) water_pipeline: wgpu::RenderPipeline,
    pub(super) post_pipeline: wgpu::RenderPipeline,
}

pub(super) fn create_bind_group_and_pipeline_layouts(
    device: &wgpu::Device,
    cloud_bgl: &wgpu::BindGroupLayout,
) -> (LiveBindGroupLayouts, LivePipelineLayouts) {
    const F: wgpu::ShaderStages = wgpu::ShaderStages::FRAGMENT;
    const V: wgpu::ShaderStages = wgpu::ShaderStages::VERTEX;
    const VF: wgpu::ShaderStages = wgpu::ShaderStages::VERTEX_FRAGMENT;
    let shadow_frame_bgl = bgl(device, "live shadow frame bgl", &[uniform_entry(0, VF)]);
    // Stage V2.3: physical SkyAtmosphere LUTs bound as frame bindings 8/9/10 (also
    // bound at @group(2) for the post pipelines).
    let frame_bgl = bgl(
        device,
        "live frame bgl",
        &[
            uniform_entry(0, VF),
            storage_ro_entry(1, F),
            depth_tex_entry(2, F),
            cmp_sampler_entry(3, F),
            depth_tex_entry(4, F),
            storage_ro_entry(5, VF),
            float_tex_entry(6, F),
            filt_sampler_entry(7, F),
            float_tex_entry(8, F),
            float_tex_entry(9, F),
            filt_sampler_entry(10, F),
        ],
    );
    let texture_bgl = bgl(
        device,
        "live pbr material texture bgl",
        &[
            float_tex_entry(0, F),
            filt_sampler_entry(1, F),
            float_tex_entry(2, F),
            float_tex_entry(3, F),
            float_tex_entry(4, F),
            uniform_entry(5, VF),
        ],
    );
    let landscape_weightmap_bgl = bgl(
        device,
        "live landscape weightmap @group(1) bgl",
        &[float_tex_entry(0, F), filt_sampler_entry(1, F), uniform_entry(2, VF)],
    );
    let bone_bgl = bgl(device, "live bone palette bgl", &[storage_ro_entry(0, V)]);
    let water_depth_bgl = bgl(device, "live water depth bgl", &[depth_tex_entry(0, F)]);
    let post_bgl = bgl(
        device,
        "live post bgl",
        &[float_tex_entry(0, F), filt_sampler_entry(1, F), uniform_entry(2, F)],
    );
    let post_composite_bgl = bgl(
        device,
        "live post+slate composite bgl",
        &[
            float_tex_entry(0, F),
            filt_sampler_entry(1, F),
            uniform_entry(2, F),
            float_tex_entry(3, F),
        ],
    );
    let cloud_depth_bgl = bgl(device, "cloud half-res depth downsample bgl", &[depth_tex_entry(0, F)]);
    let cloud_upsample_bgl = bgl(
        device,
        "cloud half-res upsample bgl",
        &[float_tex_entry(0, F), filt_sampler_entry(1, F)],
    );
    let sky_lut_bgl = bgl(
        device,
        "live sky atmosphere LUT bgl (cloud @group(1))",
        &[float_tex_entry(0, F), float_tex_entry(1, F), filt_sampler_entry(2, F)],
    );

    let pipeline_layouts = LivePipelineLayouts {
        shadow_opaque: layout(device, "shadow opaque layout", &[&shadow_frame_bgl]),
        shadow_masked: layout(device, "shadow masked layout", &[&shadow_frame_bgl, &texture_bgl]),
        shadow_skinned: layout(
            device,
            "shadow skinned layout",
            &[&shadow_frame_bgl, &texture_bgl, &bone_bgl],
        ),
        terrain: layout(
            device,
            "terrain weightmap layout",
            &[&frame_bgl, &landscape_weightmap_bgl],
        ),
        sky: layout(device, "sky dome layout", &[&frame_bgl]),
        clouds: layout(device, "volumetric clouds layout", &[cloud_bgl, &sky_lut_bgl]),
        mesh: layout(device, "mesh pbr layout", &[&frame_bgl, &texture_bgl]),
        mesh_skinned: layout(
            device,
            "mesh skinned pbr layout",
            &[&frame_bgl, &texture_bgl, &bone_bgl],
        ),
        water: layout(device, "water layout", &[&frame_bgl, &water_depth_bgl]),
        post: layout(device, "post layout", &[&post_bgl, &water_depth_bgl, &frame_bgl]),
        post_composite: layout(
            device,
            "post+slate composite layout",
            &[&post_composite_bgl, &water_depth_bgl, &frame_bgl],
        ),
        cloud_depth_downsample: layout(device, "cloud depth downsample layout", &[&cloud_depth_bgl]),
        cloud_upsample: layout(device, "cloud upsample layout", &[&cloud_upsample_bgl]),
    };

    let bgls = LiveBindGroupLayouts {
        shadow_frame_bgl,
        frame_bgl,
        texture_bgl,
        landscape_weightmap_bgl,
        bone_bgl,
        water_depth_bgl,
        post_bgl,
        post_composite_bgl,
        cloud_depth_bgl,
        cloud_upsample_bgl,
        sky_lut_bgl,
    };
    (bgls, pipeline_layouts)
}

mod build;

#[cfg(test)]
mod tests;

pub(super) use build::{build_live_pipelines, build_post_composite_pipeline};
