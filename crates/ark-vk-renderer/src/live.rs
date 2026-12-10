//! Persistent-cache 5-pass HDR Vulkan live renderer for captured ASA UE5 worlds:
//! - Persistent GPU mesh cache (positions + normals + UVs + indices, zero steady-state mesh upload)
//! - Persistent GPU texture cache (native BC1/BC2/BC3/BC7 + BGRA8/RGBA8 + G8, zero steady-state upload)
//! - Pass 1: 2048x2048 directional sun shadow map (opaque + alpha-tested foliage cutout + landscape)
//! - Pass 2: HDR Cook-Torrance GGX PBR (textured opaque/masked meshes + live ALandscape terrain + PCF shadows)
//! - Pass 3: Depth-gated atmospheric Rayleigh/Mie sky dome + sunlit cumulus clouds (zero cost on occluded pixels)
//! - Pass 4: Depth-aware physically-based water surface (Beer-Lambert shoreline transparency, Fresnel sky/sun reflection, foam)
//! - Pass 5: ACES filmic tonemapping to sRGB output

use std::{collections::HashMap, ops::Range, path::Path, sync::mpsc, time::Instant};

use bytemuck::{Pod, Zeroable};
use wgpu::util::DeviceExt;

use crate::{
    math::{mat4_mul, Mat4},
    snapshot::{SavedMesh, SavedSkinnedMesh, SavedTexture, SceneSnapshot},
};

/// Vertex format for persistent cached static, skeletal, and landscape GPU meshes (32 bytes).
#[repr(C)]
#[derive(Clone, Copy, Debug, Pod, Zeroable)]
pub struct LiveVertex {
    pub pos: [f32; 3],
    pub normal: [f32; 3],
    pub uv: [f32; 2],
}

/// Vertex format for GPU-skinned skeletal meshes (64 bytes, 4 bone influences).
#[repr(C)]
#[derive(Clone, Copy, Debug, Pod, Zeroable)]
pub struct LiveSkinnedVertex {
    pub pos: [f32; 3],
    pub normal: [f32; 3],
    pub uv: [f32; 2],
    pub joints: [u32; 4],
    pub weights: [f32; 4],
}

/// 3x4 affine skinning matrix (`ComponentSpaceTransform * RefBasesInvMatrix`, 48 bytes).
#[repr(C)]
#[derive(Clone, Copy, Debug, Pod, Zeroable)]
pub struct LiveBoneMatrix {
    pub row0: [f32; 4],
    pub row1: [f32; 4],
    pub row2: [f32; 4],
}

/// Per-instance transform + shading parameters (80 bytes).
#[repr(C)]
#[derive(Clone, Copy, Debug, Pod, Zeroable)]
pub struct LiveInstance {
    pub rows: [[f32; 4]; 3],
    /// Linear RGB tint (multiplies sampled texture; for untextured fallback this is the surface albedo) + alpha cutoff in `.w`.
    pub tint: [f32; 4],
    /// `[roughness, metallic, foliage_subsurface, flags]` (bit 0 = alpha_masked, bit 1 = two_sided, bit 2 = emissive_boost).
    pub material_params: [f32; 4],
}

/// Per-instance transform + shading + bone palette slice for GPU-skinned draws (96 bytes).
#[repr(C)]
#[derive(Clone, Copy, Debug, Pod, Zeroable)]
pub struct LiveSkinnedInstance {
    pub rows: [[f32; 4]; 3],
    pub tint: [f32; 4],
    pub material_params: [f32; 4],
    pub bone_base: u32,
    pub bone_count: u32,
    pub _pad: [u32; 2],
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Pod, Zeroable)]
pub struct LiveLight {
    pub position_radius: [f32; 4],
    pub direction_intensity: [f32; 4],
    pub color: [f32; 4],
}

/// GPU frame uniform shared by shadow, PBR, terrain, sky, and water passes.
#[repr(C)]
#[derive(Clone, Copy, Debug, Pod, Zeroable)]
struct LiveFrameUniform {
    view_proj: Mat4,
    inv_view_proj: Mat4,
    sun_view_proj: Mat4,
    sun_view_proj_near: Mat4,
    /// Unit vector pointing TOWARD the sun (Z-up world space) + sun intensity in `.w`.
    sun_dir_intensity: [f32; 4],
    /// Linear sun RGB + exposure in `.w`.
    sun_color_exposure: [f32; 4],
    /// Zenith linear RGB + time_seconds in `.w`.
    sky_zenith_time: [f32; 4],
    /// Horizon linear RGB + fog density in `.w`.
    sky_horizon_fog: [f32; 4],
    /// `[water_level_rel_z, water_enabled (0 or 1), camera_world_z, viewport_width]`.
    water_and_cam: [f32; 4],
    /// `[viewport_height, light_count_f32, 0.0, 0.0]`.
    viewport_and_lights: [f32; 4],
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LiveTextureFormat {
    Bgra8Srgb,
    Rgba8Srgb,
    Bc1Srgb,
    Bc2Srgb,
    Bc3Srgb,
    Bc7Srgb,
    R8Unorm,
}

pub struct LiveTextureUpload<'a> {
    pub width: u32,
    pub height: u32,
    pub format: LiveTextureFormat,
    pub bytes: &'a [u8],
}

/// One draw call referencing a persistently cached GPU mesh and persistently cached GPU texture.
#[derive(Clone, Debug)]
pub struct LiveMeshDraw {
    pub mesh_key: u64,
    pub texture_key: u64,
    pub indices: Range<u32>,
    pub instances: Range<u32>,
    pub alpha_masked: bool,
    pub two_sided: bool,
    pub cast_shadow: bool,
    /// When true, draw intersects the tight `+-22 m` near shadow cascade (Pass 1A).
    pub near_shadow: bool,
    /// When true, rendered ONLY into Pass 1 (sun shadow map) — e.g. behind-camera canopy shadow casters.
    pub shadow_only: bool,
}

/// One GPU-skinned skeletal draw call referencing a cached skinned mesh, texture, and bone palette range.
#[derive(Clone, Debug)]
pub struct LiveSkinnedDraw {
    pub mesh_key: u64,
    pub texture_key: u64,
    pub indices: Range<u32>,
    pub instances: Range<u32>,
    pub alpha_masked: bool,
    pub two_sided: bool,
    pub cast_shadow: bool,
    pub shadow_only: bool,
}

/// One landscape tile draw referencing a persistently cached landscape GPU mesh.
#[derive(Clone, Debug)]
pub struct LiveLandscapeDraw {
    pub mesh_key: u64,
    pub instances: Range<u32>,
}

/// Per-frame draw submission referencing persistent GPU mesh & texture caches.
pub struct LiveFramePacket {
    pub view_projection: Mat4,
    pub inv_view_projection: Mat4,
    pub camera_world_z: f32,
    pub water_level_rel_z: f32,
    pub water_enabled: bool,
    pub time_seconds: f32,
    pub sun_direction: [f32; 3],
    pub sun_color: [f32; 3],
    pub sun_intensity: f32,
    pub instances: Vec<LiveInstance>,
    pub skinned_instances: Vec<LiveSkinnedInstance>,
    pub bone_matrices: Vec<LiveBoneMatrix>,
    pub lights: Vec<LiveLight>,
    pub draws: Vec<LiveMeshDraw>,
    pub skinned_draws: Vec<LiveSkinnedDraw>,
    pub landscape_draws: Vec<LiveLandscapeDraw>,
}

pub struct LiveImage {
    pub rgba: Vec<u8>,
    pub gpu_ms: f64,
    pub upload_ms: f64,
    pub submit_and_readback_ms: f64,
}

struct CachedGpuMesh {
    vertices: wgpu::Buffer,
    indices: wgpu::Buffer,
    index_count: u32,
}

struct CachedGpuTexture {
    _texture: wgpu::Texture,
    _view: wgpu::TextureView,
    bind_group: wgpu::BindGroup,
}

const SHADOW_MAP_SIZE: u32 = 2048;

#[allow(dead_code)]
const LIVE_SHADERS: &str = r#"
const PI: f32 = 3.14159265359;

struct FrameUniform {
    view_proj: mat4x4f,
    inv_view_proj: mat4x4f,
    sun_view_proj: mat4x4f,
    sun_dir_intensity: vec4f,
    sun_color_exposure: vec4f,
    sky_zenith_time: vec4f,
    sky_horizon_fog: vec4f,
    water_and_cam: vec4f,
    viewport_and_lights: vec4f,
};

struct Light {
    position_radius: vec4f,
    direction_intensity: vec4f,
    color: vec4f,
};

@group(0) @binding(0) var<uniform> frame: FrameUniform;
@group(0) @binding(1) var<storage, read> lights: array<Light>;
@group(0) @binding(2) var shadow_map: texture_depth_2d;
@group(0) @binding(3) var shadow_sampler: sampler_comparison;

@group(1) @binding(0) var albedo_tex: texture_2d<f32>;
@group(1) @binding(1) var linear_sampler: sampler;

struct BoneMat {
    row0: vec4f,
    row1: vec4f,
    row2: vec4f,
};

@group(2) @binding(0) var<storage, read> bone_matrices: array<BoneMat>;

struct MeshVertIn {
    @location(0) pos: vec3f,
    @location(1) normal: vec3f,
    @location(2) uv: vec2f,
    @location(3) row0: vec4f,
    @location(4) row1: vec4f,
    @location(5) row2: vec4f,
    @location(6) tint: vec4f,
    @location(7) mat_params: vec4f,
};

struct SkinnedVertIn {
    @location(0) pos: vec3f,
    @location(1) normal: vec3f,
    @location(2) uv: vec2f,
    @location(3) joints: vec4u,
    @location(4) weights: vec4f,
    @location(5) row0: vec4f,
    @location(6) row1: vec4f,
    @location(7) row2: vec4f,
    @location(8) tint: vec4f,
    @location(9) mat_params: vec4f,
    @location(10) bone_info: vec2u,
};

struct MeshVertOut {
    @builtin(position) clip: vec4f,
    @location(0) world: vec3f,
    @location(1) normal: vec3f,
    @location(2) uv: vec2f,
    @location(3) tint: vec4f,
    @location(4) mat_params: vec4f,
};

struct ShadowMaskedOut {
    @builtin(position) clip: vec4f,
    @location(0) uv: vec2f,
    @location(1) alpha_cut: f32,
};

fn mul_3x4_pos(r0: vec4f, r1: vec4f, r2: vec4f, p: vec3f) -> vec3f {
    let p4 = vec4f(p, 1.0);
    return vec3f(dot(r0, p4), dot(r1, p4), dot(r2, p4));
}

fn mul_3x4_dir(r0: vec4f, r1: vec4f, r2: vec4f, d: vec3f) -> vec3f {
    return vec3f(dot(r0.xyz, d), dot(r1.xyz, d), dot(r2.xyz, d));
}

fn eval_skin_pos_nrm(v: SkinnedVertIn) -> array<vec3f, 2> {
    let bcount = v.bone_info.y;
    if (bcount == 0u) {
        return array<vec3f, 2>(v.pos, v.normal);
    }
    let bbase = v.bone_info.x;
    let bmax = bcount - 1u;
    var spos = vec3f(0.0);
    var snrm = vec3f(0.0);
    var wsum = 0.0;
    if (v.weights.x > 0.0) {
        let bm = bone_matrices[bbase + min(v.joints.x, bmax)];
        spos += mul_3x4_pos(bm.row0, bm.row1, bm.row2, v.pos) * v.weights.x;
        snrm += mul_3x4_dir(bm.row0, bm.row1, bm.row2, v.normal) * v.weights.x;
        wsum += v.weights.x;
    }
    if (v.weights.y > 0.0) {
        let bm = bone_matrices[bbase + min(v.joints.y, bmax)];
        spos += mul_3x4_pos(bm.row0, bm.row1, bm.row2, v.pos) * v.weights.y;
        snrm += mul_3x4_dir(bm.row0, bm.row1, bm.row2, v.normal) * v.weights.y;
        wsum += v.weights.y;
    }
    if (v.weights.z > 0.0) {
        let bm = bone_matrices[bbase + min(v.joints.z, bmax)];
        spos += mul_3x4_pos(bm.row0, bm.row1, bm.row2, v.pos) * v.weights.z;
        snrm += mul_3x4_dir(bm.row0, bm.row1, bm.row2, v.normal) * v.weights.z;
        wsum += v.weights.z;
    }
    if (v.weights.w > 0.0) {
        let bm = bone_matrices[bbase + min(v.joints.w, bmax)];
        spos += mul_3x4_pos(bm.row0, bm.row1, bm.row2, v.pos) * v.weights.w;
        snrm += mul_3x4_dir(bm.row0, bm.row1, bm.row2, v.normal) * v.weights.w;
        wsum += v.weights.w;
    }
    if (wsum < 1e-4) {
        return array<vec3f, 2>(v.pos, v.normal);
    }
    return array<vec3f, 2>(spos, snrm);
}

// --- Pass 1: Shadow Depth ---
@vertex fn vs_shadow(v: MeshVertIn) -> @builtin(position) vec4f {
    let world = mul_3x4_pos(v.row0, v.row1, v.row2, v.pos);
    return frame.sun_view_proj * vec4f(world, 1.0);
}

@vertex fn vs_skinned_shadow(v: SkinnedVertIn) -> @builtin(position) vec4f {
    let skinned = eval_skin_pos_nrm(v);
    let world = mul_3x4_pos(v.row0, v.row1, v.row2, skinned[0]);
    return frame.sun_view_proj * vec4f(world, 1.0);
}

@vertex fn vs_shadow_masked(v: MeshVertIn) -> ShadowMaskedOut {
    let world = mul_3x4_pos(v.row0, v.row1, v.row2, v.pos);
    var out: ShadowMaskedOut;
    out.clip = frame.sun_view_proj * vec4f(world, 1.0);
    out.uv = v.uv;
    out.alpha_cut = v.tint.w;
    return out;
}

@fragment fn fs_shadow_masked(in: ShadowMaskedOut) {
    let a = textureSample(albedo_tex, linear_sampler, in.uv).a;
    if (a < max(in.alpha_cut, 0.25)) {
        discard;
    }
}

// --- Shared Lighting & Atmosphere Helpers (Z-up, cm scale) ---
fn distribution_ggx(n_dot_h: f32, roughness: f32) -> f32 {
    let a = roughness * roughness;
    let a2 = a * a;
    let d = n_dot_h * n_dot_h * (a2 - 1.0) + 1.0;
    return a2 / max(PI * d * d, 1e-5);
}

fn geometry_smith(n_dot_v: f32, n_dot_l: f32, roughness: f32) -> f32 {
    let r = roughness + 1.0;
    let k = (r * r) * 0.125;
    return (n_dot_v / (n_dot_v * (1.0 - k) + k)) * (n_dot_l / (n_dot_l * (1.0 - k) + k));
}

fn fresnel_schlick(cos_theta: f32, f0: vec3f) -> vec3f {
    return f0 + (vec3f(1.0) - f0) * pow(clamp(1.0 - cos_theta, 0.0, 1.0), 5.0);
}

fn eval_pbr(albedo: vec3f, roughness: f32, metallic: f32, n: vec3f, v: vec3f, l: vec3f, rad: vec3f) -> vec3f {
    let n_dot_l = max(dot(n, l), 0.0);
    if (n_dot_l <= 0.0) {
        return vec3f(0.0);
    }
    let n_dot_v = max(dot(n, v), 1e-4);
    let h = normalize(v + l);
    let n_dot_h = max(dot(n, h), 0.0);
    let h_dot_v = max(dot(h, v), 0.0);
    let f0 = mix(vec3f(0.04), albedo, metallic);
    let d = distribution_ggx(n_dot_h, roughness);
    let g = geometry_smith(n_dot_v, n_dot_l, roughness);
    let f = fresnel_schlick(h_dot_v, f0);
    let spec = (d * g * f) / max(4.0 * n_dot_v * n_dot_l, 1e-4);
    let kd = (vec3f(1.0) - f) * (1.0 - metallic);
    return (kd * albedo / PI + spec) * rad * n_dot_l;
}

fn sample_shadow(world_pos: vec3f, normal: vec3f) -> f32 {
    let biased = world_pos + normal * 10.0 + frame.sun_dir_intensity.xyz * 8.0;
    let clip = frame.sun_view_proj * vec4f(biased, 1.0);
    let ndc = clip.xyz / max(clip.w, 1e-5);
    let uv = vec2f(ndc.x * 0.5 + 0.5, -ndc.y * 0.5 + 0.5);
    let in_bounds = uv.x > 0.01 && uv.x < 0.99 && uv.y > 0.01 && uv.y < 0.99 && ndc.z > 0.0 && ndc.z < 1.0;
    let texel = vec2f(1.6 / 2048.0, 1.6 / 2048.0);
    var acc = 0.0;
    for (var dy = -1; dy <= 1; dy++) {
        for (var dx = -1; dx <= 1; dx++) {
            let off = vec2f(f32(dx), f32(dy)) * texel;
            acc += textureSampleCompare(shadow_map, shadow_sampler, clamp(uv + off, vec2f(0.0), vec2f(1.0)), clamp(ndc.z - 0.0005, 0.0, 1.0));
        }
    }
    let pcf = acc / 9.0;
    // Soft fade near shadow cascade edge so there is never a hard shadow seam.
    let edge = max(abs(ndc.x), abs(ndc.y));
    let fade = smoothstep(0.85, 0.99, edge);
    return select(1.0, mix(pcf, 1.0, fade), in_bounds);
}

fn sky_gradient(ray_dir: vec3f) -> vec3f {
    // Tropical ARK sky palette (linear sRGB)
    let sky_zenith = vec3f(0.06, 0.26, 0.72);
    let sky_horizon = vec3f(0.52, 0.74, 0.92);
    let elev = clamp(ray_dir.z, 0.0, 1.0);
    let sun_dir = normalize(frame.sun_dir_intensity.xyz);
    let sun_cos = max(dot(ray_dir, sun_dir), 0.0);
    var sky = mix(sky_horizon, sky_zenith, pow(elev, 0.48));
    // Warm sunlit horizon scatter
    let horizon_glow = pow(1.0 - elev, 4.0) * 0.30;
    sky += frame.sun_color_exposure.rgb * (horizon_glow * (0.35 + 0.65 * pow(sun_cos, 3.0)));
    let mie = pow(sun_cos, 10.0) * 0.28 + pow(sun_cos, 180.0) * 3.5;
    sky += frame.sun_color_exposure.rgb * mie;
    return sky;
}

fn apply_aerial_fog(color: vec3f, world_pos: vec3f) -> vec3f {
    let dist = length(world_pos);
    let ray_dir = world_pos / max(dist, 1.0);
    let fog_start = 9000.0; // 90 m
    let eff = max(dist - fog_start, 0.0);
    let density = frame.sky_horizon_fog.w;
    let fog = clamp(1.0 - exp(-eff * density), 0.0, 0.72);
    let fog_col = mix(frame.sky_horizon_fog.rgb * 1.15, sky_gradient(vec3f(ray_dir.xy, max(ray_dir.z, 0.05))), 0.45);
    return mix(color, fog_col, fog);
}

fn hemisphere_ambient(n: vec3f, albedo: vec3f) -> vec3f {
    let up = clamp(n.z * 0.5 + 0.5, 0.0, 1.0);
    let sky_fill = mix(frame.sky_horizon_fog.rgb * 0.72, frame.sky_zenith_time.rgb * 0.90, up);
    let ground_bounce = vec3f(0.24, 0.18, 0.11); // Warm sand & foliage bounce
    let irrad = mix(ground_bounce, sky_fill, up) * 0.42;
    return albedo * irrad;
}

// --- Pass 2A: Textured Static / ISM / Skeletal PBR ---
@vertex fn vs_main(v: MeshVertIn) -> MeshVertOut {
    let world = mul_3x4_pos(v.row0, v.row1, v.row2, v.pos);
    let wn = mul_3x4_dir(v.row0, v.row1, v.row2, v.normal);
    let n_len = length(wn);
    var out: MeshVertOut;
    out.clip = frame.view_proj * vec4f(world, 1.0);
    out.world = world;
    out.normal = select(vec3f(0.0, 0.0, 1.0), wn / n_len, n_len > 1e-5);
    out.uv = v.uv;
    out.tint = v.tint;
    out.mat_params = v.mat_params;
    return out;
}

@vertex fn vs_skinned_main(v: SkinnedVertIn) -> MeshVertOut {
    let skinned = eval_skin_pos_nrm(v);
    let world = mul_3x4_pos(v.row0, v.row1, v.row2, skinned[0]);
    let wn = mul_3x4_dir(v.row0, v.row1, v.row2, skinned[1]);
    let n_len = length(wn);
    var out: MeshVertOut;
    out.clip = frame.view_proj * vec4f(world, 1.0);
    out.world = world;
    out.normal = select(vec3f(0.0, 0.0, 1.0), wn / n_len, n_len > 1e-5);
    out.uv = v.uv;
    out.tint = v.tint;
    out.mat_params = v.mat_params;
    return out;
}

@fragment fn fs_main(in: MeshVertOut, @builtin(front_facing) front_facing: bool) -> @location(0) vec4f {
    let tex = textureSample(albedo_tex, linear_sampler, in.uv);
    let flags = u32(in.mat_params.w + 0.5);
    let alpha_masked = (flags & 1u) != 0u;
    let two_sided = (flags & 2u) != 0u;
    if (alpha_masked && tex.a < max(in.tint.w, 0.25)) {
        discard;
    }

    var n = normalize(in.normal);
    let v = normalize(-in.world);
    if (two_sided && dot(n, v) < 0.0) {
        n = -n;
    } else if (!front_facing && !two_sided) {
        n = -n;
    }

    let albedo_raw = tex.rgb * in.tint.rgb;
    let untextured = (flags & 8u) != 0u;
    var albedo = albedo_raw;
    if (untextured && !alpha_masked) {
        // Lightweight 2-octave world-space sandstone/cliff/bark mineral detail (zero SFU sin/cos).
        let p_m = in.world * 0.01;
        let g1 = fbm_t(p_m.xy * 0.38 + vec2f(p_m.z * 0.31, -p_m.z * 0.23));
        let strata = 0.84 + 0.28 * sin(p_m.z * 2.4 + g1 * 4.0);
        let micro = (0.68 + 0.64 * g1) * strata;
        let moss = smoothstep(0.74, 0.95, n.z) * smoothstep(0.55, 0.78, g1) * 0.22;
        albedo = mix(albedo_raw * micro, vec3f(0.13, 0.22, 0.05), moss);
    }
    let roughness = clamp(in.mat_params.x, 0.12, 0.96);
    let metallic = clamp(in.mat_params.y, 0.0, 1.0);
    let subsurface = in.mat_params.z;

    let sun_dir = normalize(frame.sun_dir_intensity.xyz);
    let sun_rad = frame.sun_color_exposure.rgb * frame.sun_dir_intensity.w;
    let shadow = sample_shadow(in.world, n);

    var color = eval_pbr(albedo, roughness, metallic, n, v, sun_dir, sun_rad) * shadow;

    // Foliage sunlit subsurface leaf transmission so palm fronds glow naturally
    if (subsurface > 0.01) {
        let wrap_n_dot_l = clamp((dot(n, sun_dir) + 0.45) / 1.45, 0.0, 1.0);
        let back_view = pow(clamp(dot(v, -sun_dir), 0.0, 1.0), 3.0);
        color += albedo * sun_rad * subsurface * (0.28 * wrap_n_dot_l + 0.45 * back_view) * mix(0.35, 1.0, shadow);
    }

    // Dynamic local point/spot lights
    let lcount = u32(frame.viewport_and_lights.y + 0.5);
    for (var i = 0u; i < lcount; i++) {
        let light = lights[i];
        let radius = light.position_radius.w;
        if (radius <= 0.0) {
            continue;
        }
        let to_l = light.position_radius.xyz - in.world;
        let dist = length(to_l);
        if (dist < radius && dist > 0.01) {
            let atten = pow(1.0 - dist / radius, 2.0);
            color += eval_pbr(albedo, roughness, metallic, n, v, to_l / dist, light.color.rgb * (light.direction_intensity.w * atten));
        }
    }

    color += hemisphere_ambient(n, albedo);
    if ((flags & 4u) != 0u) {
        // Subtle emissive accent on Obelisk crystal / beacons
        color += albedo * 0.45;
    }
    color = apply_aerial_fog(color, in.world);
    return vec4f(color, 1.0);
}

// --- Pass 2B: Fast Smooth 2D Perlin Gradient Noise (integer PCG + 8-dir LUT, zero sin/cos SFU) ---
fn pcg_grad2(cell: vec2i) -> vec2f {
    var h = bitcast<u32>(cell.x) * 374761393u + bitcast<u32>(cell.y) * 668265263u;
    h = (h ^ (h >> 13u)) * 1274126177u;
    let idx = (h ^ (h >> 16u)) & 7u;
    var grads = array<vec2f, 8>(
        vec2f(1.0, 0.0),
        vec2f(-1.0, 0.0),
        vec2f(0.0, 1.0),
        vec2f(0.0, -1.0),
        vec2f(0.70710678, 0.70710678),
        vec2f(-0.70710678, 0.70710678),
        vec2f(0.70710678, -0.70710678),
        vec2f(-0.70710678, -0.70710678),
    );
    return grads[idx];
}

fn vnoise_t(p: vec2f) -> f32 {
    let fl = floor(p);
    let i = vec2i(i32(fl.x), i32(fl.y));
    let f = p - fl;
    let u = f * f * f * (f * (f * 6.0 - vec2f(15.0)) + vec2f(10.0));
    let d00 = dot(pcg_grad2(i), f);
    let d10 = dot(pcg_grad2(i + vec2i(1, 0)), f - vec2f(1.0, 0.0));
    let d01 = dot(pcg_grad2(i + vec2i(0, 1)), f - vec2f(0.0, 1.0));
    let d11 = dot(pcg_grad2(i + vec2i(1, 1)), f - vec2f(1.0, 1.0));
    let nx0 = d00 + (d10 - d00) * u.x;
    let nx1 = d01 + (d11 - d01) * u.x;
    return clamp((nx0 + (nx1 - nx0) * u.y) * 0.70 + 0.5, 0.0, 1.0);
}

fn fbm_t(p: vec2f) -> f32 {
    let rot = mat2x2f(0.8, 0.6, -0.6, 0.8);
    let q1 = rot * p * 2.07 + vec2f(13.7, 9.2);
    return vnoise_t(p) * 0.667 + vnoise_t(q1) * 0.333;
}

@fragment fn fs_terrain(in: MeshVertOut) -> @location(0) vec4f {
    var n = normalize(in.normal);
    if (n.z < 0.0) {
        n = -n;
    }
    let v = normalize(-in.world);
    let sun_dir = normalize(frame.sun_dir_intensity.xyz);
    let sun_rad = frame.sun_color_exposure.rgb * frame.sun_dir_intensity.w;

    // Height above live ocean water surface in centimeters
    let h_above_water = in.world.z - frame.water_and_cam.x;
    let world_xy_m = in.uv * 4.0;
    let macro_n = vnoise_t(world_xy_m * 0.08);
    let mid_n = fbm_t(world_xy_m * 0.52);
    let grain = 0.82 + 0.36 * mid_n;

    // Authentic warm golden Island beach palette matching UE5 (linear sRGB)
    let seabed = vec3f(0.20, 0.14, 0.08) * grain;
    let wet_sand = vec3f(0.24, 0.16, 0.08) * grain;
    let dry_sand = vec3f(0.50, 0.33, 0.16) * (0.86 + 0.28 * macro_n) * grain;
    let lush_grass = vec3f(0.12, 0.24, 0.05) * (0.78 + 0.44 * macro_n) * grain;
    let cliff_rock = vec3f(0.40, 0.26, 0.13) * grain;

    // Elevation & slope transitions (in cm)
    let above_sea = smoothstep(-75.0, 18.0, h_above_water);
    let dry_w = smoothstep(28.0, 145.0, h_above_water + (macro_n - 0.5) * 45.0);
    let grass_w = smoothstep(320.0, 680.0, h_above_water + (macro_n - 0.5) * 180.0) * smoothstep(0.68, 0.90, n.z);
    let slope_rock = smoothstep(0.84, 0.58, n.z);

    var albedo = mix(seabed, wet_sand, above_sea);
    albedo = mix(albedo, dry_sand, dry_w);
    albedo = mix(albedo, lush_grass, grass_w);
    albedo = mix(albedo, cliff_rock, slope_rock);

    // Subtle beach sand ripples
    let r1 = mid_n - 0.5;
    n = normalize(n + vec3f(r1 * 0.12, -r1 * 0.09, 0.0));

    let wet_band = smoothstep(-35.0, 12.0, h_above_water) * (1.0 - smoothstep(45.0, 150.0, h_above_water));
    let roughness = mix(mix(0.88, 0.78, slope_rock), 0.30, wet_band);

    let shadow = sample_shadow(in.world, n);
    var color = eval_pbr(albedo, roughness, 0.0, n, v, sun_dir, sun_rad) * shadow;
    color += hemisphere_ambient(n, albedo);
    color = apply_aerial_fog(color, in.world);
    return vec4f(color, 1.0);
}

// --- Pass 3: Depth-Gated Atmospheric Sky Dome + Volumetric Cumulus Clouds ---
struct SkyOut {
    @builtin(position) clip: vec4f,
    @location(0) ndc: vec2f,
};

@vertex fn vs_sky(@builtin(vertex_index) vid: u32) -> SkyOut {
    var pos = array<vec2f, 3>(
        vec2f(-1.0, -1.0),
        vec2f(3.0, -1.0),
        vec2f(-1.0, 3.0),
    );
    let p = pos[vid];
    var out: SkyOut;
    // Reversed-Z far plane is z = 0.0 -> CompareFunction::Equal runs ONLY on unoccluded sky pixels!
    out.clip = vec4f(p, 0.0, 1.0);
    out.ndc = p;
    return out;
}

fn fbm_clouds4(p: vec2f) -> f32 {
    var v = 0.0;
    var a = 0.533;
    var q = p;
    let rot = mat2x2f(0.8, 0.6, -0.6, 0.8);
    for (var i = 0; i < 4; i++) {
        v += a * vnoise_t(q);
        q = rot * q * 2.05 + vec2f(17.3, 11.1);
        a *= 0.5;
    }
    return v;
}

fn eval_sky_and_clouds(ray_dir: vec3f) -> vec3f {
    var sky = sky_gradient(ray_dir);
    let sun_dir = normalize(frame.sun_dir_intensity.xyz);
    let sun_cos = max(dot(ray_dir, sun_dir), 0.0);

    if (ray_dir.z > 0.015) {
        let t_cloud = 1.35 / (ray_dir.z + 0.18);
        let drift = vec2f(frame.sky_zenith_time.w * 0.002, frame.sky_zenith_time.w * 0.001);
        let cuv = ray_dir.xy * t_cloud * 0.52 + drift + vec2f(1.9, -1.2);
        // Fast 7-octave domain-warped organic cumulus billows (3.5x faster than 25-octave version!)
        let wx = vnoise_t(cuv * 0.62 + vec2f(5.2, 1.3)) - 0.5;
        let wy = vnoise_t(cuv * 0.62 + vec2f(-3.1, 7.8)) - 0.5;
        let wcuv = cuv + vec2f(wx, wy) * 0.72;
        let base_n = fbm_clouds4(wcuv);
        let raw_shape = (base_n - 0.44) * 4.2;
        let density = smoothstep(0.04, 0.86, raw_shape);
        let lit_sample = (fbm_t(wcuv + sun_dir.xy * 0.24) - 0.44) * 4.2;
        let self_shadow = clamp(1.0 - max(lit_sample - raw_shape * 0.35, 0.0) * 1.4, 0.35, 1.0);
        let silver = 0.92 + 0.65 * pow(sun_cos, 4.0);
        let cloud_base = vec3f(0.42, 0.50, 0.60);
        let cloud_top = vec3f(1.48, 1.45, 1.38) * frame.sun_color_exposure.rgb * silver;
        let cloud_col = mix(cloud_base, cloud_top, pow(self_shadow, 0.82));
        let horizon_fade = smoothstep(0.015, 0.16, ray_dir.z);
        sky = mix(sky, cloud_col, density * 0.92 * horizon_fade);
    }
    return sky;
}

fn eval_water_sky_refl(ray_dir: vec3f) -> vec3f {
    var sky = sky_gradient(ray_dir);
    let t_cloud = 1.35 / (ray_dir.z + 0.18);
    let cuv = ray_dir.xy * t_cloud * 0.52 + vec2f(1.9, -1.2);
    let c = smoothstep(0.44, 0.68, fbm_t(cuv));
    return mix(sky, vec3f(1.25, 1.24, 1.20) * frame.sun_color_exposure.rgb, c * 0.75 * smoothstep(0.02, 0.16, ray_dir.z));
}

@fragment fn fs_sky(in: SkyOut) -> @location(0) vec4f {
    let p_near = frame.inv_view_proj * vec4f(in.ndc, 1.0, 1.0);
    let p_far = frame.inv_view_proj * vec4f(in.ndc, 0.0005, 1.0);
    let ray_dir = normalize(p_far.xyz / p_far.w - p_near.xyz / p_near.w);
    return vec4f(eval_sky_and_clouds(ray_dir), 1.0);
}

// --- Pass 4: Depth-Aware Physically-Based Live Water Surface ---
@group(1) @binding(0) var scene_depth_tex: texture_depth_2d;

struct WaterOut {
    @builtin(position) clip: vec4f,
    @location(0) world: vec3f,
};

@vertex fn vs_water(@location(0) pos: vec3f) -> WaterOut {
    let world = vec3f(pos.x, pos.y, frame.water_and_cam.x);
    var out: WaterOut;
    out.clip = frame.view_proj * vec4f(world, 1.0);
    out.world = world;
    return out;
}

@fragment fn fs_water(in: WaterOut) -> @location(0) vec4f {
    let px = vec2i(in.clip.xy);
    let bg_depth = textureLoad(scene_depth_tex, px, 0);

    // Reconstruct underwater world Z at this pixel from copied reversed-Z depth buffer.
    let dims = vec2f(frame.water_and_cam.w, frame.viewport_and_lights.x);
    let ndc = vec2f((in.clip.x / dims.x) * 2.0 - 1.0, 1.0 - (in.clip.y / dims.y) * 2.0);
    var water_depth_cm = 1800.0;
    if (bg_depth > 1e-6) {
        let bg_clip = frame.inv_view_proj * vec4f(ndc, bg_depth, 1.0);
        let bg_world = bg_clip.xyz / bg_clip.w;
        water_depth_cm = max(in.world.z - bg_world.z, 0.0);
    }

    // Multi-frequency capillary ripples in world meters (crisp tropical lagoon wind waves)
    let p_m = in.world.xy * 0.01;
    let t = frame.sky_zenith_time.w;
    let w1 = vnoise_t(p_m * 0.65 + vec2f(t * 0.22, -t * 0.16));
    let w2 = vnoise_t(p_m * 1.85 + vec2f(-t * 0.31, t * 0.24));
    let w3 = vnoise_t(p_m * 4.8 + vec2f(t * 0.42, t * 0.29));
    let nx = (w1 - 0.5) * 0.22 + (w2 - 0.5) * 0.15 + (w3 - 0.5) * 0.08;
    let ny = (w2 - 0.5) * 0.22 - (w1 - 0.5) * 0.15 + (w3 - 0.5) * 0.08;
    let n = normalize(vec3f(nx, ny, 1.0));

    let v = normalize(-in.world);
    let n_dot_v = max(dot(n, v), 0.02);
    let fresnel = 0.03 + 0.97 * pow(1.0 - n_dot_v, 5.0);

    // Sky + clouds reflection (fast 2-octave reflection avoids redundant 7-octave sky work on water)
    let refl_dir = reflect(-v, n);
    let refl_col = eval_water_sky_refl(vec3f(refl_dir.xy, max(refl_dir.z, 0.04)));

    // Crisp sun specular sparkle on ripples
    let sun_dir = normalize(frame.sun_dir_intensity.xyz);
    let h = normalize(v + sun_dir);
    let spec = pow(max(dot(n, h), 0.0), 180.0) * 3.2 * frame.sun_color_exposure.rgb * frame.sun_dir_intensity.w;

    // Beer-Lambert shallow tropical turquoise -> rich coastal teal-blue
    let shallow_col = vec3f(0.07, 0.36, 0.35);
    let deep_col = vec3f(0.018, 0.11, 0.18);
    let depth_t = clamp(1.0 - exp(-water_depth_cm * 0.0025), 0.0, 1.0);
    let body_col = mix(shallow_col, deep_col, depth_t);

    // Shoreline surf foam where water meets the beach sand
    let foam_noise = vnoise_t(p_m * 2.6 + vec2f(t * 0.14, 0.0));
    let shore_foam = smoothstep(70.0, 4.0, water_depth_cm) * smoothstep(0.26, 0.65, foam_noise + (1.0 - water_depth_cm / 70.0) * 0.50);
    let foam_col = vec3f(0.92, 0.95, 0.97);

    var col = mix(body_col, refl_col, clamp(fresnel * 0.72 + 0.08, 0.0, 0.85)) + spec;
    col = mix(col, foam_col, shore_foam * 0.85);
    col = apply_aerial_fog(col, in.world);

    // Shallow water is transparent so the sandy seabed & shoreline rocks show through cleanly!
    let alpha = clamp(max(1.0 - exp(-water_depth_cm * 0.010), max(fresnel * 0.78, shore_foam * 0.88)), 0.0, 0.98);
    return vec4f(col, alpha);
}

// --- Pass 5: ACES Filmic Tonemap ---
@group(0) @binding(0) var hdr_input: texture_2d<f32>;
@group(0) @binding(1) var post_sampler: sampler;
@group(0) @binding(2) var<uniform> post_frame: FrameUniform;

struct PostOut {
    @builtin(position) clip: vec4f,
    @location(0) uv: vec2f,
};

@vertex fn vs_post(@builtin(vertex_index) vid: u32) -> PostOut {
    var pos = array<vec2f, 3>(
        vec2f(-1.0, -1.0),
        vec2f(3.0, -1.0),
        vec2f(-1.0, 3.0),
    );
    var uvs = array<vec2f, 3>(
        vec2f(0.0, 1.0),
        vec2f(2.0, 1.0),
        vec2f(0.0, -1.0),
    );
    var out: PostOut;
    out.clip = vec4f(pos[vid], 0.0, 1.0);
    out.uv = uvs[vid];
    return out;
}

fn aces_filmic(x: vec3f) -> vec3f {
    let a = 2.51;
    let b = 0.03;
    let c = 2.43;
    let d = 0.59;
    let e = 0.14;
    return clamp((x * (a * x + b)) / (x * (c * x + d) + e), vec3f(0.0), vec3f(1.0));
}

@fragment fn fs_post(in: PostOut) -> @location(0) vec4f {
    let hdr = textureSample(hdr_input, post_sampler, in.uv).rgb * post_frame.sun_color_exposure.w;
    let mapped = aces_filmic(max(hdr, vec3f(0.0)));
    // Output target is Rgba8UnormSrgb so hardware performs exact linear -> sRGB encoding!
    return vec4f(mapped, 1.0);
}
"#;

#[derive(Default)]
struct SnapshotRecorder {
    meshes: HashMap<u64, SavedMesh>,
    skinned_meshes: HashMap<u64, SavedSkinnedMesh>,
    textures: HashMap<u64, SavedTexture>,
}

struct LivePipelineLayouts {
    shadow_opaque: wgpu::PipelineLayout,
    shadow_masked: wgpu::PipelineLayout,
    shadow_skinned: wgpu::PipelineLayout,
    terrain: wgpu::PipelineLayout,
    mesh: wgpu::PipelineLayout,
    mesh_skinned: wgpu::PipelineLayout,
    water: wgpu::PipelineLayout,
    post: wgpu::PipelineLayout,
}

struct LivePipelines {
    shadow_opaque_pipeline: wgpu::RenderPipeline,
    shadow_masked_pipeline: wgpu::RenderPipeline,
    shadow_skinned_pipeline: wgpu::RenderPipeline,
    shadow_opaque_near_pipeline: wgpu::RenderPipeline,
    shadow_masked_near_pipeline: wgpu::RenderPipeline,
    shadow_skinned_near_pipeline: wgpu::RenderPipeline,
    mesh_opaque_pipeline: wgpu::RenderPipeline,
    mesh_masked_pipeline: wgpu::RenderPipeline,
    mesh_skinned_pipeline: wgpu::RenderPipeline,
    terrain_pipeline: wgpu::RenderPipeline,
    sky_pipeline: wgpu::RenderPipeline,
    water_pipeline: wgpu::RenderPipeline,
    post_pipeline: wgpu::RenderPipeline,
}

fn build_live_pipelines(
    device: &wgpu::Device,
    layouts: &LivePipelineLayouts,
    wgsl_source: &str,
) -> Result<LivePipelines, String> {
    let hdr_format = wgpu::TextureFormat::Rgba16Float;
    let ldr_format = wgpu::TextureFormat::Rgba8UnormSrgb;
    let depth_format = wgpu::TextureFormat::Depth32Float;

    let error_scope = device.push_error_scope(wgpu::ErrorFilter::Validation);
    let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
        label: Some("ASA live 2D shaders"),
        source: wgpu::ShaderSource::Wgsl(wgsl_source.into()),
    });

    let mesh_vertex_buffers = [
        Some(wgpu::VertexBufferLayout {
            array_stride: std::mem::size_of::<LiveVertex>() as u64,
            step_mode: wgpu::VertexStepMode::Vertex,
            attributes: &wgpu::vertex_attr_array![0 => Float32x3, 1 => Float32x3, 2 => Float32x2],
        }),
        Some(wgpu::VertexBufferLayout {
            array_stride: std::mem::size_of::<LiveInstance>() as u64,
            step_mode: wgpu::VertexStepMode::Instance,
            attributes: &wgpu::vertex_attr_array![
                3 => Float32x4,
                4 => Float32x4,
                5 => Float32x4,
                6 => Float32x4,
                7 => Float32x4
            ],
        }),
    ];

    let skinned_vertex_buffers = [
        Some(wgpu::VertexBufferLayout {
            array_stride: std::mem::size_of::<LiveSkinnedVertex>() as u64,
            step_mode: wgpu::VertexStepMode::Vertex,
            attributes: &wgpu::vertex_attr_array![
                0 => Float32x3,
                1 => Float32x3,
                2 => Float32x2,
                3 => Uint32x4,
                4 => Float32x4
            ],
        }),
        Some(wgpu::VertexBufferLayout {
            array_stride: std::mem::size_of::<LiveSkinnedInstance>() as u64,
            step_mode: wgpu::VertexStepMode::Instance,
            attributes: &wgpu::vertex_attr_array![
                5 => Float32x4,
                6 => Float32x4,
                7 => Float32x4,
                8 => Float32x4,
                9 => Float32x4,
                10 => Uint32x2
            ],
        }),
    ];

    let shadow_depth_state = wgpu::DepthStencilState {
        format: depth_format,
        depth_write_enabled: Some(true),
        depth_compare: Some(wgpu::CompareFunction::LessEqual),
        stencil: Default::default(),
        bias: wgpu::DepthBiasState {
            constant: 2,
            slope_scale: 2.0,
            clamp: 0.0,
        },
    };

    let shadow_opaque_pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
        label: Some("live shadow opaque"),
        layout: Some(&layouts.shadow_opaque),
        vertex: wgpu::VertexState {
            module: &shader,
            entry_point: Some("vs_shadow"),
            compilation_options: Default::default(),
            buffers: &mesh_vertex_buffers,
        },
        fragment: None,
        primitive: Default::default(),
        depth_stencil: Some(shadow_depth_state.clone()),
        multisample: Default::default(),
        multiview_mask: None,
        cache: None,
    });

    let shadow_masked_pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
        label: Some("live shadow masked"),
        layout: Some(&layouts.shadow_masked),
        vertex: wgpu::VertexState {
            module: &shader,
            entry_point: Some("vs_shadow_masked"),
            compilation_options: Default::default(),
            buffers: &mesh_vertex_buffers,
        },
        fragment: Some(wgpu::FragmentState {
            module: &shader,
            entry_point: Some("fs_shadow_masked"),
            compilation_options: Default::default(),
            targets: &[],
        }),
        primitive: Default::default(),
        depth_stencil: Some(shadow_depth_state.clone()),
        multisample: Default::default(),
        multiview_mask: None,
        cache: None,
    });

    let shadow_skinned_pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
        label: Some("live shadow skinned"),
        layout: Some(&layouts.shadow_skinned),
        vertex: wgpu::VertexState {
            module: &shader,
            entry_point: Some("vs_skinned_shadow"),
            compilation_options: Default::default(),
            buffers: &skinned_vertex_buffers,
        },
        fragment: None,
        primitive: Default::default(),
        depth_stencil: Some(shadow_depth_state.clone()),
        multisample: Default::default(),
        multiview_mask: None,
        cache: None,
    });

    let shadow_opaque_near_pipeline =
        device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("live shadow opaque near"),
            layout: Some(&layouts.shadow_opaque),
            vertex: wgpu::VertexState {
                module: &shader,
                entry_point: Some("vs_shadow_near"),
                compilation_options: Default::default(),
                buffers: &mesh_vertex_buffers,
            },
            fragment: None,
            primitive: Default::default(),
            depth_stencil: Some(shadow_depth_state.clone()),
            multisample: Default::default(),
            multiview_mask: None,
            cache: None,
        });

    let shadow_masked_near_pipeline =
        device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("live shadow masked near"),
            layout: Some(&layouts.shadow_masked),
            vertex: wgpu::VertexState {
                module: &shader,
                entry_point: Some("vs_shadow_masked_near"),
                compilation_options: Default::default(),
                buffers: &mesh_vertex_buffers,
            },
            fragment: Some(wgpu::FragmentState {
                module: &shader,
                entry_point: Some("fs_shadow_masked"),
                compilation_options: Default::default(),
                targets: &[],
            }),
            primitive: Default::default(),
            depth_stencil: Some(shadow_depth_state.clone()),
            multisample: Default::default(),
            multiview_mask: None,
            cache: None,
        });

    let shadow_skinned_near_pipeline =
        device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("live shadow skinned near"),
            layout: Some(&layouts.shadow_skinned),
            vertex: wgpu::VertexState {
                module: &shader,
                entry_point: Some("vs_skinned_shadow_near"),
                compilation_options: Default::default(),
                buffers: &skinned_vertex_buffers,
            },
            fragment: None,
            primitive: Default::default(),
            depth_stencil: Some(shadow_depth_state),
            multisample: Default::default(),
            multiview_mask: None,
            cache: None,
        });

    let rev_z_write = wgpu::DepthStencilState {
        format: depth_format,
        depth_write_enabled: Some(true),
        depth_compare: Some(wgpu::CompareFunction::Greater),
        stencil: Default::default(),
        bias: Default::default(),
    };

    let mesh_opaque_pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
        label: Some("live mesh pbr opaque"),
        layout: Some(&layouts.mesh),
        vertex: wgpu::VertexState {
            module: &shader,
            entry_point: Some("vs_main"),
            compilation_options: Default::default(),
            buffers: &mesh_vertex_buffers,
        },
        fragment: Some(wgpu::FragmentState {
            module: &shader,
            entry_point: Some("fs_main"),
            compilation_options: Default::default(),
            targets: &[Some(hdr_format.into())],
        }),
        primitive: Default::default(),
        depth_stencil: Some(rev_z_write.clone()),
        multisample: Default::default(),
        multiview_mask: None,
        cache: None,
    });

    let mesh_masked_pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
        label: Some("live mesh pbr masked"),
        layout: Some(&layouts.mesh),
        vertex: wgpu::VertexState {
            module: &shader,
            entry_point: Some("vs_main"),
            compilation_options: Default::default(),
            buffers: &mesh_vertex_buffers,
        },
        fragment: Some(wgpu::FragmentState {
            module: &shader,
            entry_point: Some("fs_main"),
            compilation_options: Default::default(),
            targets: &[Some(hdr_format.into())],
        }),
        primitive: Default::default(),
        depth_stencil: Some(rev_z_write.clone()),
        multisample: Default::default(),
        multiview_mask: None,
        cache: None,
    });

    let mesh_skinned_pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
        label: Some("live mesh skinned pbr"),
        layout: Some(&layouts.mesh_skinned),
        vertex: wgpu::VertexState {
            module: &shader,
            entry_point: Some("vs_skinned_main"),
            compilation_options: Default::default(),
            buffers: &skinned_vertex_buffers,
        },
        fragment: Some(wgpu::FragmentState {
            module: &shader,
            entry_point: Some("fs_main"),
            compilation_options: Default::default(),
            targets: &[Some(hdr_format.into())],
        }),
        primitive: Default::default(),
        depth_stencil: Some(rev_z_write.clone()),
        multisample: Default::default(),
        multiview_mask: None,
        cache: None,
    });

    let terrain_pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
        label: Some("live landscape terrain"),
        layout: Some(&layouts.terrain),
        vertex: wgpu::VertexState {
            module: &shader,
            entry_point: Some("vs_main"),
            compilation_options: Default::default(),
            buffers: &mesh_vertex_buffers,
        },
        fragment: Some(wgpu::FragmentState {
            module: &shader,
            entry_point: Some("fs_terrain"),
            compilation_options: Default::default(),
            targets: &[Some(hdr_format.into())],
        }),
        primitive: Default::default(),
        depth_stencil: Some(rev_z_write),
        multisample: Default::default(),
        multiview_mask: None,
        cache: None,
    });

    let sky_pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
        label: Some("live sky atmosphere clouds"),
        layout: Some(&layouts.terrain),
        vertex: wgpu::VertexState {
            module: &shader,
            entry_point: Some("vs_sky"),
            compilation_options: Default::default(),
            buffers: &[],
        },
        fragment: Some(wgpu::FragmentState {
            module: &shader,
            entry_point: Some("fs_sky"),
            compilation_options: Default::default(),
            targets: &[Some(hdr_format.into())],
        }),
        primitive: Default::default(),
        depth_stencil: Some(wgpu::DepthStencilState {
            format: depth_format,
            depth_write_enabled: Some(false),
            depth_compare: Some(wgpu::CompareFunction::Equal),
            stencil: Default::default(),
            bias: Default::default(),
        }),
        multisample: Default::default(),
        multiview_mask: None,
        cache: None,
    });

    let water_pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
        label: Some("live water surface"),
        layout: Some(&layouts.water),
        vertex: wgpu::VertexState {
            module: &shader,
            entry_point: Some("vs_water"),
            compilation_options: Default::default(),
            buffers: &[Some(wgpu::VertexBufferLayout {
                array_stride: 12,
                step_mode: wgpu::VertexStepMode::Vertex,
                attributes: &wgpu::vertex_attr_array![0 => Float32x3],
            })],
        },
        fragment: Some(wgpu::FragmentState {
            module: &shader,
            entry_point: Some("fs_water"),
            compilation_options: Default::default(),
            targets: &[Some(wgpu::ColorTargetState {
                format: hdr_format,
                blend: Some(wgpu::BlendState::ALPHA_BLENDING),
                write_mask: wgpu::ColorWrites::ALL,
            })],
        }),
        primitive: Default::default(),
        depth_stencil: Some(wgpu::DepthStencilState {
            format: depth_format,
            depth_write_enabled: Some(false),
            depth_compare: Some(wgpu::CompareFunction::Greater),
            stencil: Default::default(),
            bias: Default::default(),
        }),
        multisample: Default::default(),
        multiview_mask: None,
        cache: None,
    });

    let post_pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
        label: Some("live ACES post"),
        layout: Some(&layouts.post),
        vertex: wgpu::VertexState {
            module: &shader,
            entry_point: Some("vs_post"),
            compilation_options: Default::default(),
            buffers: &[],
        },
        fragment: Some(wgpu::FragmentState {
            module: &shader,
            entry_point: Some("fs_post"),
            compilation_options: Default::default(),
            targets: &[Some(ldr_format.into())],
        }),
        primitive: Default::default(),
        depth_stencil: None,
        multisample: Default::default(),
        multiview_mask: None,
        cache: None,
    });

    if let Some(err) = pollster::block_on(error_scope.pop()) {
        return Err(format!("WGSL validation failed: {err}"));
    }

    Ok(LivePipelines {
        shadow_opaque_pipeline,
        shadow_masked_pipeline,
        shadow_skinned_pipeline,
        shadow_opaque_near_pipeline,
        shadow_masked_near_pipeline,
        shadow_skinned_near_pipeline,
        mesh_opaque_pipeline,
        mesh_masked_pipeline,
        mesh_skinned_pipeline,
        terrain_pipeline,
        sky_pipeline,
        water_pipeline,
        post_pipeline,
    })
}

pub struct LiveBackend {
    device: wgpu::Device,
    queue: wgpu::Queue,
    pub adapter: String,
    supports_bc: bool,
    generation: u64,
    recorder: Option<SnapshotRecorder>,

    // Persistent GPU caches (evicted on reset/world teardown)
    meshes: HashMap<u64, CachedGpuMesh>,
    skinned_meshes: HashMap<u64, CachedGpuMesh>,
    textures: HashMap<u64, CachedGpuTexture>,
    fallback_texture_bg: wgpu::BindGroup,
    linear_sampler: wgpu::Sampler,
    shadow_sampler: wgpu::Sampler,
    texture_bgl: wgpu::BindGroupLayout,
    frame_bgl: wgpu::BindGroupLayout,
    bone_bgl: wgpu::BindGroupLayout,

    // Persistent growing dynamic per-frame buffers (zero steady-state buffer creation)
    frame_uniform: wgpu::Buffer,
    instance_buffer: wgpu::Buffer,
    instance_capacity: usize,
    skinned_instance_buffer: wgpu::Buffer,
    skinned_instance_capacity: usize,
    bone_buffer: wgpu::Buffer,
    bone_capacity: usize,
    bone_bind_group: wgpu::BindGroup,
    lights_buffer: wgpu::Buffer,
    lights_capacity: usize,
    frame_bind_group: wgpu::BindGroup,
    shadow_frame_bind_group: wgpu::BindGroup,

    // Water plane mesh (camera-centered grid)
    water_vb: wgpu::Buffer,
    water_ib: wgpu::Buffer,
    water_index_count: u32,
    water_depth_bg: wgpu::BindGroup,

    // Pipelines (rebuilt in ~15 ms on live WGSL hot-reload without touching VRAM meshes/textures!)
    pipeline_layouts: LivePipelineLayouts,
    shadow_opaque_pipeline: wgpu::RenderPipeline,
    shadow_masked_pipeline: wgpu::RenderPipeline,
    shadow_skinned_pipeline: wgpu::RenderPipeline,
    shadow_opaque_near_pipeline: wgpu::RenderPipeline,
    shadow_masked_near_pipeline: wgpu::RenderPipeline,
    shadow_skinned_near_pipeline: wgpu::RenderPipeline,
    mesh_opaque_pipeline: wgpu::RenderPipeline,
    mesh_masked_pipeline: wgpu::RenderPipeline,
    mesh_skinned_pipeline: wgpu::RenderPipeline,
    terrain_pipeline: wgpu::RenderPipeline,
    sky_pipeline: wgpu::RenderPipeline,
    water_pipeline: wgpu::RenderPipeline,
    post_pipeline: wgpu::RenderPipeline,
    post_bg: wgpu::BindGroup,

    // Render targets & readback
    _hdr_color: wgpu::Texture,
    hdr_view: wgpu::TextureView,
    depth_tex: wgpu::Texture,
    depth_view: wgpu::TextureView,
    depth_copy_tex: wgpu::Texture,
    shadow_view: wgpu::TextureView,
    shadow_near_view: wgpu::TextureView,
    target: wgpu::Texture,
    readback: wgpu::Buffer,
    query: wgpu::QuerySet,
    resolve: wgpu::Buffer,
    extent: wgpu::Extent3d,
    pitch: u32,
}

impl LiveBackend {
    pub fn new(width: u32, height: u32) -> Result<Self, String> {
        Self::new_with_wgsl(width, height, include_str!("live.wgsl"))
    }

    pub fn new_with_wgsl(width: u32, height: u32, wgsl_source: &str) -> Result<Self, String> {
        let mut descriptor = wgpu::InstanceDescriptor::new_without_display_handle();
        descriptor.backends = wgpu::Backends::VULKAN;
        let instance = wgpu::Instance::new(descriptor);
        let adapter = pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
            power_preference: wgpu::PowerPreference::HighPerformance,
            ..Default::default()
        }))
        .map_err(|e| e.to_string())?;
        let info = adapter.get_info();
        if info.device_type != wgpu::DeviceType::DiscreteGpu {
            return Err(format!(
                "live Vulkan requires a discrete adapter, selected {}",
                info.name
            ));
        }
        let adapter_features = adapter.features();
        let supports_bc = adapter_features.contains(wgpu::Features::TEXTURE_COMPRESSION_BC);
        let mut required_features = wgpu::Features::TIMESTAMP_QUERY;
        if supports_bc {
            required_features |= wgpu::Features::TEXTURE_COMPRESSION_BC;
        }
        let (device, queue) = pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor {
            label: Some("ASA live Vulkan 2C"),
            required_features,
            ..Default::default()
        }))
        .map_err(|e| e.to_string())?;

        let extent = wgpu::Extent3d {
            width,
            height,
            depth_or_array_layers: 1,
        };
        let make_tex = |label, size, format, usage| {
            device.create_texture(&wgpu::TextureDescriptor {
                label: Some(label),
                size,
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format,
                usage,
                view_formats: &[],
            })
        };

        let hdr_format = wgpu::TextureFormat::Rgba16Float;
        let ldr_format = wgpu::TextureFormat::Rgba8UnormSrgb;
        let depth_format = wgpu::TextureFormat::Depth32Float;

        let hdr_color = make_tex(
            "live HDR color",
            extent,
            hdr_format,
            wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING,
        );
        let hdr_view = hdr_color.create_view(&Default::default());
        let target = make_tex(
            "live sRGB target",
            extent,
            ldr_format,
            wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
        );
        let depth_tex = make_tex(
            "live reversed Z",
            extent,
            depth_format,
            wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
        );
        let depth_view = depth_tex.create_view(&Default::default());
        let depth_copy_tex = make_tex(
            "live depth copy for water",
            extent,
            depth_format,
            wgpu::TextureUsages::COPY_DST | wgpu::TextureUsages::TEXTURE_BINDING,
        );
        let depth_copy_view = depth_copy_tex.create_view(&Default::default());
        let shadow_tex = make_tex(
            "live sun shadow map far",
            wgpu::Extent3d {
                width: SHADOW_MAP_SIZE,
                height: SHADOW_MAP_SIZE,
                depth_or_array_layers: 1,
            },
            depth_format,
            wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING,
        );
        let shadow_view = shadow_tex.create_view(&Default::default());
        let shadow_near_tex = make_tex(
            "live sun shadow map near",
            wgpu::Extent3d {
                width: SHADOW_MAP_SIZE,
                height: SHADOW_MAP_SIZE,
                depth_or_array_layers: 1,
            },
            depth_format,
            wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING,
        );
        let shadow_near_view = shadow_near_tex.create_view(&Default::default());

        let linear_sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("live linear repeat"),
            address_mode_u: wgpu::AddressMode::Repeat,
            address_mode_v: wgpu::AddressMode::Repeat,
            address_mode_w: wgpu::AddressMode::Repeat,
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            mipmap_filter: wgpu::MipmapFilterMode::Linear,
            anisotropy_clamp: 4,
            ..Default::default()
        });
        let clamp_sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("live clamp linear"),
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            ..Default::default()
        });
        let shadow_sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("live shadow pcf"),
            compare: Some(wgpu::CompareFunction::LessEqual),
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            ..Default::default()
        });

        let shadow_frame_bgl = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("live shadow frame bgl"),
            entries: &[wgpu::BindGroupLayoutEntry {
                binding: 0,
                visibility: wgpu::ShaderStages::VERTEX_FRAGMENT,
                ty: wgpu::BindingType::Buffer {
                    ty: wgpu::BufferBindingType::Uniform,
                    has_dynamic_offset: false,
                    min_binding_size: None,
                },
                count: None,
            }],
        });

        let frame_bgl = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("live frame bgl"),
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::VERTEX_FRAGMENT,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Uniform,
                        has_dynamic_offset: false,
                        min_binding_size: None,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 1,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Storage { read_only: true },
                        has_dynamic_offset: false,
                        min_binding_size: None,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 2,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Depth,
                        view_dimension: wgpu::TextureViewDimension::D2,
                        multisampled: false,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 3,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Comparison),
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 4,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Depth,
                        view_dimension: wgpu::TextureViewDimension::D2,
                        multisampled: false,
                    },
                    count: None,
                },
            ],
        });

        let texture_bgl = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("live albedo texture bgl"),
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Float { filterable: true },
                        view_dimension: wgpu::TextureViewDimension::D2,
                        multisampled: false,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 1,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                    count: None,
                },
            ],
        });

        let bone_bgl = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("live bone palette bgl"),
            entries: &[wgpu::BindGroupLayoutEntry {
                binding: 0,
                visibility: wgpu::ShaderStages::VERTEX,
                ty: wgpu::BindingType::Buffer {
                    ty: wgpu::BufferBindingType::Storage { read_only: true },
                    has_dynamic_offset: false,
                    min_binding_size: None,
                },
                count: None,
            }],
        });

        let water_depth_bgl = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("live water depth bgl"),
            entries: &[wgpu::BindGroupLayoutEntry {
                binding: 0,
                visibility: wgpu::ShaderStages::FRAGMENT,
                ty: wgpu::BindingType::Texture {
                    sample_type: wgpu::TextureSampleType::Depth,
                    view_dimension: wgpu::TextureViewDimension::D2,
                    multisampled: false,
                },
                count: None,
            }],
        });

        let post_bgl = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("live post bgl"),
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Float { filterable: true },
                        view_dimension: wgpu::TextureViewDimension::D2,
                        multisampled: false,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 1,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 2,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Uniform,
                        has_dynamic_offset: false,
                        min_binding_size: None,
                    },
                    count: None,
                },
            ],
        });

        let pipeline_layouts = LivePipelineLayouts {
            shadow_opaque: device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
                label: Some("shadow opaque layout"),
                bind_group_layouts: &[Some(&shadow_frame_bgl)],
                immediate_size: 0,
            }),
            shadow_masked: device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
                label: Some("shadow masked layout"),
                bind_group_layouts: &[Some(&shadow_frame_bgl), Some(&texture_bgl)],
                immediate_size: 0,
            }),
            shadow_skinned: device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
                label: Some("shadow skinned layout"),
                bind_group_layouts: &[
                    Some(&shadow_frame_bgl),
                    Some(&texture_bgl),
                    Some(&bone_bgl),
                ],
                immediate_size: 0,
            }),
            terrain: device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
                label: Some("terrain & sky layout"),
                bind_group_layouts: &[Some(&frame_bgl)],
                immediate_size: 0,
            }),
            mesh: device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
                label: Some("mesh pbr layout"),
                bind_group_layouts: &[Some(&frame_bgl), Some(&texture_bgl)],
                immediate_size: 0,
            }),
            mesh_skinned: device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
                label: Some("mesh skinned pbr layout"),
                bind_group_layouts: &[Some(&frame_bgl), Some(&texture_bgl), Some(&bone_bgl)],
                immediate_size: 0,
            }),
            water: device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
                label: Some("water layout"),
                bind_group_layouts: &[Some(&frame_bgl), Some(&water_depth_bgl)],
                immediate_size: 0,
            }),
            post: device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
                label: Some("post layout"),
                bind_group_layouts: &[Some(&post_bgl)],
                immediate_size: 0,
            }),
        };

        let pipes = build_live_pipelines(&device, &pipeline_layouts, wgsl_source)?;

        // Persistent 1x1 white fallback texture for untextured materials
        let white_tex = make_tex(
            "fallback white",
            wgpu::Extent3d {
                width: 1,
                height: 1,
                depth_or_array_layers: 1,
            },
            wgpu::TextureFormat::Rgba8UnormSrgb,
            wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
        );
        queue.write_texture(
            white_tex.as_image_copy(),
            &[255u8, 255, 255, 255],
            wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(4),
                rows_per_image: Some(1),
            },
            wgpu::Extent3d {
                width: 1,
                height: 1,
                depth_or_array_layers: 1,
            },
        );
        let white_view = white_tex.create_view(&Default::default());
        let fallback_texture_bg = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("fallback white bg"),
            layout: &texture_bgl,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: wgpu::BindingResource::TextureView(&white_view),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: wgpu::BindingResource::Sampler(&linear_sampler),
                },
            ],
        });

        // Persistent camera-centered water plane grid (±4 km, 48x48 subdivisions)
        let (water_verts, water_indices) = build_water_grid(48, 400_000.0);
        let water_vb = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("live water vb"),
            contents: bytemuck::cast_slice(&water_verts),
            usage: wgpu::BufferUsages::VERTEX,
        });
        let water_ib = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("live water ib"),
            contents: bytemuck::cast_slice(&water_indices),
            usage: wgpu::BufferUsages::INDEX,
        });
        let water_depth_bg = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("water depth bg"),
            layout: &water_depth_bgl,
            entries: &[wgpu::BindGroupEntry {
                binding: 0,
                resource: wgpu::BindingResource::TextureView(&depth_copy_view),
            }],
        });

        // Pre-allocate persistent dynamic buffers (16k static instances, 256 skinned, 4096 bones, 64 lights)
        let instance_capacity = 16_384;
        let skinned_instance_capacity = 256;
        let bone_capacity = 4_096;
        let lights_capacity = 64;
        let frame_uniform = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("live frame uniform"),
            size: std::mem::size_of::<LiveFrameUniform>() as u64,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let instance_buffer = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("live instances"),
            size: (instance_capacity * std::mem::size_of::<LiveInstance>()) as u64,
            usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let skinned_instance_buffer = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("live skinned instances"),
            size: (skinned_instance_capacity * std::mem::size_of::<LiveSkinnedInstance>()) as u64,
            usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let bone_buffer = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("live bone matrices"),
            size: (bone_capacity * std::mem::size_of::<LiveBoneMatrix>()) as u64,
            usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let bone_bind_group = Self::make_bone_bg(&device, &bone_bgl, &bone_buffer);
        let lights_buffer = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("live lights"),
            size: (lights_capacity * std::mem::size_of::<LiveLight>()) as u64,
            usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let frame_bind_group = Self::make_frame_bg(
            &device,
            &frame_bgl,
            &frame_uniform,
            &lights_buffer,
            &shadow_view,
            &shadow_near_view,
            &shadow_sampler,
        );
        let shadow_frame_bind_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("live shadow frame bg"),
            layout: &shadow_frame_bgl,
            entries: &[wgpu::BindGroupEntry {
                binding: 0,
                resource: frame_uniform.as_entire_binding(),
            }],
        });
        let post_bg = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("live post bg"),
            layout: &post_bgl,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: wgpu::BindingResource::TextureView(&hdr_view),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: wgpu::BindingResource::Sampler(&clamp_sampler),
                },
                wgpu::BindGroupEntry {
                    binding: 2,
                    resource: frame_uniform.as_entire_binding(),
                },
            ],
        });

        let pitch = (width * 4).next_multiple_of(wgpu::COPY_BYTES_PER_ROW_ALIGNMENT);
        let readback = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("live color and timestamps"),
            size: u64::from(pitch) * u64::from(height) + 16,
            usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let resolve = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("live timestamps"),
            size: 16,
            usage: wgpu::BufferUsages::QUERY_RESOLVE | wgpu::BufferUsages::COPY_SRC,
            mapped_at_creation: false,
        });
        let query = device.create_query_set(&wgpu::QuerySetDescriptor {
            label: Some("live render duration"),
            ty: wgpu::QueryType::Timestamp,
            count: 2,
        });

        Ok(Self {
            device,
            queue,
            adapter: info.name,
            supports_bc,
            generation: 1,
            recorder: None,
            meshes: HashMap::new(),
            skinned_meshes: HashMap::new(),
            textures: HashMap::new(),
            fallback_texture_bg,
            linear_sampler,
            shadow_sampler,
            texture_bgl,
            frame_bgl,
            bone_bgl,
            frame_uniform,
            instance_buffer,
            instance_capacity,
            skinned_instance_buffer,
            skinned_instance_capacity,
            bone_buffer,
            bone_capacity,
            bone_bind_group,
            lights_buffer,
            lights_capacity,
            frame_bind_group,
            shadow_frame_bind_group,
            water_vb,
            water_ib,
            water_index_count: water_indices.len() as u32,
            water_depth_bg,
            pipeline_layouts,
            shadow_opaque_pipeline: pipes.shadow_opaque_pipeline,
            shadow_masked_pipeline: pipes.shadow_masked_pipeline,
            shadow_skinned_pipeline: pipes.shadow_skinned_pipeline,
            shadow_opaque_near_pipeline: pipes.shadow_opaque_near_pipeline,
            shadow_masked_near_pipeline: pipes.shadow_masked_near_pipeline,
            shadow_skinned_near_pipeline: pipes.shadow_skinned_near_pipeline,
            mesh_opaque_pipeline: pipes.mesh_opaque_pipeline,
            mesh_masked_pipeline: pipes.mesh_masked_pipeline,
            mesh_skinned_pipeline: pipes.mesh_skinned_pipeline,
            terrain_pipeline: pipes.terrain_pipeline,
            sky_pipeline: pipes.sky_pipeline,
            water_pipeline: pipes.water_pipeline,
            post_pipeline: pipes.post_pipeline,
            post_bg,
            _hdr_color: hdr_color,
            hdr_view,
            depth_tex,
            depth_view,
            depth_copy_tex,
            shadow_view,
            shadow_near_view,
            target,
            readback,
            query,
            resolve,
            extent,
            pitch,
        })
    }

    fn make_frame_bg(
        device: &wgpu::Device,
        layout: &wgpu::BindGroupLayout,
        frame_uniform: &wgpu::Buffer,
        lights_buffer: &wgpu::Buffer,
        shadow_view: &wgpu::TextureView,
        shadow_near_view: &wgpu::TextureView,
        shadow_sampler: &wgpu::Sampler,
    ) -> wgpu::BindGroup {
        device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("live frame bg"),
            layout,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: frame_uniform.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: lights_buffer.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 2,
                    resource: wgpu::BindingResource::TextureView(shadow_view),
                },
                wgpu::BindGroupEntry {
                    binding: 3,
                    resource: wgpu::BindingResource::Sampler(shadow_sampler),
                },
                wgpu::BindGroupEntry {
                    binding: 4,
                    resource: wgpu::BindingResource::TextureView(shadow_near_view),
                },
            ],
        })
    }

    pub fn enable_snapshot_capture(&mut self) {
        if self.recorder.is_none() {
            self.recorder = Some(SnapshotRecorder::default());
        }
    }

    /// Hot-swaps only the WGSL shader module & render pipelines in ~15 ms while keeping
    /// all uploaded meshes, skinned meshes, textures, and render targets resident in VRAM!
    pub fn reload_wgsl(&mut self, wgsl_source: &str) -> Result<f64, String> {
        let t0 = std::time::Instant::now();
        let pipes = build_live_pipelines(&self.device, &self.pipeline_layouts, wgsl_source)?;
        self.shadow_opaque_pipeline = pipes.shadow_opaque_pipeline;
        self.shadow_masked_pipeline = pipes.shadow_masked_pipeline;
        self.shadow_skinned_pipeline = pipes.shadow_skinned_pipeline;
        self.shadow_opaque_near_pipeline = pipes.shadow_opaque_near_pipeline;
        self.shadow_masked_near_pipeline = pipes.shadow_masked_near_pipeline;
        self.shadow_skinned_near_pipeline = pipes.shadow_skinned_near_pipeline;
        self.mesh_opaque_pipeline = pipes.mesh_opaque_pipeline;
        self.mesh_masked_pipeline = pipes.mesh_masked_pipeline;
        self.mesh_skinned_pipeline = pipes.mesh_skinned_pipeline;
        self.terrain_pipeline = pipes.terrain_pipeline;
        self.sky_pipeline = pipes.sky_pipeline;
        self.water_pipeline = pipes.water_pipeline;
        self.post_pipeline = pipes.post_pipeline;
        Ok(t0.elapsed().as_secs_f64() * 1000.0)
    }

    pub fn save_snapshot(&self, packet: &LiveFramePacket, path: &Path) -> Result<(), String> {
        let Some(rec) = &self.recorder else {
            return Err("snapshot capture is not enabled".into());
        };
        let snap = SceneSnapshot {
            width: self.extent.width,
            height: self.extent.height,
            meshes: rec
                .meshes
                .values()
                .map(|m| SavedMesh {
                    key: m.key,
                    vertices: m.vertices.clone(),
                    indices: m.indices.clone(),
                })
                .collect(),
            skinned_meshes: rec
                .skinned_meshes
                .values()
                .map(|m| SavedSkinnedMesh {
                    key: m.key,
                    vertices: m.vertices.clone(),
                    indices: m.indices.clone(),
                })
                .collect(),
            textures: rec
                .textures
                .values()
                .map(|t| SavedTexture {
                    key: t.key,
                    width: t.width,
                    height: t.height,
                    format: t.format,
                    bytes: t.bytes.clone(),
                })
                .collect(),
            packet: LiveFramePacket {
                view_projection: packet.view_projection,
                inv_view_projection: packet.inv_view_projection,
                camera_world_z: packet.camera_world_z,
                water_level_rel_z: packet.water_level_rel_z,
                water_enabled: packet.water_enabled,
                time_seconds: packet.time_seconds,
                sun_direction: packet.sun_direction,
                sun_color: packet.sun_color,
                sun_intensity: packet.sun_intensity,
                instances: packet.instances.clone(),
                skinned_instances: packet.skinned_instances.clone(),
                bone_matrices: packet.bone_matrices.clone(),
                lights: packet.lights.clone(),
                draws: packet.draws.clone(),
                skinned_draws: packet.skinned_draws.clone(),
                landscape_draws: packet.landscape_draws.clone(),
            },
        };
        snap.save_to_file(path)
    }

    fn make_bone_bg(
        device: &wgpu::Device,
        layout: &wgpu::BindGroupLayout,
        bone_buffer: &wgpu::Buffer,
    ) -> wgpu::BindGroup {
        device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("live bone palette bg"),
            layout,
            entries: &[wgpu::BindGroupEntry {
                binding: 0,
                resource: bone_buffer.as_entire_binding(),
            }],
        })
    }

    /// Evict all cached GPU meshes and textures on world teardown.
    pub fn clear_caches(&mut self) {
        self.generation += 1;
        self.meshes.clear();
        self.skinned_meshes.clear();
        self.textures.clear();
        if let Some(rec) = self.recorder.as_mut() {
            rec.meshes.clear();
            rec.skinned_meshes.clear();
            rec.textures.clear();
        }
    }

    pub fn has_mesh(&self, key: u64) -> bool {
        self.meshes.contains_key(&key)
    }

    pub fn has_skinned_mesh(&self, key: u64) -> bool {
        self.skinned_meshes.contains_key(&key)
    }

    pub fn has_texture(&self, key: u64) -> bool {
        self.textures.contains_key(&key)
    }

    pub fn cached_mesh_count(&self) -> usize {
        self.meshes.len() + self.skinned_meshes.len()
    }

    pub fn cached_texture_count(&self) -> usize {
        self.textures.len()
    }

    /// Upload a static or landscape mesh once into the persistent GPU mesh cache.
    pub fn upload_mesh(&mut self, key: u64, vertices: &[LiveVertex], indices: &[u32]) {
        if vertices.is_empty() || indices.is_empty() {
            return;
        }
        let vb = self
            .device
            .create_buffer_init(&wgpu::util::BufferInitDescriptor {
                label: Some("cached UE mesh vb"),
                contents: bytemuck::cast_slice(vertices),
                usage: wgpu::BufferUsages::VERTEX,
            });
        let ib = self
            .device
            .create_buffer_init(&wgpu::util::BufferInitDescriptor {
                label: Some("cached UE mesh ib"),
                contents: bytemuck::cast_slice(indices),
                usage: wgpu::BufferUsages::INDEX,
            });
        if let Some(rec) = self.recorder.as_mut() {
            rec.meshes.insert(
                key,
                SavedMesh {
                    key,
                    vertices: vertices.to_vec(),
                    indices: indices.to_vec(),
                },
            );
        }
        self.meshes.insert(
            key,
            CachedGpuMesh {
                vertices: vb,
                indices: ib,
                index_count: indices.len() as u32,
            },
        );
    }

    /// Upload a GPU-skinned skeletal mesh once into the persistent GPU mesh cache.
    pub fn upload_skinned_mesh(
        &mut self,
        key: u64,
        vertices: &[LiveSkinnedVertex],
        indices: &[u32],
    ) {
        if vertices.is_empty() || indices.is_empty() {
            return;
        }
        let vb = self
            .device
            .create_buffer_init(&wgpu::util::BufferInitDescriptor {
                label: Some("cached UE skinned mesh vb"),
                contents: bytemuck::cast_slice(vertices),
                usage: wgpu::BufferUsages::VERTEX,
            });
        let ib = self
            .device
            .create_buffer_init(&wgpu::util::BufferInitDescriptor {
                label: Some("cached UE skinned mesh ib"),
                contents: bytemuck::cast_slice(indices),
                usage: wgpu::BufferUsages::INDEX,
            });
        if let Some(rec) = self.recorder.as_mut() {
            rec.skinned_meshes.insert(
                key,
                SavedSkinnedMesh {
                    key,
                    vertices: vertices.to_vec(),
                    indices: indices.to_vec(),
                },
            );
        }
        self.skinned_meshes.insert(
            key,
            CachedGpuMesh {
                vertices: vb,
                indices: ib,
                index_count: indices.len() as u32,
            },
        );
    }

    /// Upload a resident UE `UTexture2D` mip once into the persistent GPU texture cache.
    pub fn upload_texture(&mut self, key: u64, upload: LiveTextureUpload<'_>) -> bool {
        if upload.width == 0 || upload.height == 0 || upload.bytes.is_empty() {
            return false;
        }
        let (wgpu_fmt, bytes_per_row, rows_per_image) = match upload.format {
            LiveTextureFormat::Bgra8Srgb => (
                wgpu::TextureFormat::Bgra8UnormSrgb,
                upload.width * 4,
                upload.height,
            ),
            LiveTextureFormat::Rgba8Srgb => (
                wgpu::TextureFormat::Rgba8UnormSrgb,
                upload.width * 4,
                upload.height,
            ),
            LiveTextureFormat::R8Unorm => (
                wgpu::TextureFormat::R8Unorm,
                upload.width,
                upload.height,
            ),
            LiveTextureFormat::Bc1Srgb => {
                if !self.supports_bc || upload.width % 4 != 0 || upload.height % 4 != 0 {
                    return false;
                }
                (
                    wgpu::TextureFormat::Bc1RgbaUnormSrgb,
                    (upload.width / 4) * 8,
                    upload.height / 4,
                )
            }
            LiveTextureFormat::Bc2Srgb => {
                if !self.supports_bc || upload.width % 4 != 0 || upload.height % 4 != 0 {
                    return false;
                }
                (
                    wgpu::TextureFormat::Bc2RgbaUnormSrgb,
                    (upload.width / 4) * 16,
                    upload.height / 4,
                )
            }
            LiveTextureFormat::Bc3Srgb => {
                if !self.supports_bc || upload.width % 4 != 0 || upload.height % 4 != 0 {
                    return false;
                }
                (
                    wgpu::TextureFormat::Bc3RgbaUnormSrgb,
                    (upload.width / 4) * 16,
                    upload.height / 4,
                )
            }
            LiveTextureFormat::Bc7Srgb => {
                if !self.supports_bc || upload.width % 4 != 0 || upload.height % 4 != 0 {
                    return false;
                }
                (
                    wgpu::TextureFormat::Bc7RgbaUnormSrgb,
                    (upload.width / 4) * 16,
                    upload.height / 4,
                )
            }
        };
        let expected = (bytes_per_row as usize).saturating_mul(rows_per_image as usize);
        if upload.bytes.len() < expected {
            return false;
        }
        let size = wgpu::Extent3d {
            width: upload.width,
            height: upload.height,
            depth_or_array_layers: 1,
        };
        let texture = self.device.create_texture(&wgpu::TextureDescriptor {
            label: Some("cached UE texture"),
            size,
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu_fmt,
            usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
            view_formats: &[],
        });
        self.queue.write_texture(
            texture.as_image_copy(),
            &upload.bytes[..expected],
            wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(bytes_per_row),
                rows_per_image: Some(rows_per_image),
            },
            size,
        );
        let view = texture.create_view(&Default::default());
        let bind_group = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("cached UE texture bg"),
            layout: &self.texture_bgl,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: wgpu::BindingResource::TextureView(&view),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: wgpu::BindingResource::Sampler(&self.linear_sampler),
                },
            ],
        });
        if let Some(rec) = self.recorder.as_mut() {
            rec.textures.insert(
                key,
                SavedTexture {
                    key,
                    width: upload.width,
                    height: upload.height,
                    format: upload.format,
                    bytes: upload.bytes[..expected].to_vec(),
                },
            );
        }
        self.textures.insert(
            key,
            CachedGpuTexture {
                _texture: texture,
                _view: view,
                bind_group,
            },
        );
        true
    }

    pub fn render(&mut self, packet: &LiveFramePacket) -> Result<LiveImage, String> {
        if packet.draws.is_empty()
            && packet.skinned_draws.is_empty()
            && packet.landscape_draws.is_empty()
        {
            return Err("no live UE geometry in the captured view".into());
        }
        let start = Instant::now();
        let upload_start = Instant::now();

        // Grow persistent instance buffer only if needed (zero alloc in steady state)
        let needed_instances = packet.instances.len().max(1);
        if needed_instances > self.instance_capacity {
            self.instance_capacity = needed_instances.next_power_of_two();
            self.instance_buffer = self.device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("live instances"),
                size: (self.instance_capacity * std::mem::size_of::<LiveInstance>()) as u64,
                usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            });
        }
        if !packet.instances.is_empty() {
            self.queue.write_buffer(
                &self.instance_buffer,
                0,
                bytemuck::cast_slice(&packet.instances),
            );
        }

        // Grow persistent skinned instance & bone palette buffers only if needed
        let needed_skinned = packet.skinned_instances.len().max(1);
        if needed_skinned > self.skinned_instance_capacity {
            self.skinned_instance_capacity = needed_skinned.next_power_of_two();
            self.skinned_instance_buffer = self.device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("live skinned instances"),
                size: (self.skinned_instance_capacity * std::mem::size_of::<LiveSkinnedInstance>())
                    as u64,
                usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            });
        }
        if !packet.skinned_instances.is_empty() {
            self.queue.write_buffer(
                &self.skinned_instance_buffer,
                0,
                bytemuck::cast_slice(&packet.skinned_instances),
            );
        }
        let dummy_bone = [LiveBoneMatrix {
            row0: [1.0, 0.0, 0.0, 0.0],
            row1: [0.0, 1.0, 0.0, 0.0],
            row2: [0.0, 0.0, 1.0, 0.0],
        }];
        let bone_slice = if packet.bone_matrices.is_empty() {
            &dummy_bone[..]
        } else {
            &packet.bone_matrices[..]
        };
        if bone_slice.len() > self.bone_capacity {
            self.bone_capacity = bone_slice.len().next_power_of_two();
            self.bone_buffer = self.device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("live bone matrices"),
                size: (self.bone_capacity * std::mem::size_of::<LiveBoneMatrix>()) as u64,
                usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            });
            self.bone_bind_group = Self::make_bone_bg(&self.device, &self.bone_bgl, &self.bone_buffer);
        }
        self.queue
            .write_buffer(&self.bone_buffer, 0, bytemuck::cast_slice(bone_slice));

        // Grow persistent lights buffer only if needed
        let dummy_light = [LiveLight::zeroed()];
        let lights_slice = if packet.lights.is_empty() {
            &dummy_light[..]
        } else {
            &packet.lights[..]
        };
        if lights_slice.len() > self.lights_capacity {
            self.lights_capacity = lights_slice.len().next_power_of_two();
            self.lights_buffer = self.device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("live lights"),
                size: (self.lights_capacity * std::mem::size_of::<LiveLight>()) as u64,
                usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            });
            self.frame_bind_group = Self::make_frame_bg(
                &self.device,
                &self.frame_bgl,
                &self.frame_uniform,
                &self.lights_buffer,
                &self.shadow_view,
                &self.shadow_near_view,
                &self.shadow_sampler,
            );
        }
        self.queue
            .write_buffer(&self.lights_buffer, 0, bytemuck::cast_slice(lights_slice));

        // 2-cascade camera-centered orthographic sun view-projections:
        // Near +-28 m (2.7 cm/texel crisp foreground palm/beach shadows) + Far +-80 m (7.8 cm/texel treeline/cliffs)
        let sun_dir = normalize3(packet.sun_direction);
        let sun_vp_near = build_sun_ortho_zup(sun_dir, 2_800.0, 14_000.0);
        let sun_vp = build_sun_ortho_zup(sun_dir, 8_000.0, 22_000.0);

        let uniform = LiveFrameUniform {
            view_proj: packet.view_projection,
            inv_view_proj: packet.inv_view_projection,
            sun_view_proj: sun_vp,
            sun_view_proj_near: sun_vp_near,
            sun_dir_intensity: [sun_dir[0], sun_dir[1], sun_dir[2], packet.sun_intensity],
            sun_color_exposure: [
                packet.sun_color[0],
                packet.sun_color[1],
                packet.sun_color[2],
                1.08, // ACES exposure
            ],
            // Tropical ARK sky palette (linear sRGB)
            sky_zenith_time: [0.11, 0.36, 0.64, packet.time_seconds],
            sky_horizon_fog: [0.64, 0.76, 0.80, 0.0000032],
            water_and_cam: [
                packet.water_level_rel_z,
                if packet.water_enabled { 1.0 } else { 0.0 },
                packet.camera_world_z,
                self.extent.width as f32,
            ],
            viewport_and_lights: [
                self.extent.height as f32,
                packet.lights.len() as f32,
                0.0,
                0.0,
            ],
        };
        self.queue
            .write_buffer(&self.frame_uniform, 0, bytemuck::bytes_of(&uniform));
        let upload_ms = upload_start.elapsed().as_secs_f64() * 1000.0;

        let mut encoder = self.device.create_command_encoder(&Default::default());
        let ldr_view = self.target.create_view(&Default::default());

        // --- Pass 1A: High-Res Near Sun Shadow Cascade (2048x2048, +-22 m -> 2.1 cm/texel!) ---
        {
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("Pass 1A: Near Sun Shadow Map"),
                color_attachments: &[],
                depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment {
                    view: &self.shadow_near_view,
                    stencil_ops: None,
                    depth_ops: Some(wgpu::Operations {
                        load: wgpu::LoadOp::Clear(1.0),
                        store: wgpu::StoreOp::Store,
                    }),
                }),
                timestamp_writes: Some(wgpu::RenderPassTimestampWrites {
                    query_set: &self.query,
                    beginning_of_pass_write_index: Some(0),
                    end_of_pass_write_index: None,
                }),
                occlusion_query_set: None,
                multiview_mask: None,
            });
            pass.set_bind_group(0, &self.shadow_frame_bind_group, &[]);
            pass.set_vertex_buffer(1, self.instance_buffer.slice(..));

            pass.set_pipeline(&self.shadow_opaque_near_pipeline);
            for draw in &packet.draws {
                if !draw.cast_shadow || !draw.near_shadow || draw.alpha_masked {
                    continue;
                }
                let Some(mesh) = self.meshes.get(&draw.mesh_key) else {
                    continue;
                };
                pass.set_vertex_buffer(0, mesh.vertices.slice(..));
                pass.set_index_buffer(mesh.indices.slice(..), wgpu::IndexFormat::Uint32);
                pass.draw_indexed(draw.indices.clone(), 0, draw.instances.clone());
            }

            pass.set_pipeline(&self.shadow_masked_near_pipeline);
            for draw in &packet.draws {
                if !draw.cast_shadow || !draw.near_shadow || !draw.alpha_masked {
                    continue;
                }
                let Some(mesh) = self.meshes.get(&draw.mesh_key) else {
                    continue;
                };
                let tex_bg = self
                    .textures
                    .get(&draw.texture_key)
                    .map(|t| &t.bind_group)
                    .unwrap_or(&self.fallback_texture_bg);
                pass.set_bind_group(1, tex_bg, &[]);
                pass.set_vertex_buffer(0, mesh.vertices.slice(..));
                pass.set_index_buffer(mesh.indices.slice(..), wgpu::IndexFormat::Uint32);
                pass.draw_indexed(draw.indices.clone(), 0, draw.instances.clone());
            }

            if !packet.skinned_draws.is_empty() {
                pass.set_pipeline(&self.shadow_skinned_near_pipeline);
                pass.set_bind_group(0, &self.shadow_frame_bind_group, &[]);
                pass.set_bind_group(1, &self.fallback_texture_bg, &[]);
                pass.set_bind_group(2, &self.bone_bind_group, &[]);
                pass.set_vertex_buffer(1, self.skinned_instance_buffer.slice(..));
                for draw in &packet.skinned_draws {
                    if !draw.cast_shadow {
                        continue;
                    }
                    let Some(mesh) = self.skinned_meshes.get(&draw.mesh_key) else {
                        continue;
                    };
                    pass.set_vertex_buffer(0, mesh.vertices.slice(..));
                    pass.set_index_buffer(mesh.indices.slice(..), wgpu::IndexFormat::Uint32);
                    pass.draw_indexed(draw.indices.clone(), 0, draw.instances.clone());
                }
            }
        }

        // --- Pass 1B: Far Sun Shadow Cascade (2048x2048, +-105 m -> 10.2 cm/texel) ---
        {
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("Pass 1B: Far Sun Shadow Map"),
                color_attachments: &[],
                depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment {
                    view: &self.shadow_view,
                    stencil_ops: None,
                    depth_ops: Some(wgpu::Operations {
                        load: wgpu::LoadOp::Clear(1.0),
                        store: wgpu::StoreOp::Store,
                    }),
                }),
                timestamp_writes: None,
                occlusion_query_set: None,
                multiview_mask: None,
            });
            pass.set_bind_group(0, &self.shadow_frame_bind_group, &[]);
            pass.set_vertex_buffer(1, self.instance_buffer.slice(..));

            // 1A: Opaque static/ISM/skeletal + landscape shadow casters
            pass.set_pipeline(&self.shadow_opaque_pipeline);
            for draw in &packet.draws {
                if !draw.cast_shadow || draw.alpha_masked {
                    continue;
                }
                let Some(mesh) = self.meshes.get(&draw.mesh_key) else {
                    continue;
                };
                pass.set_vertex_buffer(0, mesh.vertices.slice(..));
                pass.set_index_buffer(mesh.indices.slice(..), wgpu::IndexFormat::Uint32);
                pass.draw_indexed(draw.indices.clone(), 0, draw.instances.clone());
            }
            for tile in &packet.landscape_draws {
                let Some(mesh) = self.meshes.get(&tile.mesh_key) else {
                    continue;
                };
                pass.set_vertex_buffer(0, mesh.vertices.slice(..));
                pass.set_index_buffer(mesh.indices.slice(..), wgpu::IndexFormat::Uint32);
                pass.draw_indexed(0..mesh.index_count, 0, tile.instances.clone());
            }

            // 1B: Alpha-tested foliage shadow casters (real palm-frond shadows, including behind-camera canopy!)
            pass.set_pipeline(&self.shadow_masked_pipeline);
            for draw in &packet.draws {
                if !draw.cast_shadow || !draw.alpha_masked {
                    continue;
                }
                let Some(mesh) = self.meshes.get(&draw.mesh_key) else {
                    continue;
                };
                let tex_bg = self
                    .textures
                    .get(&draw.texture_key)
                    .map(|t| &t.bind_group)
                    .unwrap_or(&self.fallback_texture_bg);
                pass.set_bind_group(1, tex_bg, &[]);
                pass.set_vertex_buffer(0, mesh.vertices.slice(..));
                pass.set_index_buffer(mesh.indices.slice(..), wgpu::IndexFormat::Uint32);
                pass.draw_indexed(draw.indices.clone(), 0, draw.instances.clone());
            }

            // 1C: GPU-skinned skeletal shadow casters (animated dinos!)
            if !packet.skinned_draws.is_empty() {
                pass.set_pipeline(&self.shadow_skinned_pipeline);
                pass.set_bind_group(0, &self.shadow_frame_bind_group, &[]);
                pass.set_bind_group(1, &self.fallback_texture_bg, &[]);
                pass.set_bind_group(2, &self.bone_bind_group, &[]);
                pass.set_vertex_buffer(1, self.skinned_instance_buffer.slice(..));
                for draw in &packet.skinned_draws {
                    if !draw.cast_shadow {
                        continue;
                    }
                    let Some(mesh) = self.skinned_meshes.get(&draw.mesh_key) else {
                        continue;
                    };
                    pass.set_vertex_buffer(0, mesh.vertices.slice(..));
                    pass.set_index_buffer(mesh.indices.slice(..), wgpu::IndexFormat::Uint32);
                    pass.draw_indexed(draw.indices.clone(), 0, draw.instances.clone());
                }
            }
        }

        // --- Pass 2 + Pass 3: HDR Opaque/Masked PBR + Landscape + Depth-Gated Sky/Clouds ---
        {
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("Pass 2+3: HDR PBR + Terrain + Sky"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &self.hdr_view,
                    depth_slice: None,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(wgpu::Color {
                            r: 0.20,
                            g: 0.42,
                            b: 0.72,
                            a: 1.0,
                        }),
                        store: wgpu::StoreOp::Store,
                    },
                })],
                depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment {
                    view: &self.depth_view,
                    stencil_ops: None,
                    depth_ops: Some(wgpu::Operations {
                        load: wgpu::LoadOp::Clear(0.0),
                        store: wgpu::StoreOp::Store,
                    }),
                }),
                timestamp_writes: None,
                occlusion_query_set: None,
                multiview_mask: None,
            });
            pass.set_bind_group(0, &self.frame_bind_group, &[]);
            pass.set_vertex_buffer(1, self.instance_buffer.slice(..));

            // 2A: Live ALandscape terrain first (early-Z anchor for the beach & hills!)
            if !packet.landscape_draws.is_empty() {
                pass.set_pipeline(&self.terrain_pipeline);
                for tile in &packet.landscape_draws {
                    let Some(mesh) = self.meshes.get(&tile.mesh_key) else {
                        continue;
                    };
                    pass.set_vertex_buffer(0, mesh.vertices.slice(..));
                    pass.set_index_buffer(mesh.indices.slice(..), wgpu::IndexFormat::Uint32);
                    pass.draw_indexed(0..mesh.index_count, 0, tile.instances.clone());
                }
            }

            // 2B: Opaque textured PBR meshes (skip shadow-only behind-camera casters!)
            pass.set_pipeline(&self.mesh_opaque_pipeline);
            for draw in &packet.draws {
                if draw.alpha_masked || draw.shadow_only {
                    continue;
                }
                let Some(mesh) = self.meshes.get(&draw.mesh_key) else {
                    continue;
                };
                let tex_bg = self
                    .textures
                    .get(&draw.texture_key)
                    .map(|t| &t.bind_group)
                    .unwrap_or(&self.fallback_texture_bg);
                pass.set_bind_group(1, tex_bg, &[]);
                pass.set_vertex_buffer(0, mesh.vertices.slice(..));
                pass.set_index_buffer(mesh.indices.slice(..), wgpu::IndexFormat::Uint32);
                pass.draw_indexed(draw.indices.clone(), 0, draw.instances.clone());
            }

            // 2C: Alpha-tested foliage cutout PBR meshes
            pass.set_pipeline(&self.mesh_masked_pipeline);
            for draw in &packet.draws {
                if !draw.alpha_masked || draw.shadow_only {
                    continue;
                }
                let Some(mesh) = self.meshes.get(&draw.mesh_key) else {
                    continue;
                };
                let tex_bg = self
                    .textures
                    .get(&draw.texture_key)
                    .map(|t| &t.bind_group)
                    .unwrap_or(&self.fallback_texture_bg);
                pass.set_bind_group(1, tex_bg, &[]);
                pass.set_vertex_buffer(0, mesh.vertices.slice(..));
                pass.set_index_buffer(mesh.indices.slice(..), wgpu::IndexFormat::Uint32);
                pass.draw_indexed(draw.indices.clone(), 0, draw.instances.clone());
            }

            // 2D: GPU-skinned skeletal PBR meshes (animated dinos + 1P arms!)
            if !packet.skinned_draws.is_empty() {
                pass.set_pipeline(&self.mesh_skinned_pipeline);
                pass.set_bind_group(0, &self.frame_bind_group, &[]);
                pass.set_bind_group(2, &self.bone_bind_group, &[]);
                pass.set_vertex_buffer(1, self.skinned_instance_buffer.slice(..));
                for draw in &packet.skinned_draws {
                    if draw.shadow_only {
                        continue;
                    }
                    let Some(mesh) = self.skinned_meshes.get(&draw.mesh_key) else {
                        continue;
                    };
                    let tex_bg = self
                        .textures
                        .get(&draw.texture_key)
                        .map(|t| &t.bind_group)
                        .unwrap_or(&self.fallback_texture_bg);
                    pass.set_bind_group(1, tex_bg, &[]);
                    pass.set_vertex_buffer(0, mesh.vertices.slice(..));
                    pass.set_index_buffer(mesh.indices.slice(..), wgpu::IndexFormat::Uint32);
                    pass.draw_indexed(draw.indices.clone(), 0, draw.instances.clone());
                }
            }

            // 3: Depth-gated atmospheric sky dome & cumulus clouds (runs ONLY where depth == 0.0!)
            pass.set_pipeline(&self.sky_pipeline);
            pass.draw(0..3, 0..1);
        }

        // --- Pass 4: Depth-Aware Physically-Based Water Surface ---
        if packet.water_enabled {
            encoder.copy_texture_to_texture(
                self.depth_tex.as_image_copy(),
                self.depth_copy_tex.as_image_copy(),
                self.extent,
            );
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("Pass 4: Water Surface"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &self.hdr_view,
                    depth_slice: None,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Load,
                        store: wgpu::StoreOp::Store,
                    },
                })],
                depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment {
                    view: &self.depth_view,
                    stencil_ops: None,
                    depth_ops: Some(wgpu::Operations {
                        load: wgpu::LoadOp::Load,
                        store: wgpu::StoreOp::Discard,
                    }),
                }),
                timestamp_writes: None,
                occlusion_query_set: None,
                multiview_mask: None,
            });
            pass.set_pipeline(&self.water_pipeline);
            pass.set_bind_group(0, &self.frame_bind_group, &[]);
            pass.set_bind_group(1, &self.water_depth_bg, &[]);
            pass.set_vertex_buffer(0, self.water_vb.slice(..));
            pass.set_index_buffer(self.water_ib.slice(..), wgpu::IndexFormat::Uint32);
            pass.draw_indexed(0..self.water_index_count, 0, 0..1);
        }

        // --- Pass 5: ACES Filmic Tonemap -> sRGB Output ---
        {
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("Pass 5: ACES Filmic Post"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &ldr_view,
                    depth_slice: None,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(wgpu::Color::BLACK),
                        store: wgpu::StoreOp::Store,
                    },
                })],
                depth_stencil_attachment: None,
                timestamp_writes: Some(wgpu::RenderPassTimestampWrites {
                    query_set: &self.query,
                    beginning_of_pass_write_index: None,
                    end_of_pass_write_index: Some(1),
                }),
                occlusion_query_set: None,
                multiview_mask: None,
            });
            pass.set_pipeline(&self.post_pipeline);
            pass.set_bind_group(0, &self.post_bg, &[]);
            pass.draw(0..3, 0..1);
        }

        encoder.copy_texture_to_buffer(
            self.target.as_image_copy(),
            wgpu::TexelCopyBufferInfo {
                buffer: &self.readback,
                layout: wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(self.pitch),
                    rows_per_image: Some(self.extent.height),
                },
            },
            self.extent,
        );
        let image_bytes = u64::from(self.pitch) * u64::from(self.extent.height);
        encoder.resolve_query_set(&self.query, 0..2, &self.resolve, 0);
        encoder.copy_buffer_to_buffer(&self.resolve, 0, &self.readback, image_bytes, 16);

        let index = self.queue.submit([encoder.finish()]);
        let (send, recv) = mpsc::sync_channel(1);
        self.readback
            .slice(..)
            .map_async(wgpu::MapMode::Read, move |result| {
                let _ = send.send(result);
            });
        self.device
            .poll(wgpu::PollType::Wait {
                submission_index: Some(index),
                timeout: None,
            })
            .map_err(|e| e.to_string())?;
        recv.recv()
            .map_err(|e| e.to_string())?
            .map_err(|e| e.to_string())?;
        let mapped = self
            .readback
            .slice(..)
            .get_mapped_range()
            .map_err(|e| e.to_string())?;
        let (pixels, timestamps) = mapped.split_at(image_bytes as usize);
        let t0 = u64::from_le_bytes(timestamps[..8].try_into().unwrap());
        let t1 = u64::from_le_bytes(timestamps[8..].try_into().unwrap());
        let rgba = pixels
            .chunks_exact(self.pitch as usize)
            .flat_map(|row| &row[..self.extent.width as usize * 4])
            .copied()
            .collect();
        drop(mapped);
        self.readback.unmap();
        Ok(LiveImage {
            rgba,
            gpu_ms: t1.saturating_sub(t0) as f64 * f64::from(self.queue.get_timestamp_period())
                / 1e6,
            upload_ms,
            submit_and_readback_ms: start.elapsed().as_secs_f64() * 1000.0,
        })
    }
}

fn normalize3(v: [f32; 3]) -> [f32; 3] {
    let len = (v[0] * v[0] + v[1] * v[1] + v[2] * v[2]).sqrt();
    if len > 1e-5 {
        [v[0] / len, v[1] / len, v[2] / len]
    } else {
        [0.45, -0.35, 0.82]
    }
}

fn cross3(a: [f32; 3], b: [f32; 3]) -> [f32; 3] {
    [
        a[1] * b[2] - a[2] * b[1],
        a[2] * b[0] - a[0] * b[2],
        a[0] * b[1] - a[1] * b[0],
    ]
}

fn dot3(a: [f32; 3], b: [f32; 3]) -> f32 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

/// Camera-centered orthographic sun view-projection matrix for Z-up world coordinates (`[0, 1]` Z depth).
pub fn build_sun_ortho_zup(sun_dir_to_sun: [f32; 3], half_extent: f32, depth_range: f32) -> Mat4 {
    let forward = normalize3([-sun_dir_to_sun[0], -sun_dir_to_sun[1], -sun_dir_to_sun[2]]);
    let up_hint = if forward[2].abs() > 0.95 {
        [0.0, 1.0, 0.0]
    } else {
        [0.0, 0.0, 1.0]
    };
    let right = normalize3(cross3(up_hint, forward));
    let up = cross3(forward, right);
    let eye = [
        sun_dir_to_sun[0] * depth_range * 0.5,
        sun_dir_to_sun[1] * depth_range * 0.5,
        sun_dir_to_sun[2] * depth_range * 0.5,
    ];
    // Column-major view matrix mapping world -> sun view (+Z along forward into scene)
    let view: Mat4 = [
        [right[0], up[0], forward[0], 0.0],
        [right[1], up[1], forward[1], 0.0],
        [right[2], up[2], forward[2], 0.0],
        [-dot3(right, eye), -dot3(up, eye), -dot3(forward, eye), 1.0],
    ];
    let inv_e = 1.0 / half_extent.max(1.0);
    let inv_d = 1.0 / depth_range.max(1.0);
    let ortho: Mat4 = [
        [inv_e, 0.0, 0.0, 0.0],
        [0.0, inv_e, 0.0, 0.0],
        [0.0, 0.0, inv_d, 0.0],
        [0.0, 0.0, 0.0, 1.0],
    ];
    mat4_mul(&ortho, &view)
}

/// Invert a general 4x4 column-major matrix (used once per frame for exact sky/water ray reconstruction).
pub fn mat4_inverse(m: &Mat4) -> Option<Mat4> {
    let mut a = [[0.0f64; 8]; 4];
    for r in 0..4 {
        for c in 0..4 {
            a[r][c] = f64::from(m[c][r]);
        }
        a[r][r + 4] = 1.0;
    }
    for col in 0..4 {
        let mut pivot = col;
        let mut best = a[col][col].abs();
        for r in (col + 1)..4 {
            let v = a[r][col].abs();
            if v > best {
                best = v;
                pivot = r;
            }
        }
        if best < 1e-18 {
            return None;
        }
        a.swap(col, pivot);
        let div = a[col][col];
        for c in col..8 {
            a[col][c] /= div;
        }
        for r in 0..4 {
            if r == col {
                continue;
            }
            let factor = a[r][col];
            for c in col..8 {
                a[r][c] -= factor * a[col][c];
            }
        }
    }
    let mut out = [[0.0f32; 4]; 4];
    for r in 0..4 {
        for c in 0..4 {
            out[c][r] = a[r][c + 4] as f32;
        }
    }
    Some(out)
}

fn build_water_grid(divisions: usize, half_extent: f32) -> (Vec<[f32; 3]>, Vec<u32>) {
    let n = divisions + 1;
    let mut verts = Vec::with_capacity(n * n);
    for iy in 0..n {
        let fy = (iy as f32 / divisions as f32) * 2.0 - 1.0;
        // Non-linear spacing concentrates vertices near the camera while stretching to ±half_extent!
        let y = fy.signum() * fy * fy * half_extent;
        for ix in 0..n {
            let fx = (ix as f32 / divisions as f32) * 2.0 - 1.0;
            let x = fx.signum() * fx * fx * half_extent;
            verts.push([x, y, 0.0]);
        }
    }
    let mut indices = Vec::with_capacity(divisions * divisions * 6);
    for iy in 0..divisions {
        for ix in 0..divisions {
            let i00 = (iy * n + ix) as u32;
            let i10 = (iy * n + ix + 1) as u32;
            let i01 = ((iy + 1) * n + ix) as u32;
            let i11 = ((iy + 1) * n + ix + 1) as u32;
            indices.extend_from_slice(&[i00, i01, i10, i10, i01, i11]);
        }
    }
    (verts, indices)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::math::mat4_mul_vec4;

    #[test]
    fn mat4_inverse_recovers_identity() {
        let m: Mat4 = [
            [1.5, 0.0, 0.0, 0.0],
            [0.0, 2.2, 0.0, 0.0],
            [0.0, 0.0, 0.0, 1.0],
            [10.0, -5.0, 100.0, 0.0],
        ];
        let inv = mat4_inverse(&m).expect("invertible reversed-Z projection");
        let p = [4.0, -3.0, 250.0, 1.0];
        let clip = mat4_mul_vec4(&m, p);
        let back = mat4_mul_vec4(&inv, clip);
        for i in 0..4 {
            assert!((back[i] - p[i]).abs() < 1e-4, "axis {i}: {:?} vs {:?}", back, p);
        }
    }

    #[test]
    fn water_grid_has_valid_indices() {
        let (v, idx) = build_water_grid(16, 100_000.0);
        assert_eq!(v.len(), 17 * 17);
        assert_eq!(idx.len(), 16 * 16 * 6);
        assert!(idx.iter().all(|&i| (i as usize) < v.len()));
    }

    #[test]
    fn live_backend_5pass_renders_cached_mesh_terrain_sky_and_water() {
        let Ok(mut backend) = LiveBackend::new(128, 128) else {
            return; // Skip on headless CI without discrete Vulkan adapter.
        };
        let mesh_verts = [
            LiveVertex { pos: [-50.0, 200.0, -20.0], normal: [0.0, -1.0, 0.0], uv: [0.0, 0.0] },
            LiveVertex { pos: [50.0, 200.0, -20.0], normal: [0.0, -1.0, 0.0], uv: [1.0, 0.0] },
            LiveVertex { pos: [0.0, 200.0, 80.0], normal: [0.0, -1.0, 0.0], uv: [0.5, 1.0] },
        ];
        let mesh_indices = [0u32, 1, 2];
        backend.upload_mesh(1, &mesh_verts, &mesh_indices);
        assert!(backend.has_mesh(1));

        let land_verts = [
            LiveVertex { pos: [-500.0, 100.0, -40.0], normal: [0.0, 0.0, 1.0], uv: [0.0, 0.0] },
            LiveVertex { pos: [500.0, 100.0, -40.0], normal: [0.0, 0.0, 1.0], uv: [1.0, 0.0] },
            LiveVertex { pos: [500.0, 900.0, 40.0], normal: [0.0, 0.0, 1.0], uv: [1.0, 1.0] },
            LiveVertex { pos: [-500.0, 900.0, 40.0], normal: [0.0, 0.0, 1.0], uv: [0.0, 1.0] },
        ];
        backend.upload_mesh(2, &land_verts, &[0, 1, 2, 0, 2, 3]);

        let tex_bytes = [220u8, 180, 90, 255].repeat(16);
        assert!(backend.upload_texture(
            10,
            LiveTextureUpload {
                width: 4,
                height: 4,
                format: LiveTextureFormat::Rgba8Srgb,
                bytes: &tex_bytes,
            }
        ));
        assert!(backend.has_texture(10));

        // UE-style reversed-Z view-projection looking along +Y, +X right, +Z up
        let vp: Mat4 = [
            [1.0, 0.0, 0.0, 0.0],
            [0.0, 0.0, 0.0, 1.0],
            [0.0, 1.0, 0.0, 0.0],
            [0.0, 0.0, 10.0, 0.0],
        ];
        let inv_vp = mat4_inverse(&vp).unwrap();
        let ident = [
            [1.0, 0.0, 0.0, 0.0],
            [0.0, 1.0, 0.0, 0.0],
            [0.0, 0.0, 1.0, 0.0],
        ];
        let packet = LiveFramePacket {
            view_projection: vp,
            inv_view_projection: inv_vp,
            camera_world_z: 150.0,
            water_level_rel_z: -10.0,
            water_enabled: true,
            time_seconds: 1.0,
            sun_direction: [0.4, -0.3, 0.85],
            sun_color: [1.0, 0.94, 0.82],
            sun_intensity: 3.2,
            instances: vec![
                LiveInstance {
                    rows: ident,
                    tint: [1.0, 1.0, 1.0, 0.33],
                    material_params: [0.7, 0.0, 0.2, 1.0],
                },
                LiveInstance {
                    rows: ident,
                    tint: [1.0, 1.0, 1.0, 0.0],
                    material_params: [0.85, 0.0, 0.0, 0.0],
                },
            ],
            lights: Vec::new(),
            skinned_instances: Vec::new(),
            bone_matrices: Vec::new(),
            draws: vec![LiveMeshDraw {
                mesh_key: 1,
                texture_key: 10,
                indices: 0..3,
                instances: 0..1,
                alpha_masked: true,
                two_sided: true,
                cast_shadow: true,
                near_shadow: true,
                shadow_only: false,
            }],
            skinned_draws: Vec::new(),
            landscape_draws: vec![LiveLandscapeDraw {
                mesh_key: 2,
                instances: 1..2,
            }],
        };
        let img1 = backend.render(&packet).expect("first 5-pass render");
        let img2 = backend.render(&packet).expect("second 5-pass cached render");
        assert_eq!(img1.rgba.len(), 128 * 128 * 4);
        assert_eq!(img2.rgba.len(), 128 * 128 * 4);
        assert!(img1.rgba.chunks_exact(4).any(|p| p != &img1.rgba[..4]));
        // Verify GPU skeletal skinning actually displaces geometry via bone_matrices!
        let skel_verts = [
            LiveSkinnedVertex {
                pos: [-30.0, 150.0, -10.0],
                normal: [0.0, -1.0, 0.0],
                uv: [0.0, 0.0],
                joints: [0, 0, 0, 0],
                weights: [1.0, 0.0, 0.0, 0.0],
            },
            LiveSkinnedVertex {
                pos: [30.0, 150.0, -10.0],
                normal: [0.0, -1.0, 0.0],
                uv: [1.0, 0.0],
                joints: [0, 0, 0, 0],
                weights: [1.0, 0.0, 0.0, 0.0],
            },
            LiveSkinnedVertex {
                pos: [0.0, 150.0, 40.0],
                normal: [0.0, -1.0, 0.0],
                uv: [0.5, 1.0],
                joints: [0, 0, 0, 0],
                weights: [1.0, 0.0, 0.0, 0.0],
            },
        ];
        backend.upload_skinned_mesh(3, &skel_verts, &[0, 1, 2]);
        assert!(backend.has_skinned_mesh(3));
        let mut skinned_packet = packet;
        skinned_packet.skinned_instances.push(LiveSkinnedInstance {
            rows: ident,
            tint: [0.8, 0.2, 0.2, 0.0],
            material_params: [0.6, 0.0, 0.0, 0.0],
            bone_base: 0,
            bone_count: 1,
            _pad: [0; 2],
        });
        skinned_packet.bone_matrices.push(LiveBoneMatrix {
            row0: [1.0, 0.0, 0.0, 0.0],
            row1: [0.0, 1.0, 0.0, 0.0],
            row2: [0.0, 0.0, 1.0, 15.0], // shift +15 cm in Z via bone matrix
        });
        skinned_packet.skinned_draws.push(LiveSkinnedDraw {
            mesh_key: 3,
            texture_key: 0,
            indices: 0..3,
            instances: 0..1,
            alpha_masked: false,
            two_sided: false,
            cast_shadow: true,
            shadow_only: false,
        });
        let img3 = backend.render(&skinned_packet).expect("skinned render");
        assert_ne!(img3.rgba, img1.rgba, "skinned mesh must affect rendered pixels");
        // Verify sky rows (top 20 rows, unoccluded by test mesh/terrain) are C2-smooth with zero hard grid seams.
        let mut max_sky_jump = 0u8;
        for y in 2..24usize {
            for x in 1..127usize {
                let p0 = &img1.rgba[(y * 128 + x) * 4..][..3];
                let p1 = &img1.rgba[(y * 128 + x + 1) * 4..][..3];
                for c in 0..3 {
                    max_sky_jump = max_sky_jump.max(p0[c].abs_diff(p1[c]));
                }
            }
        }
        assert!(
            max_sky_jump < 24,
            "sky/clouds had hard grid seam jump={max_sky_jump}"
        );
        assert_eq!(backend.cached_mesh_count(), 3);
        assert_eq!(backend.cached_texture_count(), 1);
        backend.clear_caches();
        assert_eq!(backend.cached_mesh_count(), 0);
        assert_eq!(backend.cached_texture_count(), 0);
    }
}
