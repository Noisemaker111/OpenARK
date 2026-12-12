// Embedded WGSL pipeline for ASA / ASE live Vulkan renderer (`ark-vk-renderer`).
// Loaded at compile time via `include_str!("live.wgsl")` in production DLLs, and
// hot-loaded directly from disk by `ark_vk_replay --wgsl` for <1s visual iteration.

const PI: f32 = 3.14159265359;

struct FrameUniform {
    view_proj: mat4x4f,
    inv_view_proj: mat4x4f,
    sun_view_proj: mat4x4f,
    sun_view_proj_near: mat4x4f,
    sun_dir_intensity: vec4f,
    sun_color_exposure: vec4f,
    sky_zenith_time: vec4f,
    sky_horizon_fog: vec4f,
    water_and_cam: vec4f,
    viewport_and_lights: vec4f,
    sky_lower_hemi_intensity: vec4f,
    fog_inscatter_falloff: vec4f,
    fog_start_cloud_bounds: vec4f,
    post_params: vec4f,
    sky_sh: array<vec4f, 9>,
    sky_atmo_params: vec4f,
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
@group(0) @binding(4) var shadow_map_near: texture_depth_2d;
@group(0) @binding(5) var<storage, read> materials: array<UniversalMaterialGpu>;
@group(0) @binding(6) var cloud_weather_map: texture_2d<f32>;
@group(0) @binding(7) var cloud_weather_sampler: sampler;
// Stage V2.3: physical SkyAtmosphere LUTs (Rgba16Float, rebaked in place on sun moves).
@group(0) @binding(8) var sky_view_lut: texture_2d<f32>;
@group(0) @binding(9) var transmittance_lut: texture_2d<f32>;
@group(0) @binding(10) var sky_lut_sampler: sampler;

@group(1) @binding(0) var albedo_tex: texture_2d<f32>;
@group(1) @binding(1) var linear_sampler: sampler;
@group(1) @binding(2) var normal_tex: texture_2d<f32>;
@group(1) @binding(3) var orm_tex: texture_2d<f32>;
@group(1) @binding(4) var emissive_tex: texture_2d<f32>;
@group(1) @binding(5) var<uniform> draw_material: vec4<u32>;

struct LandscapeWeightmapMeta {
    uv_scale_bias: vec4f,
    flags: vec4f,
};

@group(1) @binding(0) var landscape_splat_tex: texture_2d<f32>;
@group(1) @binding(1) var landscape_splat_sampler: sampler;
@group(1) @binding(2) var<uniform> landscape_splat_meta: LandscapeWeightmapMeta;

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
    @location(3) tangent: vec4f,
    @location(4) row0: vec4f,
    @location(5) row1: vec4f,
    @location(6) row2: vec4f,
    @location(7) tint: vec4f,
    @location(8) mat_params: vec4f,
};

struct SkinnedVertIn {
    @location(0) pos: vec3f,
    @location(1) normal: vec3f,
    @location(2) uv: vec2f,
    @location(3) tangent: vec4f,
    @location(4) joints: vec4u,
    @location(5) weights: vec4f,
    @location(6) row0: vec4f,
    @location(7) row1: vec4f,
    @location(8) row2: vec4f,
    @location(9) tint: vec4f,
    @location(10) mat_params: vec4f,
    @location(11) bone_info: vec2u,
};

struct MeshVertOut {
    @builtin(position) clip: vec4f,
    @location(0) world: vec3f,
    @location(1) normal: vec3f,
    @location(2) uv: vec2f,
    @location(3) tint: vec4f,
    @location(4) mat_params: vec4f,
    @location(5) tangent: vec4f,
};

struct TerrainVertOut {
    @builtin(position) clip: vec4f,
    @location(0) world: vec3f,
    @location(1) normal: vec3f,
    @location(2) uv: vec2f,
    @location(3) tint: vec4f,
    @location(4) mat_params: vec4f,
    @location(5) splat_uv: vec2f,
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

fn eval_skin_pos_nrm_tan(v: SkinnedVertIn) -> array<vec3f, 3> {
    let bcount = v.bone_info.y;
    if (bcount == 0u) {
        return array<vec3f, 3>(v.pos, v.normal, v.tangent.xyz);
    }
    let bbase = v.bone_info.x;
    let bmax = bcount - 1u;
    var spos = vec3f(0.0);
    var snrm = vec3f(0.0);
    var stan = vec3f(0.0);
    var wsum = 0.0;
    if (v.weights.x > 0.0) {
        let bm = bone_matrices[bbase + min(v.joints.x, bmax)];
        spos += mul_3x4_pos(bm.row0, bm.row1, bm.row2, v.pos) * v.weights.x;
        snrm += mul_3x4_dir(bm.row0, bm.row1, bm.row2, v.normal) * v.weights.x;
        stan += mul_3x4_dir(bm.row0, bm.row1, bm.row2, v.tangent.xyz) * v.weights.x;
        wsum += v.weights.x;
    }
    if (v.weights.y > 0.0) {
        let bm = bone_matrices[bbase + min(v.joints.y, bmax)];
        spos += mul_3x4_pos(bm.row0, bm.row1, bm.row2, v.pos) * v.weights.y;
        snrm += mul_3x4_dir(bm.row0, bm.row1, bm.row2, v.normal) * v.weights.y;
        stan += mul_3x4_dir(bm.row0, bm.row1, bm.row2, v.tangent.xyz) * v.weights.y;
        wsum += v.weights.y;
    }
    if (v.weights.z > 0.0) {
        let bm = bone_matrices[bbase + min(v.joints.z, bmax)];
        spos += mul_3x4_pos(bm.row0, bm.row1, bm.row2, v.pos) * v.weights.z;
        snrm += mul_3x4_dir(bm.row0, bm.row1, bm.row2, v.normal) * v.weights.z;
        stan += mul_3x4_dir(bm.row0, bm.row1, bm.row2, v.tangent.xyz) * v.weights.z;
        wsum += v.weights.z;
    }
    if (v.weights.w > 0.0) {
        let bm = bone_matrices[bbase + min(v.joints.w, bmax)];
        spos += mul_3x4_pos(bm.row0, bm.row1, bm.row2, v.pos) * v.weights.w;
        snrm += mul_3x4_dir(bm.row0, bm.row1, bm.row2, v.normal) * v.weights.w;
        stan += mul_3x4_dir(bm.row0, bm.row1, bm.row2, v.tangent.xyz) * v.weights.w;
        wsum += v.weights.w;
    }
    if (wsum < 1e-4) {
        return array<vec3f, 3>(v.pos, v.normal, v.tangent.xyz);
    }
    return array<vec3f, 3>(spos, snrm, stan);
}

fn transform_world_tangent(r0: vec4f, r1: vec4f, r2: vec4f, local_tan: vec3f, handed_w: f32) -> vec4f {
    if (dot(local_tan, local_tan) <= 1e-6) {
        return vec4f(0.0);
    }
    let wt = mul_3x4_dir(r0, r1, r2, local_tan);
    let wt_len_sq = dot(wt, wt);
    if (wt_len_sq <= 1e-6) {
        return vec4f(0.0);
    }
    let det_m = dot(r0.xyz, cross(r1.xyz, r2.xyz));
    let det_sign = select(-1.0, 1.0, det_m >= 0.0);
    let sign_w = select(-1.0, 1.0, handed_w >= 0.0) * det_sign;
    return vec4f(wt * inverseSqrt(wt_len_sq), sign_w);
}

// --- Pass 1: 2-Cascade Shadow Depth (Near +-22 m + Far +-105 m) ---
@vertex fn vs_shadow(v: MeshVertIn) -> @builtin(position) vec4f {
    let world = mul_3x4_pos(v.row0, v.row1, v.row2, v.pos);
    return frame.sun_view_proj * vec4f(world, 1.0);
}

@vertex fn vs_shadow_near(v: MeshVertIn) -> @builtin(position) vec4f {
    let world = mul_3x4_pos(v.row0, v.row1, v.row2, v.pos);
    return frame.sun_view_proj_near * vec4f(world, 1.0);
}

@vertex fn vs_skinned_shadow(v: SkinnedVertIn) -> @builtin(position) vec4f {
    let skinned = eval_skin_pos_nrm_tan(v);
    let world = mul_3x4_pos(v.row0, v.row1, v.row2, skinned[0]);
    return frame.sun_view_proj * vec4f(world, 1.0);
}

@vertex fn vs_skinned_shadow_near(v: SkinnedVertIn) -> @builtin(position) vec4f {
    let skinned = eval_skin_pos_nrm_tan(v);
    let world = mul_3x4_pos(v.row0, v.row1, v.row2, skinned[0]);
    return frame.sun_view_proj_near * vec4f(world, 1.0);
}

@vertex fn vs_shadow_masked(v: MeshVertIn) -> ShadowMaskedOut {
    let world = mul_3x4_pos(v.row0, v.row1, v.row2, v.pos);
    var out: ShadowMaskedOut;
    out.clip = frame.sun_view_proj * vec4f(world, 1.0);
    out.uv = v.uv;
    out.alpha_cut = v.tint.w;
    return out;
}

@vertex fn vs_shadow_masked_near(v: MeshVertIn) -> ShadowMaskedOut {
    let world = mul_3x4_pos(v.row0, v.row1, v.row2, v.pos);
    var out: ShadowMaskedOut;
    out.clip = frame.sun_view_proj_near * vec4f(world, 1.0);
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

// --- Shared Fast Noise & Hashing ---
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

fn hash22(p: vec2i) -> vec2f {
    var h1 = bitcast<u32>(p.x) * 374761393u + bitcast<u32>(p.y) * 668265263u;
    h1 = (h1 ^ (h1 >> 13u)) * 1274126177u;
    var h2 = h1 ^ 0x9E3779B9u;
    h2 = (h2 ^ (h2 >> 15u)) * 2246822519u;
    return vec2f(f32(h1 & 0xFFFFu) / 65535.0, f32(h2 & 0xFFFFu) / 65535.0);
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

fn fbm3(p: vec2f) -> f32 {
    let rot = mat2x2f(0.8, 0.6, -0.6, 0.8);
    let q1 = rot * p * 2.04 + vec2f(11.3, 7.1);
    let q2 = rot * q1 * 2.06 + vec2f(-5.7, 19.4);
    return vnoise_t(p) * 0.571 + vnoise_t(q1) * 0.286 + vnoise_t(q2) * 0.143;
}

// Fast 3x3 cellular Worley distance (inverted = cauliflower cloud puffs & shoreline foam!)
fn worley_inv(p: vec2f) -> f32 {
    let fl = floor(p);
    let base = vec2i(i32(fl.x), i32(fl.y));
    let f = p - fl;
    var min_d2 = 4.0;
    for (var dy = -1; dy <= 1; dy++) {
        for (var dx = -1; dx <= 1; dx++) {
            let off = vec2f(f32(dx), f32(dy));
            let rnd = hash22(base + vec2i(dx, dy));
            let d = off + rnd - f;
            min_d2 = min(min_d2, dot(d, d));
        }
    }
    return clamp(1.0 - sqrt(min_d2 + 0.012), 0.0, 1.0);
}

// Interleaved gradient noise (Jorge Jimenez) for smooth per-pixel PCF rotation
fn ign(px: vec2f) -> f32 {
    return fract(52.9829189 * fract(dot(px, vec2f(0.06711056, 0.00583715))));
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

fn fresnel_schlick_roughness(cos_theta: f32, f0: vec3f, roughness: f32) -> vec3f {
    return f0 + (max(vec3f(1.0 - roughness), f0) - f0) * pow(clamp(1.0 - cos_theta, 0.0, 1.0), 5.0);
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

// Fast 7-tap precomputed Vogel/hex PCF (center + 6 hex taps, ZERO sin/cos ALU, 2.4x fewer
// shadow-map fetches than the old 17-tap loop with identical soft ~12 cm palm penumbra!).
fn pcf_smooth_near(uv: vec2f, cmp_z: f32, radius: f32) -> f32 {
    let r_in = radius * 0.52;
    let r_out = radius * 0.96;
    var acc = textureSampleCompareLevel(shadow_map_near, shadow_sampler, clamp(uv, vec2f(0.0), vec2f(1.0)), cmp_z) * 0.22;
    acc += textureSampleCompareLevel(shadow_map_near, shadow_sampler, clamp(uv + vec2f(r_in, 0.0), vec2f(0.0), vec2f(1.0)), cmp_z) * 0.14;
    acc += textureSampleCompareLevel(shadow_map_near, shadow_sampler, clamp(uv + vec2f(-0.5 * r_in, 0.8660254 * r_in), vec2f(0.0), vec2f(1.0)), cmp_z) * 0.14;
    acc += textureSampleCompareLevel(shadow_map_near, shadow_sampler, clamp(uv + vec2f(-0.5 * r_in, -0.8660254 * r_in), vec2f(0.0), vec2f(1.0)), cmp_z) * 0.14;
    acc += textureSampleCompareLevel(shadow_map_near, shadow_sampler, clamp(uv + vec2f(-r_out, 0.0), vec2f(0.0), vec2f(1.0)), cmp_z) * 0.12;
    acc += textureSampleCompareLevel(shadow_map_near, shadow_sampler, clamp(uv + vec2f(0.5 * r_out, 0.8660254 * r_out), vec2f(0.0), vec2f(1.0)), cmp_z) * 0.12;
    acc += textureSampleCompareLevel(shadow_map_near, shadow_sampler, clamp(uv + vec2f(0.5 * r_out, -0.8660254 * r_out), vec2f(0.0), vec2f(1.0)), cmp_z) * 0.12;
    return acc;
}

// Smooth 5-tap cross bilinear PCF for far cascade (1-tap bilinear beyond 140 m where texels are sub-pixel).
fn pcf_cross_5_far(uv: vec2f, cmp_z: f32, radius: f32) -> f32 {
    var acc = textureSampleCompareLevel(shadow_map, shadow_sampler, clamp(uv, vec2f(0.0), vec2f(1.0)), cmp_z) * 0.28;
    acc += textureSampleCompareLevel(shadow_map, shadow_sampler, clamp(uv + vec2f(radius, radius) * 0.707, vec2f(0.0), vec2f(1.0)), cmp_z) * 0.18;
    acc += textureSampleCompareLevel(shadow_map, shadow_sampler, clamp(uv + vec2f(-radius, radius) * 0.707, vec2f(0.0), vec2f(1.0)), cmp_z) * 0.18;
    acc += textureSampleCompareLevel(shadow_map, shadow_sampler, clamp(uv + vec2f(radius, -radius) * 0.707, vec2f(0.0), vec2f(1.0)), cmp_z) * 0.18;
    acc += textureSampleCompareLevel(shadow_map, shadow_sampler, clamp(uv + vec2f(-radius, -radius) * 0.707, vec2f(0.0), vec2f(1.0)), cmp_z) * 0.18;
    return acc;
}

fn sample_shadow(world_pos: vec3f, normal: vec3f, screen_px: vec2f) -> f32 {
    let sun_dir = normalize(frame.sun_dir_intensity.xyz);
    let slope = clamp(1.0 - max(dot(normal, sun_dir), 0.0), 0.0, 1.0);
    let cam_dist = length(world_pos);
    let near_bias_scale = clamp(cam_dist / 220.0, 0.20, 1.0);

    // Cascade 0: High-res Near shadow map (+-28 m, 2.7 cm/texel) with fast 7-tap hex PCF (0 sin/cos!)
    let biased_near = world_pos + (normal * (2.8 + slope * 3.8) + sun_dir * 2.4) * near_bias_scale;
    let clip_n = frame.sun_view_proj_near * vec4f(biased_near, 1.0);
    let ndc_n = clip_n.xyz / max(clip_n.w, 1e-5);
    let edge_n = max(abs(ndc_n.x), abs(ndc_n.y));
    let in_near = edge_n < 0.96 && ndc_n.z > 0.0 && ndc_n.z < 1.0;

    let near_rad = mix(1.4, 4.6, near_bias_scale) / 2048.0;

    if (in_near && edge_n < 0.78) {
        let uv_n = vec2f(ndc_n.x * 0.5 + 0.5, -ndc_n.y * 0.5 + 0.5);
        return pcf_smooth_near(uv_n, clamp(ndc_n.z - 0.00026 * near_bias_scale, 0.0, 1.0), near_rad);
    }

    // Cascade 1: Far shadow map (+-100 m)
    let biased_far = world_pos + normal * (10.0 + slope * 12.0) + sun_dir * 7.5;
    let clip_f = frame.sun_view_proj * vec4f(biased_far, 1.0);
    let ndc_f = clip_f.xyz / max(clip_f.w, 1e-5);
    let edge_f = max(abs(ndc_f.x), abs(ndc_f.y));
    let in_far = edge_f < 0.98 && ndc_f.z > 0.0 && ndc_f.z < 1.0;

    var far_val = 1.0;
    if (in_far) {
        let uv_f = vec2f(ndc_f.x * 0.5 + 0.5, -ndc_f.y * 0.5 + 0.5);
        let cmp_f = clamp(ndc_f.z - 0.00052, 0.0, 1.0);
        let pcf_far = select(
            pcf_cross_5_far(uv_f, cmp_f, 1.8 / 2048.0),
            textureSampleCompareLevel(shadow_map, shadow_sampler, clamp(uv_f, vec2f(0.0), vec2f(1.0)), cmp_f),
            cam_dist > 14000.0,
        );
        let far_fade = smoothstep(0.84, 0.98, edge_f);
        far_val = mix(pcf_far, 1.0, far_fade);
    }
    if (in_near) {
        let uv_n = vec2f(ndc_n.x * 0.5 + 0.5, -ndc_n.y * 0.5 + 0.5);
        let pcf_near = pcf_smooth_near(uv_n, clamp(ndc_n.z - 0.00026 * near_bias_scale, 0.0, 1.0), near_rad);
        let near_blend = smoothstep(0.78, 0.96, edge_n);
        return mix(pcf_near, far_val, near_blend);
    }
    return far_val;
}

/// Fast 2-tap volumetric cloud shadow transmittance for Pass 2 terrain, foliage, and meshes.
/// Projects camera-relative `world_pos_cm` along `sun_dir` into the live `UVolumetricCloudComponent`
/// altitude shell (`frame.fog_start_cloud_bounds.yz`) and samples the 256x256 tileable 2D weather map.
fn sample_cloud_shadow_transmittance(world_pos_cm: vec3f, sun_dir: vec3f) -> f32 {
    if (sun_dir.z <= 0.03) {
        return 1.0;
    }
    let pos_m = world_pos_cm * 0.01;
    let cam_alt_m = clamp(frame.water_and_cam.z * 0.01, -50.0, 10000.0);
    let pos_alt_m = cam_alt_m + pos_m.z;
    let bot_m = max(frame.fog_start_cloud_bounds.y, 100.0);
    let top_m = max(frame.fog_start_cloud_bounds.z, bot_m + 200.0);
    let thick_m = top_m - bot_m;
    let inv_sz = 1.0 / max(sun_dir.z, 0.12);
    let t_low = max((bot_m + thick_m * 0.22 - pos_alt_m) * inv_sz, 0.0);
    let t_high = max((bot_m + thick_m * 0.62 - pos_alt_m) * inv_sz, 0.0);

    let time_s = frame.sky_zenith_time.w;
    let wind_drift = vec2f(time_s * 9.5, time_s * 5.2) * 0.35;
    let uv0 = (pos_m.xy + sun_dir.xy * t_low + wind_drift) * (1.0 / 36000.0);
    let uv1 = (pos_m.xy + sun_dir.xy * t_high + wind_drift) * (1.0 / 36000.0);

    let w0 = textureSampleLevel(cloud_weather_map, cloud_weather_sampler, uv0, 0.0);
    let w1 = textureSampleLevel(cloud_weather_map, cloud_weather_sampler, uv1, 0.0);
    // Smooth optical-depth approximation from weather coverage (R) + rain core absorption (B).
    let cov = smoothstep(0.54, 0.94, w0.r * 0.62 + w1.r * 0.38);
    let rain_boost = 1.0 + (w0.b * 0.6 + w1.b * 0.4) * 0.35;
    let trans = exp(-cov * 0.30 * rain_boost);
    let sun_fade = smoothstep(0.03, 0.18, sun_dir.z);
    return mix(1.0, clamp(trans, 0.78, 1.0), sun_fade);
}

fn effective_sun_intensity(raw_intensity: f32) -> f32 {
    let r = max(raw_intensity, 0.0);
    let excess = max(r - 4.0, 0.0);
    return min(r, 4.0) + excess / (1.0 + excess * 1.10);
}

// --- Stage V2.3: physical SkyAtmosphere LUT sampling (sun-relative frame) ---
// The baked `SkyViewLUT`/`TransmittanceLUT` are sun-relative (azimuth enters only
// here), so rotating the ray/sun into the sun frame (x = sun azimuth, y = cross,
// z = up) is the only per-pixel transform; the CPU bake runs solely on elevation.
fn sun_frame_dir(dir: vec3f, sun_dir: vec3f) -> vec3f {
    var az = vec2f(sun_dir.x, sun_dir.y);
    let az_len = length(az);
    az = select(vec2f(1.0, 0.0), az / max(az_len, 1e-4), az_len > 1e-3);
    return vec3f(dot(dir.xy, az), dot(dir.xy, vec2f(-az.y, az.x)), dir.z);
}

fn sky_view_lut_uv(dir_local: vec3f) -> vec2f {
    let sin_lat = clamp(dir_local.z, -1.0, 1.0);
    let lat = asin(sin_lat);
    var phi = atan2(dir_local.y, dir_local.x);
    if (phi > 0.0) { phi -= 2.0 * PI; }
    let u = phi / (2.0 * PI) + 1.0;
    let v = select(0.5 + sqrt(max(-sin_lat, 0.0)) * 0.5, sqrt(max(1.0 - sin_lat, 0.0)) * 0.5, lat >= 0.0);
    return vec2f(u, v);
}

fn sample_sky_view_lut(dir: vec3f, sun_dir: vec3f) -> vec3f {
    let uv = sky_view_lut_uv(sun_frame_dir(normalize(dir), sun_dir));
    return textureSampleLevel(sky_view_lut, sky_lut_sampler, uv, 0.0).rgb;
}

// Ground-observer transmittance along the sun direction (`u = 1 - sqrt(mu)`,
// `v` pinned to the ground texel row), mirroring `sky_atmosphere::transmittance_params_to_uv`.
fn sample_transmittance_lut(sun_dir: vec3f) -> vec3f {
    let mu = clamp(normalize(sun_dir).z, 0.0, 1.0);
    let uv = vec2f(1.0 - sqrt(mu), 0.008);
    return textureSampleLevel(transmittance_lut, sky_lut_sampler, uv, 0.0).rgb;
}

// Diffuse sky irradiance from the 9-coeff Sky SH (mirrors CPU `eval_sky_sh_irradiance`:
// orthonormal L2 basis x cosine-lobe weights `[pi, 2pi/3 x3, pi/4 x5]`).
fn eval_sky_sh_irradiance(n: vec3f, sun_dir: vec3f) -> vec3f {
    let ln = sun_frame_dir(normalize(n), sun_dir);
    let x = ln.x;
    let y = ln.y;
    let z = ln.z;
    let wb = array<vec3f, 9>(
        vec3f(0.28209479) * 3.14159265,
        vec3f(0.48860251 * z) * 2.0943952,
        vec3f(0.48860251 * y) * 2.0943952,
        vec3f(0.48860251 * x) * 2.0943952,
        vec3f(1.09254843 * x * y) * 0.7853982,
        vec3f(1.09254843 * y * z) * 0.7853982,
        vec3f(1.09254843 * z * x) * 0.7853982,
        vec3f(0.31539157 * (x * x - y * y)) * 0.7853982,
        vec3f(0.25330339 * (3.0 * z * z - 1.0)) * 0.7853982,
    );
    var out = vec3f(0.0);
    for (var i = 0; i < 9; i++) {
        out += frame.sky_sh[i].rgb * wb[i];
    }
    return out;
}

fn sky_gradient(ray_dir: vec3f) -> vec3f {
    // Stage V2.3: physical SkyViewLUT radiance (captured UE5 scale x live luminance
    // factor) + sun disc attenuated by the TransmittanceLUT. Falls through to the
    // legacy synthetic gradient only when no bake has filled the uniform yet.
    if (frame.sky_atmo_params.w >= 0.5) {
        let sun_dir = normalize(frame.sun_dir_intensity.xyz);
        let dir = normalize(ray_dir);
        var col = sample_sky_view_lut(dir, sun_dir) * frame.sky_atmo_params.x;
        let sun_cos = max(dot(dir, sun_dir), 0.0);
        let disc = pow(sun_cos, 700.0) * effective_sun_intensity(frame.sun_dir_intensity.w) * frame.sky_atmo_params.z;
        col += frame.sun_color_exposure.rgb * sample_transmittance_lut(sun_dir) * disc;
        return col;
    }
    // Live UE5 USkyAtmosphereComponent + USkyLightComponent zenith/horizon Rayleigh-Mie gradient.
    let sky_gain = clamp(frame.sky_lower_hemi_intensity.w / 1.20, 0.25, 2.5);
    // Stage 3J: luminous tropical robin's-egg cyan-blue zenith matching vanilla Island sky (q1_tl_ref).
    let sky_zenith = mix(frame.sky_zenith_time.rgb, frame.sky_horizon_fog.rgb, 0.36) * sky_gain * vec3f(1.16, 1.32, 1.38) + vec3f(0.020, 0.040, 0.048);
    let sky_horizon = frame.sky_horizon_fog.rgb * sky_gain * vec3f(1.06, 1.12, 1.14);
    let sky_mid = mix(sky_horizon, sky_zenith, 0.46);
    let elev = clamp(ray_dir.z, 0.0, 1.0);
    let sun_dir = normalize(frame.sun_dir_intensity.xyz);
    let sun_cos = max(dot(ray_dir, sun_dir), 0.0);
    var sky = mix(sky_horizon, sky_mid, smoothstep(0.0, 0.22, elev));
    sky = mix(sky, sky_zenith, smoothstep(0.16, 0.78, elev));
    let horizon_glow = pow(1.0 - elev, 4.0) * 0.24;
    sky += frame.sun_color_exposure.rgb * (horizon_glow * (0.48 + 0.52 * pow(sun_cos, 3.0)));
    let mie = pow(sun_cos, 12.0) * 0.16 + pow(sun_cos, 220.0) * 2.4;
    sky += frame.sun_color_exposure.rgb * mie;
    return sky;
}

// Stage 3B.1: UE5 SkyAtmosphere Rayleigh sun transmittance. UE5 sun_color is pure white,
// but the atmosphere warms the direct sun before it lights the world. Anchored so
// transmittance == vec3(1.0, 0.87, 0.70) at sun elevation z ~= 0.60 (this scene), shifting
// warmer (bluer channels attenuated harder, lambda^-4) as elevation drops toward sunset.
fn rayleigh_sun_transmittance(sun_dir: vec3f) -> vec3f {
    // Stage V2.3: physical TransmittanceLUT along the sun direction.
    if (frame.sky_atmo_params.w >= 0.5) {
        return sample_transmittance_lut(sun_dir);
    }
    let elev = clamp(normalize(sun_dir).z, 0.0, 1.0);
    // Relative airmass: exactly 1.0 at elev = 0.60, capped so the horizon never goes black.
    let airmass = clamp(0.75 / (elev + 0.15), 0.65, 2.75);
    // Per-channel optical depths -ln(1.0), -ln(0.87), -ln(0.70) at unit airmass.
    let trans = exp(-vec3f(0.0, 0.139262, 0.356675) * airmass);
    return trans * vec3f(1.08, 1.00, 0.94);
}

// Ambient-path sky (IBL specular reflection + aerial fog): the physical dome
// radiance is several times brighter than the legacy gradient these tuned
// terms were calibrated against, so cap it to the legacy magnitude — the dome
// itself (`fs_sky`) keeps the full physical HDR radiance.
fn sky_gradient_ambient(ray_dir: vec3f) -> vec3f {
    return min(sky_gradient(ray_dir), vec3f(0.65));
}

// Computes `(fog_factor, aerial_share)` ONCE per fragment (eliminates the old 3x duplicated
// exp/exp2 line-integral evaluation across emissive attenuation + apply_aerial_fog!).
fn aerial_fog_terms(world_pos: vec3f) -> vec2f {
    let dist = length(world_pos);
    let fog_start = max(frame.fog_start_cloud_bounds.x, 0.0);
    let eff = max(dist - fog_start, 0.0);
    if (eff <= 1.0) {
        return vec2f(0.0, 0.35);
    }
    let inv_dist = 1.0 / max(dist, 1.0);
    let ray_dir_z = world_pos.z * inv_dist;
    let raw_fog_density = max(frame.sky_horizon_fog.w, 0.0);
    let fog_falloff = max(frame.fog_inscatter_falloff.w, 0.005);
    let falloff_cm = fog_falloff * 0.001;
    let fog_ref_z = min(frame.post_params.w, 0.0);
    let start_z = ray_dir_z * min(dist, fog_start);
    let h0 = max(start_z - fog_ref_z, 0.0);
    let ray_dz = world_pos.z - start_z;
    let x = clamp(falloff_cm * ray_dz, -12.0, 12.0);
    let falloff_int = select((1.0 - exp2(-x)) / x, 0.6931472 - 0.2402265 * x, abs(x) < 0.01);
    let eff_density = raw_fog_density / (1.0 + raw_fog_density * 28.0);
    let tau_height = min(
        (eff_density * 0.001) * eff * exp2(-clamp(falloff_cm * h0, 0.0, 12.0)) * falloff_int,
        2.2,
    );
    let dist_m = eff * 0.01;
    let h_end = max(world_pos.z - fog_ref_z, 0.0);
    let h_mid_m = 0.5 * (h0 + h_end) * 0.01;
    let aerial_height_scale = exp(-h_mid_m / 4200.0);
    let aerial_density_scale = clamp(0.95 + raw_fog_density * 18.0, 0.85, 1.85);
    let tau_aerial = min(dist_m * (0.00125 * aerial_height_scale * aerial_density_scale), 2.8);
    let tau_total = max(tau_height + tau_aerial, 1e-5);
    let fog = clamp(1.0 - exp2(-tau_total), 0.0, 0.86);
    let aerial_share = clamp(tau_aerial / tau_total, 0.35, 0.90);
    return vec2f(fog, aerial_share);
}

fn apply_aerial_fog_with_terms(color: vec3f, world_pos: vec3f, terms: vec2f) -> vec3f {
    let fog = terms.x;
    if (fog <= 0.0) {
        return color;
    }
    let ray_dir = normalize(world_pos);
    let sun_dir = normalize(frame.sun_dir_intensity.xyz);
    let sun_inscatter = pow(max(dot(ray_dir, sun_dir), 0.0), 4.0) * 0.14;
    let base_fog_col = min(frame.fog_inscatter_falloff.rgb, vec3f(1.05));
    let height_fog_col = base_fog_col
        + frame.sun_color_exposure.rgb * vec3f(0.12, 0.10, 0.08) * (0.30 + sun_inscatter);
    let aerial_sky_col = mix(
        sky_gradient_ambient(vec3f(ray_dir.xy, max(ray_dir.z, 0.08))),
        vec3f(0.42, 0.62, 0.72),
        0.28,
    );
    let fog_col = mix(height_fog_col, aerial_sky_col, terms.y);
    return mix(color, fog_col, fog);
}

fn apply_aerial_fog(color: vec3f, world_pos: vec3f) -> vec3f {
    return apply_aerial_fog_with_terms(color, world_pos, aerial_fog_terms(world_pos));
}

// Distant emissive (Obelisk beam / energy core) soft-compresses and veils into aerial haze.
fn aerial_fog_attenuated_emissive_with_fog(emissive_col: vec3f, dist: f32, fog: f32) -> vec3f {
    let dist_gate = smoothstep(8000.0, 18000.0, dist);
    let e_peak = max(emissive_col.r, max(emissive_col.g, emissive_col.b));
    let compressed = emissive_col / (1.0 + e_peak * 1.65);
    let soft_emissive = mix(emissive_col, compressed * 0.55, dist_gate);
    let atten = mix(1.0, (1.0 - fog * 0.90) * 0.45, dist_gate);
    return soft_emissive * atten;
}

// UE4/UE5 Brian Karis analytical Environment BRDF split-sum approximation (energy-conserving IBL).
fn env_brdf_approx(f0: vec3f, roughness: f32, n_dot_v: f32) -> vec3f {
    let c0 = vec4f(-1.0, -0.0275, -0.572, 0.022);
    let c1 = vec4f(1.0, 0.0425, 1.04, -0.04);
    let r = roughness * c0 + c1;
    let a004 = min(r.x * r.x, exp2(-9.28 * n_dot_v)) * r.x + r.y;
    let ab = vec2f(-1.04, 1.04) * a004 + r.zw;
    return max(f0 * ab.x + vec3f(ab.y), vec3f(0.0));
}

fn eval_ibl_ambient(n: vec3f, v: vec3f, albedo: vec3f, roughness: f32, metallic: f32) -> vec3f {
    let up = clamp(n.z * 0.5 + 0.5, 0.0, 1.0);
    // Physical UE5 USkyLightComponent upper + lower hemisphere irradiance + Lumen ground bounce!
    let sky_intensity = clamp(frame.sky_lower_hemi_intensity.w, 0.10, 4.0);
    let sky_scale = sky_intensity / 1.20;
    // Stage 3.2: warmer sand-bounce lower hemisphere (golden bounce onto rocks/hands/canopy undersides).
    let sun_warm = frame.sun_color_exposure.rgb * vec3f(1.14, 0.99, 0.78);
    let sky_upper = mix(frame.sky_horizon_fog.rgb, frame.sky_zenith_time.rgb, smoothstep(0.45, 1.0, up)) * sky_scale;
    let lower_hemi = frame.sky_lower_hemi_intensity.rgb * sun_warm * sky_scale;
    // Calibrated hemisphere diffuse irradiance (brighter upper sky + warm beach bounce for 1P hands & canopy).
    var diff_irrad = mix(lower_hemi * 0.82, sky_upper * 0.56, smoothstep(0.15, 0.85, up));
    // Stage V2.3: diffuse sky ambient from the 9-coeff Sky SH fit of the baked
    // SkyViewLUT (any normal, any biome/time-of-day), keeping a small warm
    // lower-hemisphere sand bounce the SH ground term underweights.
    if (frame.sky_atmo_params.w >= 0.5) {
        let sh_irrad = eval_sky_sh_irradiance(n, normalize(frame.sun_dir_intensity.xyz));
        diff_irrad = max(sh_irrad, vec3f(0.0)) * frame.sky_atmo_params.y + lower_hemi * 0.10;
    }

    let n_dot_v = max(dot(n, v), 0.02);
    let f0 = mix(vec3f(0.04), albedo, metallic);
    let env_brdf = env_brdf_approx(f0, roughness, n_dot_v);
    let f_env = fresnel_schlick_roughness(n_dot_v, f0, roughness);
    let kd = (vec3f(1.0) - f_env) * (1.0 - metallic);

    let refl = reflect(-v, n);
    let env_sharp = select(
        mix(lower_hemi * 0.72, frame.sky_horizon_fog.rgb * 0.58 * sky_scale, clamp(refl.z * 3.0 + 1.0, 0.0, 1.0)),
        sky_gradient_ambient(refl),
        refl.z >= 0.0
    );
    let env_filtered = mix(env_sharp, diff_irrad * 1.35, roughness * roughness);
    let spec_env = env_filtered * env_brdf * 0.82;

    return kd * albedo * diff_irrad + spec_env;
}

// --- Pass 2A: Textured Static / ISM / Skeletal PBR (+ Terrain Vertex Shader) ---
@vertex fn vs_terrain(v: MeshVertIn) -> TerrainVertOut {
    let world = mul_3x4_pos(v.row0, v.row1, v.row2, v.pos);
    let wn = mul_3x4_dir(v.row0, v.row1, v.row2, v.normal);
    let n_len = length(wn);
    var out: TerrainVertOut;
    out.clip = frame.view_proj * vec4f(world, 1.0);
    out.world = world;
    out.normal = select(vec3f(0.0, 0.0, 1.0), wn / n_len, n_len > 1e-5);
    out.uv = v.uv;
    out.tint = v.tint;
    out.mat_params = v.mat_params;
    out.splat_uv = v.pos.xy * landscape_splat_meta.uv_scale_bias.xy + landscape_splat_meta.uv_scale_bias.zw;
    return out;
}

@vertex fn vs_main(v: MeshVertIn) -> MeshVertOut {
    var world = mul_3x4_pos(v.row0, v.row1, v.row2, v.pos);
    if (draw_material.x != 0u && (draw_material.y & MAT_FLAG_WIND_WPO) != 0u) {
        let mat = materials[draw_material.x];
        let height_w = clamp(max(v.pos.z, 0.0) * 0.0025, 0.0, 1.0);
        let wpo_m = eval_wind_wpo(
            world * 0.01,
            height_w,
            clamp(mat.detail_triplanar_wind.w, 0.0, 0.35),
            frame.sky_zenith_time.w,
            vec2<f32>(0.82, 0.57),
        );
        world += wpo_m * 100.0;
    }
    let wn = mul_3x4_dir(v.row0, v.row1, v.row2, v.normal);
    let n_len = length(wn);
    var out: MeshVertOut;
    out.clip = frame.view_proj * vec4f(world, 1.0);
    out.world = world;
    out.normal = select(vec3f(0.0, 0.0, 1.0), wn / n_len, n_len > 1e-5);
    out.uv = v.uv;
    out.tint = v.tint;
    out.mat_params = v.mat_params;
    out.tangent = transform_world_tangent(v.row0, v.row1, v.row2, v.tangent.xyz, v.tangent.w);
    return out;
}

@vertex fn vs_skinned_main(v: SkinnedVertIn) -> MeshVertOut {
    let skinned = eval_skin_pos_nrm_tan(v);
    var world = mul_3x4_pos(v.row0, v.row1, v.row2, skinned[0]);
    if (draw_material.x != 0u && (draw_material.y & MAT_FLAG_WIND_WPO) != 0u) {
        let mat = materials[draw_material.x];
        let height_w = clamp(max(skinned[0].z, 0.0) * 0.0025, 0.0, 1.0);
        let wpo_m = eval_wind_wpo(
            world * 0.01,
            height_w,
            clamp(mat.detail_triplanar_wind.w, 0.0, 0.35),
            frame.sky_zenith_time.w,
            vec2<f32>(0.82, 0.57),
        );
        world += wpo_m * 100.0;
    }
    let wn = mul_3x4_dir(v.row0, v.row1, v.row2, skinned[1]);
    let n_len = length(wn);
    var out: MeshVertOut;
    out.clip = frame.view_proj * vec4f(world, 1.0);
    out.world = world;
    out.normal = select(vec3f(0.0, 0.0, 1.0), wn / n_len, n_len > 1e-5);
    out.uv = v.uv;
    out.tint = v.tint;
    out.mat_params = v.mat_params;
    out.tangent = transform_world_tangent(v.row0, v.row1, v.row2, skinned[2], v.tangent.w);
    return out;
}

// Crisp screen-space bump perturbation from a scalar height value (gives rocks/bark/skin sharp micro-relief!)
fn perturb_normal_screen(world: vec3f, n: vec3f, h: f32, strength: f32) -> vec3f {
    let dpdx_w = dpdx(world);
    let dpdy_w = dpdy(world);
    let dhdx = dpdx(h);
    let dhdy = dpdy(h);
    let r1 = cross(dpdy_w, n);
    let r2 = cross(n, dpdx_w);
    let det = dot(dpdx_w, r1);
    if (abs(det) < 1e-6) {
        return n;
    }
    let surf_grad = sign(det) * (dhdx * r1 + dhdy * r2);
    return normalize(abs(det) * n - strength * surf_grad);
}

// Alpha-clip predicate shared by `fs_zprepass_masked` (depth-only cutout) and `fs_main`
// (skinned, not in Pass 2A). Mirrors the universal path in `shade_mesh_no_discard` via
// `eval_alpha_mask` on the albedo sample (the same sample `assemble_universal_surface`
// receives as `alpha_mask_sample` in `fs_main`), and the legacy path exactly.
fn should_discard_mesh(in: MeshVertOut) -> bool {
    if (draw_material.x != 0u) {
        let mat = materials[draw_material.x];
        let flags = mat.flags_and_swizzle.x;
        let uv_scale = max(mat.coat_wetness_uv.w, 1e-3);
        var raw_alpha = textureSample(albedo_tex, linear_sampler, in.uv * uv_scale).a;
        if ((flags & MAT_FLAG_HAS_ALBEDO_TEX) == 0u && (flags & MAT_FLAG_HAS_ALPHA_MASK_TEX) == 0u) {
            raw_alpha = 1.0;
        }
        return eval_alpha_mask(raw_alpha, mat.base_color_alpha_clip.w, flags, in.clip.xy).y > 0.5;
    }
    let flags = u32(in.mat_params.w + 0.5);
    let alpha_masked = (flags & 1u) != 0u;
    let tex_a = textureSample(albedo_tex, linear_sampler, in.uv).a;
    return alpha_masked && tex_a < max(in.tint.w, 0.28);
}

fn shade_mesh_no_discard(in: MeshVertOut, front_facing: bool) -> vec4f {
    // --- Track 6 Universal Black-Box Material Bridge PBR Path (uniform branch on draw_material.x) ---
    if (draw_material.x != 0u) {
        let mat = materials[draw_material.x];
        let uflags = draw_material.y;
        let v = normalize(-in.world);

        var n_geom = normalize(in.normal);
        var world_tangent = in.tangent;
        let two_sided_u = (uflags & (MAT_FLAG_TWO_SIDED | MAT_FLAG_TWO_SIDED_FOLIAGE)) != 0u;
        if (two_sided_u && dot(n_geom, v) < 0.0) {
            n_geom = -n_geom;
            world_tangent.w = -world_tangent.w;
        } else if (!front_facing && !two_sided_u) {
            n_geom = -n_geom;
            world_tangent.w = -world_tangent.w;
        }

        let uv_scale = max(mat.coat_wetness_uv.w, 1e-3);
        let scaled_uv = in.uv * uv_scale;

        var albedo_sample: vec4<f32>;
        var orm_sample: vec4<f32>;
        var emissive_sample: vec4<f32>;
        var world_normal = n_geom;

        if ((uflags & MAT_FLAG_TRIPLANAR_WORLD_ALIGNED) != 0u) {
            let p_m = in.world * 0.01;
            // Guard against centimeter-scale 0.01 defaults being applied twice onto meter-scale p_m.
            let raw_tri = mat.detail_triplanar_wind.z;
            let tri_scale = select(raw_tri, max(raw_tri * 35.0, 0.35), raw_tri < 0.05);
            albedo_sample = sample_triplanar_rgba(albedo_tex, linear_sampler, p_m, n_geom, tri_scale);
            orm_sample = select(
                vec4<f32>(1.0, 0.5, 0.0, 1.0),
                sample_triplanar_rgba(orm_tex, linear_sampler, p_m, n_geom, tri_scale),
                (uflags & MAT_FLAG_HAS_ORM_TEX) != 0u,
            );
            emissive_sample = select(
                vec4<f32>(0.0),
                sample_triplanar_rgba(emissive_tex, linear_sampler, p_m, n_geom, tri_scale),
                (uflags & MAT_FLAG_HAS_EMISSIVE_TEX) != 0u,
            );
            if ((uflags & MAT_FLAG_HAS_NORMAL_TEX) != 0u) {
                world_normal = sample_triplanar_normal_world(
                    normal_tex,
                    linear_sampler,
                    p_m,
                    n_geom,
                    tri_scale,
                    (uflags & MAT_FLAG_NORMAL_IS_BC5) != 0u,
                    mat.pbr_scalars.w,
                );
            }
        } else {
            albedo_sample = textureSample(albedo_tex, linear_sampler, scaled_uv);
            orm_sample = vec4<f32>(1.0, 0.5, 0.0, 1.0);
            if ((uflags & MAT_FLAG_HAS_ORM_TEX) != 0u) {
                orm_sample = textureSample(orm_tex, linear_sampler, scaled_uv);
            }
            emissive_sample = vec4<f32>(0.0);
            if ((uflags & MAT_FLAG_HAS_EMISSIVE_TEX) != 0u) {
                emissive_sample = textureSample(emissive_tex, linear_sampler, scaled_uv);
            }
            if ((uflags & MAT_FLAG_HAS_NORMAL_TEX) != 0u) {
                let normal_sample = textureSample(normal_tex, linear_sampler, scaled_uv);
                let ts_n = decode_tangent_normal(
                    normal_sample,
                    (uflags & MAT_FLAG_NORMAL_IS_BC5) != 0u,
                    mat.pbr_scalars.w,
                );
                // Real per-vertex tangent TBN (B = cross(N, T) * tangent.w) whenever dot(T, T) > 0.25;
                // falls back to screen-space cotangent derivatives only when vertex tangents are absent/collinear.
                var safe_tangent = vec4f(0.0);
                let tan_len_sq = dot(world_tangent.xyz, world_tangent.xyz);
                if (tan_len_sq > 0.25) {
                    let t_unit = world_tangent.xyz * inverseSqrt(tan_len_sq);
                    let t_ortho = t_unit - n_geom * dot(n_geom, t_unit);
                    let ortho_sq = dot(t_ortho, t_ortho);
                    if (ortho_sq > 1e-4) {
                        safe_tangent = vec4f(t_ortho * inverseSqrt(ortho_sq), world_tangent.w);
                    }
                }
                world_normal = apply_tangent_normal(n_geom, safe_tangent, in.world, scaled_uv, ts_n);
            }
        }

        let surf = assemble_universal_surface(
            mat,
            albedo_sample,
            orm_sample,
            emissive_sample,
            vec4<f32>(1.0),
            vec4<f32>(albedo_sample.a),
            world_normal,
            in.clip.xy,
        );

        let sun_dir = normalize(frame.sun_dir_intensity.xyz);
        let sun_tint = frame.sun_color_exposure.rgb * rayleigh_sun_transmittance(sun_dir);
        let sun_rad = sun_tint * (effective_sun_intensity(frame.sun_dir_intensity.w) * 0.86);
        let cam_dist = length(in.world);
        let legacy_flags = u32(in.mat_params.w + 0.5);
        let is_obelisk = (legacy_flags & 4u) != 0u;
        let is_1p_mesh = cam_dist < 130.0 && !is_obelisk;
        // Never treat 1st-person character skin (`MID_Human_Female_FPV_Colorized_BASEMIC`, Masked) as leaf foliage!
        let lit_uflags = select(uflags, uflags & ~MAT_FLAG_TWO_SIDED_FOLIAGE, is_1p_mesh);
        let is_foliage_mat = (lit_uflags & MAT_FLAG_TWO_SIDED_FOLIAGE) != 0u;

        var shade_n = surf.normal;
        if (is_foliage_mat && cam_dist > 150.0) {
            shade_n = normalize(mix(shade_n, vec3f(0.0, 0.0, 1.0), 0.56));
        }
        var surf_lit = surf;
        surf_lit.normal = shade_n;

        // Stage 3H: calibrated sunlit golden-ochre sandstone rocks (matches UE5 MI_Shared_Rocks macro
        // sandstone blend + Lumen sand bounce: REF sunlit boulders (199,157,103) vs dark gray T_Rock_01_Albedo).
        let has_albedo_tex_u = (uflags & MAT_FLAG_HAS_ALBEDO_TEX) != 0u;
        let has_normal_tex_u = (uflags & MAT_FLAG_HAS_NORMAL_TEX) != 0u;
        let surf_luma = dot(surf_lit.albedo, vec3f(0.299, 0.587, 0.114));
        let surf_grad = abs(dpdx(surf_luma)) + abs(dpdy(surf_luma));
        let bump_fade_u = 1.0 - smoothstep(2200.0, 12000.0, cam_dist);
        let is_untextured_rock = !has_albedo_tex_u && !is_foliage_mat && !is_1p_mesh && !is_obelisk;
        let surf_max = max(surf_lit.albedo.r, max(surf_lit.albedo.g, surf_lit.albedo.b));
        let surf_min = min(surf_lit.albedo.r, min(surf_lit.albedo.g, surf_lit.albedo.b));
        let surf_chroma = surf_max - surf_min;
        let surf_sat = surf_chroma / max(surf_max, 0.001);
        let is_low_grad_rock = surf_grad < 0.030;
        let is_triplanar_rock = (uflags & MAT_FLAG_TRIPLANAR_WORLD_ALIGNED) != 0u;
        let is_textured_rock = has_albedo_tex_u && !is_foliage_mat && !is_1p_mesh && !is_obelisk
            && cam_dist > 150.0
            && (is_triplanar_rock
                || (surf_lit.roughness > 0.35 && surf_lit.metallic < 0.15
                    && (surf_chroma < 0.24 || surf_sat < 0.48)));
        let is_flat_rock = is_textured_rock && is_low_grad_rock;
        var is_rock_surface = false;
        var rock_sun_boost = 1.0;
        if (is_untextured_rock || is_textured_rock) {
            is_rock_surface = true;
            rock_sun_boost = 1.42;
            // Smooth harsh salt-and-pepper normal chatter on MI_Shared_Rocks (HFx 2.02x -> ~1.1x).
            shade_n = normalize(mix(shade_n, n_geom, 0.38));
            surf_lit.normal = shade_n;
            if (is_untextured_rock || is_flat_rock) {
                let p_m = in.world * 0.01;
                let n_med = vnoise_t(vec2f(p_m.x * 0.85 + p_m.y * 0.75, p_m.z * 1.15));
                let n_fine = vnoise_t(p_m.xy * 6.0 + vec2f(p_m.z * 5.0, -p_m.z * 4.0));
                let rock_h = n_med * 0.45 + n_fine * 0.55;
                let bump_str = select(0.30, 0.14, has_normal_tex_u) * bump_fade_u;
                shade_n = perturb_normal_screen(in.world, shade_n, rock_h, bump_str);
                surf_lit.normal = shade_n;
                surf_lit.ao *= mix(0.62, 1.0, smoothstep(-0.20, 0.52, shade_n.z));
                surf_lit.roughness = clamp(0.78 + 0.14 * (1.0 - n_fine), 0.64, 0.94);
                if (is_untextured_rock) {
                    let sandstone = mix(vec3f(0.38, 0.20, 0.072), vec3f(0.76, 0.44, 0.155), clamp(surf_luma * 0.50 + n_med * 0.50, 0.0, 1.0));
                    surf_lit.albedo = mix(surf_lit.albedo, sandstone, 0.86);
                }
            }
            if (!is_untextured_rock) {
                // Stage 3H/3J: rich warm ochre-amber sandstone matching REF rock_sun_L (199,157,103)
                // while preserving green coastal moss patches on top of boulders (no rust-red moss!).
                let moss_keep = smoothstep(-0.005, 0.045, surf_lit.albedo.g - surf_lit.albedo.r);
                let detail_mod = clamp(0.50 + surf_luma * 2.50, 0.36, 1.44);
                let warm_sandstone = vec3f(0.62, 0.325, 0.112) * detail_mod;
                let tinted = clamp(surf_lit.albedo * vec3f(2.45, 1.50, 0.72), vec3f(0.0), vec3f(0.95));
                let rock_col = mix(tinted, warm_sandstone, 0.54);
                let moss_col = clamp(surf_lit.albedo * vec3f(0.95, 1.35, 0.65), vec3f(0.0), vec3f(0.85));
                surf_lit.albedo = mix(rock_col, moss_col, moss_keep * 0.85);
                surf_lit.metallic = min(surf_lit.metallic, 0.04);
                surf_lit.roughness = clamp(surf_lit.roughness, 0.72, 0.94);
            }
        } else if (is_foliage_mat) {
            // Rich tropical sunlit golden-green palms & deep emerald shadows (REF trees_mid 135,125,65).
            surf_lit.albedo = clamp(surf_lit.albedo * vec3f(1.06, 1.02, 0.66), vec3f(0.0), vec3f(0.88));
            surf_lit.roughness = clamp(surf_lit.roughness, 0.66, 0.95);
            surf_lit.subsurface_strength = max(surf_lit.subsurface_strength, 0.78);
        }

        // Fast 1-tap hardware shadow compare for distant foliage (>35 m) vs 7-tap near hex PCF.
        let shadow_n = select(shade_n, n_geom, is_rock_surface);
        var shadow: f32;
        if (is_foliage_mat && cam_dist > 3500.0) {
            let clip_f = frame.sun_view_proj * vec4f(in.world + sun_dir * 8.0, 1.0);
            let ndc_f = clip_f.xyz / max(clip_f.w, 1e-5);
            let edge_f = max(abs(ndc_f.x), abs(ndc_f.y));
            if (edge_f < 0.98 && ndc_f.z > 0.0 && ndc_f.z < 1.0) {
                let uv_f = vec2f(ndc_f.x * 0.5 + 0.5, -ndc_f.y * 0.5 + 0.5);
                let cmp_f = clamp(ndc_f.z - 0.00052, 0.0, 1.0);
                let tap = textureSampleCompareLevel(shadow_map, shadow_sampler, clamp(uv_f, vec2f(0.0), vec2f(1.0)), cmp_f);
                shadow = mix(tap, 1.0, smoothstep(0.84, 0.98, edge_f));
            } else {
                shadow = 1.0;
            }
        } else {
            shadow = sample_shadow(in.world, shadow_n, in.clip.xy);
        }
        if (!is_1p_mesh) {
            shadow *= sample_cloud_shadow_transmittance(in.world, sun_dir);
        }
        if (is_1p_mesh) {
            // First-person character hands: calibrated shaded skin matching REF hands_1p_L (68, 48, 30).
            let rear_sun_block = smoothstep(0.24, 0.78, dot(v, sun_dir));
            shadow *= mix(1.0, 0.42, rear_sun_block);
            surf_lit.albedo = max(surf_lit.albedo, vec3f(0.105, 0.076, 0.050)) * vec3f(1.06, 1.02, 0.96);
            surf_lit.roughness = clamp(surf_lit.roughness, 0.44, 0.72);
            surf_lit.ao = max(surf_lit.ao, 0.80);
            let skin_luma_u = dot(surf_lit.albedo, vec3f(0.299, 0.587, 0.114));
            shade_n = perturb_normal_screen(in.world, shade_n, skin_luma_u, 0.18);
            surf_lit.normal = shade_n;
        }
        let eff_shadow = select(shadow, mix(0.26, 1.0, shadow), is_foliage_mat);

        // Dynamic shoreline wetness when water plane is active.
        var shore_wetness = 0.0;
        if (frame.water_and_cam.y > 0.5) {
            let h_above = in.world.z - frame.water_and_cam.x;
            shore_wetness = smoothstep(-25.0, 8.0, h_above) * (1.0 - smoothstep(18.0, 48.0, h_above));
        }

        // Stage 3H: prevent Obelisk spire HDR emissive blowout (REF obelisk_top (140,166,169) cool
        // veiled metallic silver with subtle crimson core, NOT neon white-purple torch).
        if (is_obelisk) {
            let e_luma = max(surf_lit.emissive.r, max(surf_lit.emissive.g, surf_lit.emissive.b));
            if (e_luma > 0.01) {
                let e_norm = surf_lit.emissive / max(e_luma, 1e-4);
                let e_soft = min(e_luma / (1.0 + e_luma * 2.5), 0.35);
                surf_lit.emissive = e_norm * e_soft * vec3f(0.95, 0.55, 0.62);
            }
            surf_lit.albedo = mix(surf_lit.albedo, vec3f(0.32, 0.38, 0.42), 0.45);
        }

        // Direct GGX + Clear-Coat + Two-Sided Foliage backlit SSS + Wetness + HDR Emissive + Unlit.
        var color = eval_universal_pbr_lighting(
            surf_lit,
            lit_uflags,
            v,
            sun_dir,
            sun_rad * rock_sun_boost * eff_shadow,
            vec3<f32>(0.0),
            shore_wetness,
        );

        var obelisk_core_col = vec3f(0.0);
        if ((uflags & MAT_FLAG_UNLIT) == 0u) {
            let wet = select(
                0.0,
                clamp(shore_wetness * surf_lit.wetness_response, 0.0, 1.0),
                (uflags & MAT_FLAG_WETNESS_RESPONSE) != 0u,
            );
            let wet_albedo = mix(surf_lit.albedo, surf_lit.albedo * 0.58, wet * (1.0 - surf_lit.metallic));
            let wet_rough = clamp(mix(surf_lit.roughness, 0.10, wet * 0.85), 0.04, 1.0);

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
                    color += eval_pbr(
                        wet_albedo,
                        wet_rough,
                        surf_lit.metallic,
                        shade_n,
                        v,
                        to_l / dist,
                        light.color.rgb * (light.direction_intensity.w * atten),
                    );
                }
            }

            // Stage 3H: deep rich crevices on shaded cliffs (matching REF rock_dark_L 112,90,43) + rich foliage depth.
            let rock_ambient_scale = select(
                select(1.0, mix(0.52, 1.0, shadow), is_foliage_mat),
                mix(0.34, 0.84, shadow),
                is_rock_surface,
            );
            color += eval_ibl_ambient(shade_n, v, wet_albedo, wet_rough, surf_lit.metallic) * surf_lit.ao * rock_ambient_scale;
            if (is_1p_mesh) {
                // Physical skin subsurface wrap + live hemisphere beach/sky Lumen GI bounce on 1P hands
                // (calibrated with MAT_FLAG_TWO_SIDED_FOLIAGE cleared so real 1024px skin normals stay crisp!).
                let wrap_skin = clamp((dot(shade_n, sun_dir) + 0.55) / 1.55, 0.0, 1.0);
                color += (surf_lit.albedo / PI) * sun_rad * (0.72 * wrap_skin) * eff_shadow;
                let sky_s = clamp(frame.sky_lower_hemi_intensity.w / 1.20, 0.45, 2.5);
                let hemi_skin = mix(vec3f(0.42, 0.33, 0.22), frame.sky_horizon_fog.rgb, 0.35) * sky_s;
                let up_fill = 0.65 + 0.35 * max(shade_n.z, 0.0);
                color += surf_lit.albedo * hemi_skin * (1.32 * up_fill);
                let rim_skin = pow(clamp(1.0 - max(dot(shade_n, v), 0.0), 0.0, 1.0), 2.6)
                    * clamp(dot(shade_n, sun_dir) * 0.5 + 0.5, 0.0, 1.0);
                color += surf_lit.albedo * sun_rad * vec3f(1.25, 1.04, 0.78) * rim_skin * 0.52 * eff_shadow;
            }
            if (is_obelisk && dot(surf_lit.emissive, vec3f(1.0)) < 1e-3) {
                let core_band = smoothstep(0.62, 0.94, abs(sin(in.world.z * 0.00055))) * (1.0 - abs(shade_n.z));
                obelisk_core_col = vec3f(0.55, 0.14, 0.16) * core_band * 0.45;
                color += obelisk_core_col;
            }
        }

        // Compute aerial fog terms ONCE per fragment (used for both distant emissive & fog composite).
        let fog_terms = aerial_fog_terms(in.world);
        let emissive_total = surf_lit.emissive + obelisk_core_col;
        if (dot(emissive_total, vec3f(1.0)) > 1e-4) {
            color = color - emissive_total + aerial_fog_attenuated_emissive_with_fog(emissive_total, cam_dist, fog_terms.x);
        }
        color = apply_aerial_fog_with_terms(color, in.world, fog_terms);
        return vec4f(color, 1.0);
    }

    // --- Legacy v1 Snapshot / Unbridged Draw Path (draw_material.x == 0u; 100% v1 parity preserved) ---
    let tex = textureSample(albedo_tex, linear_sampler, in.uv);
    let flags = u32(in.mat_params.w + 0.5);
    let alpha_masked = (flags & 1u) != 0u;
    let two_sided = (flags & 2u) != 0u;
    let is_obelisk = (flags & 4u) != 0u;
    let untextured = (flags & 8u) != 0u;

    var n = normalize(in.normal);
    let v = normalize(-in.world);
    if (two_sided && dot(n, v) < 0.0) {
        n = -n;
    } else if (!front_facing && !two_sided) {
        n = -n;
    }

    let albedo_raw = tex.rgb * in.tint.rgb;
    var albedo = albedo_raw;
    var roughness = clamp(in.mat_params.x, 0.14, 0.96);
    let metallic = clamp(in.mat_params.y, 0.0, 1.0);
    let subsurface = in.mat_params.z;
    var cavity_ao = 1.0;

    // Stage 3C.2: legacy rocks/cliffs get +25% direct sun (below) and ~30% shadow-ambient cut.
    var is_rock_surface = false;
    var rock_sun_boost = 1.0;
    if (is_obelisk) {
        // Crisp dark gunmetal-titanium Obelisk armor plating + glowing crimson energy core veins + micro panel seams
        let p_m = in.world * 0.01;
        let panel_h = abs(fract(p_m.z * 0.06) - 0.5) * 2.0;
        let panel_v = abs(fract((p_m.x - p_m.y) * 0.05) - 0.5) * 2.0;
        let micro_plate = abs(fract(p_m.z * 0.22) - 0.5) * 2.0;
        let seam = smoothstep(0.05, 0.14, min(panel_h, panel_v));
        let micro_seam = smoothstep(0.06, 0.16, micro_plate);
        let bevel = smoothstep(0.12, 0.40, abs(n.z));
        let gunmetal = vec3f(0.16, 0.20, 0.24) * (0.64 + 0.36 * seam) * (0.86 + 0.14 * micro_seam);
        albedo = mix(gunmetal, vec3f(0.34, 0.40, 0.46), bevel);
        n = perturb_normal_screen(in.world, n, seam * 0.65 + micro_seam * 0.35, 0.38);
        roughness = mix(0.36, 0.16, seam);
    } else if (untextured && !alpha_masked) {
        is_rock_surface = true;
        rock_sun_boost = 1.25;
        // Stage 3C.2: vibrant warm ochre-amber sandstone (linear RGB ratio 1.00 : 0.64 : 0.25, was olive-grey)!
        let p_m = in.world * 0.01;
        let dist = length(in.world);
        let bump_fade = 1.0 - smoothstep(2200.0, 12000.0, dist);
        let n_med = vnoise_t(vec2f(p_m.x * 0.85 + p_m.y * 0.75, p_m.z * 1.15));
        let n_fine = vnoise_t(p_m.xy * 7.5 + vec2f(p_m.z * 6.5, -p_m.z * 5.0));
        let n_pore = vnoise_t(p_m.xy * 30.0 + vec2f(p_m.z * 26.0, -p_m.z * 22.0));
        let height = n_med * 0.24 + n_fine * 0.38 + n_pore * 0.38;
        n = perturb_normal_screen(in.world, n, height, 0.60 * bump_fade);
        let base_ochre = mix(vec3f(0.34, 0.205, 0.072), vec3f(0.72, 0.46, 0.18), n_med);
        let base_rock = mix(albedo_raw, base_ochre, 0.86);
        let pore_mod = 1.0 + (n_fine - 0.5) * 0.26 + (n_pore - 0.5) * 0.36;
        cavity_ao = mix(0.48, 1.0, smoothstep(-0.20, 0.52, n.z));
        albedo = base_rock * pore_mod;
        roughness = clamp(0.76 + 0.16 * (1.0 - n_fine), 0.58, 0.94);
    } else if (!alpha_masked) {
        // Textured opaque meshes: preserve detailed skin/bark/dinos; enrich low-detail sandstone cliff VTs cleanly
        let luma = dot(tex.rgb, vec3f(0.299, 0.587, 0.114));
        let max_c = max(tex.r, max(tex.g, tex.b));
        let min_c = min(tex.r, min(tex.g, tex.b));
        let chroma = max_c - min_c;
        let sat = chroma / max(max_c, 0.001);
        let tex_grad = abs(dpdx(luma)) + abs(dpdy(luma));
        let dist = length(in.world);
        let bump_fade = 1.0 - smoothstep(2200.0, 12000.0, dist);
        let p_m = in.world * 0.01;
        // Stage 3D.3 (legacy mirror): chroma-based textured-rock detection, no surf_grad gate.
        // dist > 160 already excludes 1P mesh (<130); !alpha_masked excludes foliage cards and
        // the obelisk branch above excludes obelisks; high-chroma pixels (red flowers) stay untouched.
        let is_textured_rock_l = dist > 160.0 && roughness > 0.55 && metallic < 0.12
            && (chroma < 0.14 || sat < 0.30);
        let is_flat_rock_l = is_textured_rock_l && tex_grad < 0.035;
        if (is_textured_rock_l) {
            is_rock_surface = true;
            rock_sun_boost = 1.25;
            // Tint multiplicatively so real texture luminance/detail survives (no sandstone erase).
            albedo = clamp(albedo_raw * vec3f(1.22, 0.90, 0.50), vec3f(0.0), vec3f(1.0));
            if (is_flat_rock_l) {
                // Micro-bump synthesis only on flat/low-grad textured rock.
                let n_med = vnoise_t(vec2f(p_m.x * 0.85 + p_m.y * 0.75, p_m.z * 1.15));
                let n_fine = vnoise_t(p_m.xy * 7.5 + vec2f(p_m.z * 6.5, -p_m.z * 5.0));
                let n_pore = vnoise_t(p_m.xy * 30.0 + vec2f(p_m.z * 26.0, -p_m.z * 22.0));
                cavity_ao = mix(0.48, 1.0, smoothstep(-0.20, 0.52, n.z));
                let rock_h = luma * 0.22 + n_med * 0.20 + n_fine * 0.28 + n_pore * 0.30;
                n = perturb_normal_screen(in.world, n, rock_h, 0.60 * bump_fade);
                roughness = clamp(0.76 + 0.16 * (1.0 - n_fine), 0.58, 0.94);
            }
        } else {
            n = perturb_normal_screen(in.world, n, luma, 0.24 * bump_fade);
        }
    }

    let sun_dir = normalize(frame.sun_dir_intensity.xyz);
    // Warm golden tropical sunlight matching UE5 TheIsland_WP
    let sun_tint = frame.sun_color_exposure.rgb * rayleigh_sun_transmittance(sun_dir);
    let sun_rad = sun_tint * (effective_sun_intensity(frame.sun_dir_intensity.w) * 0.86);
    let cam_dist = length(in.world);
    let is_foliage_leaf = alpha_masked && cam_dist > 150.0;
    let is_1p_mesh = cam_dist < 130.0 && !is_obelisk;

    // UE5 canopy normal transfer (smooths wild per-card foliage normals -> higher structural coherence!)
    let shade_n = select(n, normalize(mix(n, vec3f(0.0, 0.0, 1.0), 0.52)), is_foliage_leaf);
    var shadow = sample_shadow(in.world, shade_n, in.clip.xy);
    if (!is_1p_mesh) {
        shadow *= sample_cloud_shadow_transmittance(in.world, sun_dir);
    }

    var color = vec3f(0.0);
    if (is_foliage_leaf) {
        // UE5 Two-Sided Foliage: warm sunlit golden-lime canopy calibrated to UE5 trees_R luma & std!
        // Stage 3.2: brighter warm yellow-green sunlit fronds + stronger two-sided SSS transmission.
        let foliage_sss = max(subsurface, 0.68);
        let canopy_shadow = mix(0.34, 1.0, shadow);
        let leaf_tinted = mix(albedo, albedo * vec3f(1.18, 1.24, 0.68), 0.52);
        let leaf_albedo = mix(vec3f(0.105, 0.135, 0.042), leaf_tinted, 0.82);
        let wrap_n_dot_l = clamp((dot(shade_n, sun_dir) + 0.80) / 1.80, 0.0, 1.0);
        let two_sided_trans = abs(dot(n, sun_dir)) * 0.26 + 0.18;
        let sss_col = leaf_albedo * vec3f(1.24, 1.30, 0.62);
        color = eval_pbr(leaf_albedo, clamp(roughness, 0.62, 0.94), 0.0, shade_n, v, sun_dir, sun_rad) * canopy_shadow;
        color += sss_col * sun_rad * (foliage_sss * (0.22 * wrap_n_dot_l + 0.12 * two_sided_trans)) * canopy_shadow;
        color += leaf_albedo * vec3f(0.070, 0.090, 0.036) * foliage_sss;
    } else if (is_1p_mesh) {
        // First-person character hands: physical torso/head rear-sun self-occlusion + subtle skin relief + warm beach bounce!
        let skin_luma = dot(tex.rgb, vec3f(0.299, 0.587, 0.114));
        let skin_n = perturb_normal_screen(in.world, shade_n, skin_luma, 0.28);
        let rear_sun_block = smoothstep(0.15, 0.65, dot(v, sun_dir));
        shadow *= mix(1.0, 0.08, rear_sun_block);
        let canopy_occ = mix(1.24, 1.0, shadow);
        // Stage 3B.1: lift 1P hand diffuse floor + warmer skin tint (was too dark smooth brown).
        let skin_albedo = max(albedo, vec3f(0.085, 0.058, 0.041)) * vec3f(1.14, 1.00, 0.91);
        color = eval_pbr(skin_albedo, clamp(roughness, 0.54, 0.82), metallic, skin_n, v, sun_dir, sun_rad) * shadow;
        if (subsurface > 0.01) {
            let wrap_n_dot_l = clamp((dot(skin_n, sun_dir) + 0.40) / 1.40, 0.0, 1.0);
            color += skin_albedo * sun_rad * (subsurface * 0.24 * wrap_n_dot_l) * shadow;
        }
        // Stage 3B.1: warm golden rim on knuckles/fingers + unshadowed beach/sky bounce fill.
        let rim_skin_l = pow(clamp(1.0 - max(dot(skin_n, v), 0.0), 0.0, 1.0), 3.0)
            * clamp(dot(skin_n, sun_dir) * 0.5 + 0.5, 0.0, 1.0);
        color += skin_albedo * sun_rad * vec3f(1.25, 1.02, 0.72) * rim_skin_l * 0.30 * shadow;
        let hemi_skin_l = mix(frame.sky_lower_hemi_intensity.rgb, frame.sky_horizon_fog.rgb, 0.45);
        let up_fill_l = 0.60 + 0.40 * max(skin_n.z, 0.0);
        color += skin_albedo * hemi_skin_l * (0.30 * up_fill_l);
        cavity_ao *= canopy_occ;
        albedo = skin_albedo;
    } else {
        color = eval_pbr(albedo, roughness, metallic, shade_n, v, sun_dir, sun_rad * rock_sun_boost) * shadow;
        if (subsurface > 0.01) {
            let wrap_n_dot_l = clamp((dot(shade_n, sun_dir) + 0.35) / 1.35, 0.0, 1.0);
            color += albedo * sun_rad * rock_sun_boost * (subsurface * 0.14 * wrap_n_dot_l) * shadow;
        }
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
            color += eval_pbr(albedo, roughness, metallic, shade_n, v, to_l / dist, light.color.rgb * (light.direction_intensity.w * atten));
        }
    }

    // Stage 3C.2: cut shadowed ambient/hemisphere fill ~30% on rocks (deep rich shadows).
    let rock_ambient_scale = select(1.0, mix(0.68, 1.0, shadow), is_rock_surface);
    color += eval_ibl_ambient(shade_n, v, albedo, roughness, metallic) * cavity_ao * rock_ambient_scale;
    var obelisk_core_col = vec3f(0.0);
    if (is_obelisk) {
        // Subtle crisp energy-core accent on vertical inner Obelisk facets
        let core_band = smoothstep(0.62, 0.94, abs(sin(in.world.z * 0.00055))) * (1.0 - abs(n.z));
        obelisk_core_col = vec3f(0.55, 0.14, 0.16) * core_band * 0.45;
        color += obelisk_core_col;
    }
    let fog_terms_l = aerial_fog_terms(in.world);
    if (dot(obelisk_core_col, vec3f(1.0)) > 1e-4) {
        color = color - obelisk_core_col + aerial_fog_attenuated_emissive_with_fog(obelisk_core_col, cam_dist, fog_terms_l.x);
    }
    color = apply_aerial_fog_with_terms(color, in.world, fog_terms_l);
    return vec4f(color, 1.0);
}

// Opaque entry: no alpha-clip op in SPIR-V, so hardware Early-Z stays enabled.
@fragment fn fs_main_opaque(in: MeshVertOut, @builtin(front_facing) front_facing: bool) -> @location(0) vec4f {
    return shade_mesh_no_discard(in, front_facing);
}

// Skinned entry (not in Pass 2A): alpha-clip here, then shade.
@fragment fn fs_main(in: MeshVertOut, @builtin(front_facing) front_facing: bool) -> @location(0) vec4f {
    if (should_discard_mesh(in)) {
        discard;
    }
    return shade_mesh_no_discard(in, front_facing);
}

// Pass 2A masked depth-only cutout: one albedo sample + alpha-clip, no shading work.
@fragment fn fs_zprepass_masked(in: MeshVertOut) {
    if (should_discard_mesh(in)) {
        discard;
    }
}

// --- Pass 2B: Multi-Layer Weightmap-Blended Landscape Terrain ---
// Samples @group(1) semantic splat RGBA8 (R=DrySand/Pebbles, G=WetSand, B=Grass/Dirt, A=Rock/Cliff),
// falling back seamlessly to elevation/slope semantic weights on v1 snapshots without weightmaps.
fn triplanar_rock_strata(p_m: vec3f, n: vec3f) -> vec2f {
    let blend = pow(abs(n), vec3f(3.0));
    let w = blend / max(blend.x + blend.y + blend.z, 1e-4);
    // Horizontal sedimentary sandstone bedding + fractured cliff grit across all 3 planes
    let strata_x = vnoise_t(vec2f(p_m.y * 0.42, p_m.z * 1.65)) * 0.58 + vnoise_t(vec2f(p_m.y * 3.8, p_m.z * 8.2)) * 0.42;
    let strata_y = vnoise_t(vec2f(p_m.x * 0.42, p_m.z * 1.65)) * 0.58 + vnoise_t(vec2f(p_m.x * 3.8, p_m.z * 8.2)) * 0.42;
    let strata_z = vnoise_t(p_m.xy * 0.65) * 0.55 + vnoise_t(p_m.xy * 4.5) * 0.45;
    let macro_strata = strata_x * w.x + strata_y * w.y + strata_z * w.z;

    let fine_x = vnoise_t(vec2f(p_m.y * 14.0, p_m.z * 18.0));
    let fine_y = vnoise_t(vec2f(p_m.x * 14.0, p_m.z * 18.0));
    let fine_z = vnoise_t(p_m.xy * 15.0);
    let micro_grit = fine_x * w.x + fine_y * w.y + fine_z * w.z;
    return vec2f(macro_strata, micro_grit);
}

@fragment fn fs_terrain(in: TerrainVertOut) -> @location(0) vec4f {
    let geom_n = normalize(select(in.normal, -in.normal, in.normal.z < 0.0));
    var n = geom_n;
    let v = normalize(-in.world);
    let sun_dir = normalize(frame.sun_dir_intensity.xyz);
    let sun_tint = frame.sun_color_exposure.rgb * rayleigh_sun_transmittance(sun_dir);
    // Stage 3C.2: +25% direct golden sun on terrain (0.85 -> 1.0625) for sunlit-vs-shadow contrast.
    let sun_rad = sun_tint * (effective_sun_intensity(frame.sun_dir_intensity.w) * 1.0625);

    let h_above_water = in.world.z - frame.water_and_cam.x;
    let world_xy_m = in.uv * 4.0;
    let world_p_m = vec3f(world_xy_m, in.world.z * 0.01);
    let macro_n = vnoise_t(world_xy_m * 0.09);

    // Resolve 4-channel semantic weights FIRST so dead layers skip expensive procedural noise/Worley/triplanar ALU!
    var w_dry = 0.0;
    var w_wet = 0.0;
    var w_grass = 0.0;
    var w_rock = 0.0;

    if (landscape_splat_meta.flags.x > 0.5) {
        let tex_dims = max(landscape_splat_meta.flags.yz, vec2f(1.0));
        let clamped_uv = clamp(in.splat_uv, vec2f(0.0), vec2f(1.0));
        let aligned_uv = (clamped_uv * (tex_dims - vec2f(1.0)) + vec2f(0.5)) / tex_dims;
        let splat_raw = textureSample(landscape_splat_tex, landscape_splat_sampler, aligned_uv);
        let w_sum = max(splat_raw.r + splat_raw.g + splat_raw.b + splat_raw.a, 1e-4);
        let ws = splat_raw / w_sum;
        w_dry = ws.r;
        w_wet = ws.g;
        w_grass = ws.b;
        w_rock = ws.a;
    } else {
        // v1 snapshot / weightmap-free fallback: smooth UE5 TheIsland elevation/slope semantic weights.
        let dry_t = smoothstep(14.0, 66.0, h_above_water + (macro_n - 0.5) * 20.0);
        let grass_t = smoothstep(320.0, 640.0, h_above_water + (macro_n - 0.5) * 160.0) * smoothstep(0.66, 0.88, geom_n.z);
        let rock_t = smoothstep(0.88, 0.62, geom_n.z);
        w_rock = rock_t;
        let non_rock = 1.0 - rock_t;
        w_grass = non_rock * grass_t;
        let sand_rem = non_rock * (1.0 - grass_t);
        w_dry = sand_rem * dry_t;
        w_wet = sand_rem * (1.0 - dry_t);
    }

    let dist = length(in.world);
    let near_fade = 1.0 - smoothstep(1400.0, 9000.0, dist);
    let far_relief_fade = 1.0 - smoothstep(14000.0, 38000.0, dist);

    // Shared sand/dirt micro-detail (only evaluated when sand or grass layers are active)
    var mid_n = 0.5;
    var fine_grain = 0.5;
    var micro_grit = 0.5;
    if (w_dry + w_wet + w_grass > 0.005) {
        mid_n = vnoise_t(world_xy_m * 0.75);
    }
    if (w_dry + w_wet > 0.005) {
        fine_grain = vnoise_t(world_xy_m * 78.0);
        if (near_fade > 0.01) {
            micro_grit = vnoise_t(world_xy_m * 195.0 + vec2f(3.7, -5.1));
        }
    }
    let sand_hf = (fine_grain - 0.5) * 0.24 + (micro_grit - 0.5) * 0.42;
    let grain = clamp(1.0 + (mid_n - 0.5) * 0.14 + sand_hf * mix(0.20, 0.72, near_fade), 0.74, 1.18);

    // Layer R: Dry Beach Sand + Organic Tidal Swirl Ripples & Quartz Grain Micro-Relief
    var dry_sand_col = vec3f(0.0);
    var dry_sand_rough = 0.76;
    var sand_h = 0.0;
    if (w_dry > 0.005) {
        var pebble_mask = 0.0;
        if (near_fade > 0.01) {
            let pebble_cell = worley_inv(world_xy_m * 12.5 + vec2f(-2.1, 4.3));
            pebble_mask = smoothstep(0.62, 0.88, pebble_cell) * smoothstep(0.32, 0.76, mid_n);
        }
        let swirl_warp = vnoise_t(world_xy_m * 0.55 + vec2f(2.1, -1.7)) * 3.2;
        let sand_ripple = sin(world_xy_m.x * 2.4 + world_xy_m.y * 1.15 + swirl_warp) * 0.5 + 0.5;
        let damp_streak = smoothstep(0.30, 0.78, vnoise_t(vec2f(world_xy_m.x * 0.35 + swirl_warp * 0.18, world_xy_m.y * 0.90)));
        sand_h = mid_n * 0.16 + fine_grain * 0.34 + micro_grit * 0.24 + sand_ripple * 0.22 + pebble_mask * 0.18;
        let pebble_col = vec3f(0.23, 0.180, 0.135) * (0.85 + 0.30 * fine_grain);
        let dry_sand_base = vec3f(0.325, 0.238, 0.172) * (0.86 + 0.16 * macro_n + 0.12 * damp_streak) * grain;
        dry_sand_col = mix(dry_sand_base, pebble_col, pebble_mask * 0.38 * near_fade);
        dry_sand_rough = mix(0.76, 0.62, pebble_mask * 0.5);
    }

    // Layer G: Wet Shoreline Sand (darker moisture-soaked albedo, glossy damp specular sheen near water_level_z)
    var wet_sand_col = vec3f(0.0);
    var wet_sand_rough = 0.48;
    var wet_h = 0.0;
    if (w_wet > 0.005) {
        let above_sea = smoothstep(-55.0, 10.0, h_above_water);
        let seabed_col = vec3f(0.095, 0.068, 0.044) * grain;
        let wet_shore_col = vec3f(0.155, 0.112, 0.074) * grain;
        wet_sand_col = mix(seabed_col, wet_shore_col, above_sea);
        let shore_sheen = smoothstep(-20.0, 6.0, h_above_water) * (1.0 - smoothstep(22.0, 75.0, h_above_water));
        wet_sand_rough = mix(0.48, 0.14, shore_sheen * select(0.55, 1.0, frame.water_and_cam.y > 0.5));
        wet_h = mid_n * 0.10 + fine_grain * 0.24 + micro_grit * 0.16;
    }

    // Layer B: Lush Tropical Island Grass & Warm Jungle Loam/Dirt (skipped on pure beach sand!)
    var grass_col = vec3f(0.0);
    var grass_rough = 0.86;
    var grass_h = 0.0;
    if (w_grass > 0.005) {
        let grass_patch = vnoise_t(world_xy_m * 1.65 + vec2f(7.3, -4.2));
        let grass_blades = select(
            0.5,
            vnoise_t(world_xy_m * 42.0) * 0.55 + vnoise_t(world_xy_m * 115.0) * 0.45,
            far_relief_fade > 0.01,
        );
        let lush_green = mix(vec3f(0.095, 0.155, 0.036), vec3f(0.175, 0.225, 0.055), clamp(macro_n * 0.6 + grass_patch * 0.4, 0.0, 1.0));
        let jungle_dirt = vec3f(0.18, 0.125, 0.060) * (0.85 + 0.30 * mid_n);
        let dirt_mix = smoothstep(0.22, 0.58, (1.0 - macro_n) * 0.65 + (1.0 - geom_n.z) * 0.55);
        grass_col = mix(lush_green, jungle_dirt, dirt_mix * 0.36) * (0.86 + 0.28 * grass_blades);
        grass_rough = mix(0.86, 0.92, dirt_mix);
        grass_h = grass_patch * 0.28 + grass_blades * 0.72;
    }

    // Layer A: Triplanar Layered Sandstone / Cliff Rock (9-tap triplanar noise skipped on flat sand/grass!)
    var cliff_col = vec3f(0.0);
    var cliff_rough = 0.82;
    var rock_h = 0.0;
    if (w_rock > 0.005) {
        let rock_tri = triplanar_rock_strata(world_p_m, geom_n);
        let cliff_ochre = mix(vec3f(0.32, 0.20, 0.068), vec3f(0.66, 0.42, 0.155), rock_tri.x);
        cliff_col = cliff_ochre * (0.90 + 0.36 * rock_tri.y);
        cliff_rough = clamp(0.76 + 0.16 * (1.0 - rock_tri.y), 0.60, 0.94);
        rock_h = rock_tri.x * 0.52 + rock_tri.y * 0.48;
    }

    // Combine all 4 semantic layers smoothly
    var albedo = dry_sand_col * w_dry + wet_sand_col * w_wet + grass_col * w_grass + cliff_col * w_rock;
    var roughness = dry_sand_rough * w_dry + wet_sand_rough * w_wet + grass_rough * w_grass + cliff_rough * w_rock;
    // Extra shoreline wet darkening + sheen band smoothly along water_level_z when water is active
    if (frame.water_and_cam.y > 0.5) {
        let tidal_wet = smoothstep(-25.0, 8.0, h_above_water) * (1.0 - smoothstep(32.0, 115.0, h_above_water)) * (1.0 - w_rock * 0.75);
        albedo = mix(albedo, albedo * vec3f(0.58, 0.56, 0.55), tidal_wet * 0.52);
        roughness = mix(roughness, 0.16, tidal_wet * 0.80);
    }

    let combined_h = sand_h * w_dry + wet_h * w_wet + grass_h * w_grass + rock_h * w_rock;
    let bump_strength = (0.24 * w_dry + 0.12 * w_wet + 0.34 * w_grass + 0.52 * w_rock) * near_fade
        + (0.14 * w_dry + 0.10 * w_wet + 0.18 * w_grass + 0.28 * w_rock) * far_relief_fade;
    n = perturb_normal_screen(in.world, geom_n, combined_h, bump_strength);

    let cavity_ao = mix(1.0, mix(0.68, 1.0, smoothstep(-0.15, 0.55, n.z)), w_rock);
    let shadow = sample_shadow(in.world, n, in.clip.xy) * sample_cloud_shadow_transmittance(in.world, sun_dir);
    var color = eval_pbr(albedo, clamp(roughness, 0.12, 0.96), 0.0, n, v, sun_dir, sun_rad) * shadow;
    // Stage 3H: warm multi-bounce sunlit sand Lumen GI in shadows (yellow sand * cyan sky was turning
    // shadows dark swamp-green; adding warm sand bounce restores rich warm-brown UE5 palm shadows!).
    let sand_ambient_scale = mix(0.36, 1.0, shadow) * cavity_ao;
    let warm_lumen_bounce = albedo * sun_tint * vec3f(0.11, 0.082, 0.052) * (1.0 - shadow) * cavity_ao;
    color += eval_ibl_ambient(n, v, albedo, clamp(roughness, 0.12, 0.96), 0.0) * sand_ambient_scale + warm_lumen_bounce;
    color = apply_aerial_fog(color, in.world);
    return vec4f(color, 1.0);
}

// --- Pass 3: Depth-Gated Atmospheric Sky Dome + Crisp Volumetric Perlin-Worley Cumulus Clouds ---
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

// Crisp partly-cloudy Perlin-Worley cumulus billows with band-limited anti-aliasing (4x faster light march!)
fn sample_cloud_macro(cuv: vec2f) -> f32 {
    let base_shape = fbm_t(cuv * 0.68 + vec2f(0.4, -0.9));
    let billow_macro = worley_inv(cuv * 1.45 + vec2f(2.1, 3.4));
    return clamp((base_shape * 0.58 + billow_macro * 0.42 - 0.36) * 3.8, 0.0, 1.0);
}

fn sample_cloud_density(cuv: vec2f, detail_aa: f32) -> f32 {
    let warp = vec2f(vnoise_t(cuv * 0.60 + vec2f(3.1, -2.4)), vnoise_t(cuv * 0.60 + vec2f(-4.2, 6.1))) - vec2f(0.5);
    let q = cuv + warp * 0.42;
    let base_shape = fbm_t(q * 0.68 + vec2f(0.4, -0.9));
    let billow_macro = worley_inv(q * 1.45 + vec2f(2.1, 3.4));
    let billow_mid = worley_inv(q * 3.45 + vec2f(-1.7, 5.2));
    let fine_erode = fbm_t(q * 8.5 + vec2f(4.3, -2.9));
    let macro_field = base_shape * 0.58 + billow_macro * 0.42;
    let eroded = macro_field
        - (1.0 - billow_mid) * (0.16 * mix(0.45, 1.0, detail_aa))
        - (1.0 - fine_erode) * (0.10 * detail_aa);
    return clamp((eroded - 0.36) * mix(3.4, 4.8, detail_aa), 0.0, 1.0);
}

fn eval_sky_and_clouds(ray_dir: vec3f) -> vec3f {
    var sky = sky_gradient(ray_dir);
    let sun_dir = normalize(frame.sun_dir_intensity.xyz);
    let sun_cos = max(dot(ray_dir, sun_dir), 0.0);

    let elev = max(ray_dir.z, 0.0);
    let t_cloud = 1.45 / (elev + 0.16);
    let drift = vec2f(frame.sky_zenith_time.w * 0.0015, frame.sky_zenith_time.w * 0.0008);
    let cuv = ray_dir.xy * t_cloud * 0.46 + drift + vec2f(1.2, 0.7);
    let detail_aa = 1.0 - smoothstep(0.004, 0.013, length(fwidth(cuv)));

    if (ray_dir.z > 0.015) {
        let d0 = sample_cloud_density(cuv, detail_aa);
        if (d0 > 0.005) {
            // Fast 2-step macro light march toward sun for bold volumetric shadow bellies & crisp white sunlit puffs!
            let step_uv = sun_dir.xy * 0.18;
            let d1 = sample_cloud_macro(cuv + step_uv);
            let d2 = sample_cloud_macro(cuv + step_uv * 2.8);
            let opt_depth = d1 * 0.65 + d2 * 0.45;

            let beer = exp(-opt_depth * 2.45);
            let powder = 1.0 - exp(-d0 * 4.2);
            let hg_phase = 0.78 + 0.55 * pow(sun_cos, 5.0) + 0.40 * pow(sun_cos, 24.0);
            let direct_lit = clamp(beer * mix(0.55, 1.32, powder) * hg_phase, 0.0, 1.45);

            // Stage V2.3: sunlit cumulus radiance from the physical sun
            // transmittance x soft-capped sun intensity; shadowed bellies from
            // the SkyViewLUT zenith radiance (legacy constants only pre-bake).
            let cloud_shadow = select(
                vec3f(0.36, 0.43, 0.50),
                sample_sky_view_lut(vec3f(0.0, 0.0, 1.0), sun_dir) * frame.sky_atmo_params.x * 1.6 + vec3f(0.10, 0.12, 0.14),
                frame.sky_atmo_params.w >= 0.5,
            );
            let cloud_lit = select(
                vec3f(2.02, 1.96, 1.86) * frame.sun_color_exposure.rgb,
                frame.sun_color_exposure.rgb * sample_transmittance_lut(sun_dir) * effective_sun_intensity(frame.sun_dir_intensity.w) * vec3f(0.62),
                frame.sky_atmo_params.w >= 0.5,
            );
            let cloud_col = mix(cloud_shadow, cloud_lit, clamp(direct_lit, 0.0, 1.0))
                + vec3f(0.22, 0.20, 0.16) * max(direct_lit - 1.0, 0.0);

            let horizon_fade = smoothstep(0.015, 0.14, elev);
            let alpha = smoothstep(0.03, mix(0.62, 0.36, detail_aa), d0) * 0.98 * horizon_fade;
            sky = mix(sky, cloud_col, alpha);
        }
    }
    return sky;
}

fn eval_water_sky_refl(ray_dir: vec3f) -> vec3f {
    let sky = sky_gradient(ray_dir);
    // Rich dark coastal treeline & cliff reflection across grazing lagoon angles (matches UE5 lagoon!)
    let tree_band = smoothstep(0.42, 0.04, ray_dir.z);
    let treeline_col = vec3f(0.082, 0.155, 0.135);
    var refl = mix(sky * 0.78, treeline_col, tree_band * 0.72);
    let t_cloud = 1.45 / (ray_dir.z + 0.16);
    let cuv = ray_dir.xy * t_cloud * 0.46 + vec2f(1.2, 0.7);
    let c = smoothstep(0.42, 0.66, fbm_t(cuv * 0.6));
    refl = mix(refl, vec3f(0.78, 0.82, 0.80), c * 0.35 * smoothstep(0.14, 0.40, ray_dir.z));
    return refl;
}

@fragment fn fs_sky(in: SkyOut) -> @location(0) vec4f {
    let p_near = frame.inv_view_proj * vec4f(in.ndc, 1.0, 1.0);
    let p_far = frame.inv_view_proj * vec4f(in.ndc, 0.0005, 1.0);
    let ray_dir = normalize(p_far.xyz / p_far.w - p_near.xyz / p_near.w);
    // Pure Rayleigh/Mie atmospheric sky dome; Pass 3B (`volumetric_clouds.wgsl`) composites real 3D raymarched clouds over this!
    return vec4f(sky_gradient(ray_dir), 1.0);
}

// --- Pass 4: Depth-Aware Physically-Based Coastal Lagoon Water ---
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

// Smooth directional lagoon wind swells + subtle foreshortened capillary ripples (no noisy sparkle!)
fn water_wave_grad(p_m: vec2f, t: f32) -> vec2f {
    var g = vec2f(0.0);
    let d0 = vec2f(0.92, 0.38);
    let ph0 = dot(p_m, d0) * 1.15 + t * 1.10;
    g += d0 * (cos(ph0) * 0.026);

    let d1 = vec2f(-0.35, 0.94);
    let ph1 = dot(p_m, d1) * 2.10 + t * 1.45;
    g += d1 * (cos(ph1) * 0.020);

    let d2 = vec2f(0.97, -0.24);
    let ph2 = dot(p_m, d2) * 3.85 + t * 1.95;
    g += d2 * (cos(ph2) * 0.015);

    let d3 = vec2f(-0.68, -0.73);
    let ph3 = dot(p_m, d3) * 6.40 + t * 2.30;
    g += d3 * (cos(ph3) * 0.010);

    let eps = 0.14;
    let p_cap = vec2f(p_m.x * 1.9, p_m.y * 0.95) + vec2f(t * 0.25, -t * 0.18);
    let c0 = vnoise_t(p_cap);
    let cx = vnoise_t(p_cap + vec2f(eps, 0.0));
    let cy = vnoise_t(p_cap + vec2f(0.0, eps));
    g += vec2f(cx - c0, cy - c0) * (0.065 / eps);
    return g;
}

// Pass 4 writes ONLY HDR alpha = 0.0 on depth-passing water pixels so HDR RGB retains the
// pristine underwater seabed + above-water trees/cliffs/sky for true Pass 5 SSR & refraction!
@fragment fn fs_water(in: WaterOut) -> @location(0) vec4f {
    return vec4f(0.0, 0.0, 0.0, 0.0);
}

// --- Pass 5: True Water SSR + Underwater Refraction + ACES Filmic Post ---
@group(0) @binding(0) var hdr_input: texture_2d<f32>;
@group(0) @binding(1) var post_sampler: sampler;
@group(0) @binding(2) var<uniform> post_frame: FrameUniform;
@group(0) @binding(3) var slate_input: texture_2d<f32>;
@group(2) @binding(2) var post_shadow_map: texture_depth_2d;
@group(2) @binding(3) var post_shadow_sampler: sampler_comparison;
@group(2) @binding(4) var post_shadow_map_near: texture_depth_2d;
@group(2) @binding(6) var post_cloud_weather_map: texture_2d<f32>;
@group(2) @binding(7) var post_cloud_weather_sampler: sampler;
// Stage V2.3: same physical SkyAtmosphere LUTs as @group(0) bindings 8/9/10
// (the frame bind group is bound at @group(2) for the post pipelines).
@group(2) @binding(8) var post_sky_view_lut: texture_2d<f32>;
@group(2) @binding(9) var post_transmittance_lut: texture_2d<f32>;
@group(2) @binding(10) var post_sky_lut_sampler: sampler;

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

fn post_sample_sky_view_lut(dir: vec3f, sun_dir: vec3f) -> vec3f {
    let uv = sky_view_lut_uv(sun_frame_dir(normalize(dir), sun_dir));
    return textureSampleLevel(post_sky_view_lut, post_sky_lut_sampler, uv, 0.0).rgb;
}

fn post_sample_transmittance_lut(sun_dir: vec3f) -> vec3f {
    let mu = clamp(normalize(sun_dir).z, 0.0, 1.0);
    let uv = vec2f(1.0 - sqrt(mu), 0.008);
    return textureSampleLevel(post_transmittance_lut, post_sky_lut_sampler, uv, 0.0).rgb;
}

fn post_sky_gradient(ray_dir: vec3f) -> vec3f {
    // Stage V2.3: identical physical LUT sky as `sky_gradient` (water reflections).
    if (post_frame.sky_atmo_params.w >= 0.5) {
        let sun_dir = normalize(post_frame.sun_dir_intensity.xyz);
        let dir = normalize(ray_dir);
        var col = post_sample_sky_view_lut(dir, sun_dir) * post_frame.sky_atmo_params.x;
        let sun_cos = max(dot(dir, sun_dir), 0.0);
        let disc = pow(sun_cos, 700.0) * effective_sun_intensity(post_frame.sun_dir_intensity.w) * post_frame.sky_atmo_params.z;
        col += post_frame.sun_color_exposure.rgb * post_sample_transmittance_lut(sun_dir) * disc;
        // Water-reflection path only: cap to the legacy gradient magnitude the
        // tuned Fresnel/reflection weights were calibrated against.
        return min(col, vec3f(0.95));
    }
    let sky_gain = clamp(post_frame.sky_lower_hemi_intensity.w / 1.20, 0.25, 2.5);
    // Stage 3.2: match sky_gradient zenith softening (bright warm-pale, not dark saturated cyan).
    let sky_zenith = mix(post_frame.sky_zenith_time.rgb, post_frame.sky_horizon_fog.rgb, 0.30) * sky_gain * 1.14 + vec3f(0.012, 0.016, 0.008);
    let sky_horizon = post_frame.sky_horizon_fog.rgb * sky_gain;
    let sky_mid = mix(sky_horizon, sky_zenith, 0.42);
    let elev = clamp(ray_dir.z, 0.0, 1.0);
    let sun_dir = normalize(post_frame.sun_dir_intensity.xyz);
    let sun_cos = max(dot(ray_dir, sun_dir), 0.0);
    var sky = mix(sky_horizon, sky_mid, smoothstep(0.0, 0.22, elev));
    sky = mix(sky, sky_zenith, smoothstep(0.16, 0.78, elev));
    let horizon_glow = pow(1.0 - elev, 4.0) * 0.24;
    sky += post_frame.sun_color_exposure.rgb * (horizon_glow * (0.48 + 0.52 * pow(sun_cos, 3.0)));
    let mie = pow(sun_cos, 12.0) * 0.16 + pow(sun_cos, 220.0) * 2.4;
    sky += post_frame.sun_color_exposure.rgb * mie;
    return sky;
}

fn post_sample_shadow_water(world_pos: vec3f) -> f32 {
    let sun_dir = normalize(post_frame.sun_dir_intensity.xyz);
    let biased_n = world_pos + vec3f(0.0, 0.0, 4.0) + sun_dir * 3.0;
    let clip_n = post_frame.sun_view_proj_near * vec4f(biased_n, 1.0);
    let ndc_n = clip_n.xyz / max(clip_n.w, 1e-5);
    let edge_n = max(abs(ndc_n.x), abs(ndc_n.y));
    if (edge_n < 0.92 && ndc_n.z > 0.0 && ndc_n.z < 1.0) {
        let uv_n = vec2f(ndc_n.x * 0.5 + 0.5, -ndc_n.y * 0.5 + 0.5);
        return textureSampleCompareLevel(post_shadow_map_near, post_shadow_sampler, uv_n, clamp(ndc_n.z - 0.00035, 0.0, 1.0));
    }
    let biased_f = world_pos + vec3f(0.0, 0.0, 10.0) + sun_dir * 7.0;
    let clip_f = post_frame.sun_view_proj * vec4f(biased_f, 1.0);
    let ndc_f = clip_f.xyz / max(clip_f.w, 1e-5);
    let edge_f = max(abs(ndc_f.x), abs(ndc_f.y));
    if (edge_f < 0.96 && ndc_f.z > 0.0 && ndc_f.z < 1.0) {
        let uv_f = vec2f(ndc_f.x * 0.5 + 0.5, -ndc_f.y * 0.5 + 0.5);
        return textureSampleCompareLevel(post_shadow_map, post_shadow_sampler, uv_f, clamp(ndc_f.z - 0.00050, 0.0, 1.0));
    }
    return 1.0;
}

fn post_sample_cloud_shadow_transmittance(world_pos_cm: vec3f, sun_dir: vec3f) -> f32 {
    if (sun_dir.z <= 0.03) {
        return 1.0;
    }
    let pos_m = world_pos_cm * 0.01;
    let cam_alt_m = clamp(post_frame.water_and_cam.z * 0.01, -50.0, 10000.0);
    let pos_alt_m = cam_alt_m + pos_m.z;
    let bot_m = max(post_frame.fog_start_cloud_bounds.y, 100.0);
    let top_m = max(post_frame.fog_start_cloud_bounds.z, bot_m + 200.0);
    let thick_m = top_m - bot_m;
    let inv_sz = 1.0 / max(sun_dir.z, 0.12);
    let t_low = max((bot_m + thick_m * 0.22 - pos_alt_m) * inv_sz, 0.0);
    let t_high = max((bot_m + thick_m * 0.62 - pos_alt_m) * inv_sz, 0.0);

    let time_s = post_frame.sky_zenith_time.w;
    let wind_drift = vec2f(time_s * 9.5, time_s * 5.2) * 0.35;
    let uv0 = (pos_m.xy + sun_dir.xy * t_low + wind_drift) * (1.0 / 36000.0);
    let uv1 = (pos_m.xy + sun_dir.xy * t_high + wind_drift) * (1.0 / 36000.0);

    let w0 = textureSampleLevel(post_cloud_weather_map, post_cloud_weather_sampler, uv0, 0.0);
    let w1 = textureSampleLevel(post_cloud_weather_map, post_cloud_weather_sampler, uv1, 0.0);
    let cov = smoothstep(0.54, 0.94, w0.r * 0.62 + w1.r * 0.38);
    let rain_boost = 1.0 + (w0.b * 0.6 + w1.b * 0.4) * 0.35;
    let trans = exp(-cov * 0.30 * rain_boost);
    let sun_fade = smoothstep(0.03, 0.18, sun_dir.z);
    return mix(1.0, clamp(trans, 0.78, 1.0), sun_fade);
}

// Full-lagoon deterministic SSR raymarch against reversed-Z scene_depth_tex (reaches 320 m+ trees, cliffs & sky!)
fn trace_water_ssr(world_pos: vec3f, refl_dir: vec3f, dims: vec2f) -> vec4f {
    let dir = normalize(vec3f(refl_dir.xy, max(refl_dir.z, 0.004)));
    let surf_dist = length(world_pos);
    let ray_len = clamp(max(surf_dist * 7.5, 22000.0), 12000.0, 48000.0);
    var prev_t = 0.0;
    for (var i = 1; i <= 20; i++) {
        let u = f32(i) / 20.0;
        let t = 80.0 + ray_len * u * u;
        let sample_w = world_pos + dir * t;
        let clip = post_frame.view_proj * vec4f(sample_w, 1.0);
        if (clip.w <= 1.0) {
            prev_t = t;
            continue;
        }
        let ndc = clip.xyz / clip.w;
        let uv = vec2f(ndc.x * 0.5 + 0.5, 0.5 - ndc.y * 0.5);
        if (uv.x < 0.004 || uv.x > 0.996 || uv.y < 0.004 || uv.y > 0.996) {
            break;
        }
        let px = vec2i(clamp(uv * dims, vec2f(0.0), dims - vec2f(1.0)));
        let scene_z = textureLoad(scene_depth_tex, px, 0);
        if (scene_z > ndc.z && scene_z > 1e-6) {
            var lo = max(prev_t, 80.0);
            var hi = t;
            var hit_uv = uv;
            var hit_z = scene_z;
            for (var b = 0; b < 2; b++) {
                let mid = 0.5 * (lo + hi);
                let mc = post_frame.view_proj * vec4f(world_pos + dir * mid, 1.0);
                if (mc.w > 1.0) {
                    let mndc = mc.xyz / mc.w;
                    let muv = vec2f(mndc.x * 0.5 + 0.5, 0.5 - mndc.y * 0.5);
                    let mpx = vec2i(clamp(muv * dims, vec2f(0.0), dims - vec2f(1.0)));
                    let mz = textureLoad(scene_depth_tex, mpx, 0);
                    if (mz > mndc.z && mz > 1e-6) {
                        hi = mid;
                        hit_uv = muv;
                        hit_z = mz;
                    } else {
                        lo = mid;
                    }
                }
            }
            let h_ndc = vec2f(hit_uv.x * 2.0 - 1.0, 1.0 - hit_uv.y * 2.0);
            let hit_clip = post_frame.inv_view_proj * vec4f(h_ndc, hit_z, 1.0);
            let hit_w = hit_clip.xyz / hit_clip.w;
            let hit_above_water = hit_w.z - post_frame.water_and_cam.x;
            // Strictly reflect above-water geometry (trees, cliffs, boulders) — NEVER underwater seabed!
            if (hit_above_water > 18.0 && length(hit_w) > surf_dist * 0.92) {
                let hpx = vec2i(clamp(hit_uv * dims, vec2f(0.0), dims - vec2f(1.0)));
                let s0 = textureLoad(hdr_input, hpx, 0);
                if (s0.a > 0.5) {
                    let inv_h = 1.0 / dims.y;
                    let s_up = textureSampleLevel(hdr_input, post_sampler, clamp(hit_uv + vec2f(0.0, -2.5 * inv_h), vec2f(0.002), vec2f(0.998)), 0.0);
                    let s_dn = textureSampleLevel(hdr_input, post_sampler, clamp(hit_uv + vec2f(0.0, 2.5 * inv_h), vec2f(0.002), vec2f(0.998)), 0.0);
                    let rgb = s0.rgb * 0.5 + select(s0.rgb, s_up.rgb, s_up.a > 0.5) * 0.25 + select(s0.rgb, s_dn.rgb, s_dn.a > 0.5) * 0.25;
                    let edge_fade = smoothstep(0.0, 0.06, hit_uv.x) * smoothstep(1.0, 0.94, hit_uv.x)
                        * smoothstep(0.0, 0.06, hit_uv.y) * smoothstep(1.0, 0.92, hit_uv.y);
                    return vec4f(rgb, edge_fade);
                }
            }
        }
        prev_t = t;
    }
    return vec4f(0.0, 0.0, 0.0, 0.0);
}

fn eval_water_composite(px: vec2i, uv: vec2f, bg_hdr: vec3f, dims: vec2f) -> vec3f {
    let ndc = vec2f(uv.x * 2.0 - 1.0, 1.0 - uv.y * 2.0);
    let p_near = post_frame.inv_view_proj * vec4f(ndc, 1.0, 1.0);
    let p_far = post_frame.inv_view_proj * vec4f(ndc, 0.0005, 1.0);
    let ray_dir = normalize(p_far.xyz / p_far.w - p_near.xyz / p_near.w);
    if (ray_dir.z >= -1e-4) {
        return bg_hdr;
    }
    let water_z = post_frame.water_and_cam.x;
    let t_hit = water_z / ray_dir.z;
    let world_pos = ray_dir * t_hit;

    let bg_depth = textureLoad(scene_depth_tex, px, 0);
    var water_depth_cm = 1800.0;
    if (bg_depth > 1e-6) {
        let bg_clip = post_frame.inv_view_proj * vec4f(ndc, bg_depth, 1.0);
        let bg_world = bg_clip.xyz / bg_clip.w;
        water_depth_cm = max(world_pos.z - bg_world.z, 0.0);
    }

    let p_m = world_pos.xy * 0.01;
    let dist_m = length(world_pos) * 0.01;
    let t = post_frame.sky_zenith_time.w;
    // Smooth glossy lagoon ripples (preserves crisp SSR treeline/shore structure & high SSIM!)
    let grad = water_wave_grad(p_m, t) * (0.48 / (1.0 + dist_m * 0.008));
    let n = normalize(vec3f(-grad.x, -grad.y, 1.0));

    let v = normalize(-world_pos);
    let n_dot_v = max(dot(n, v), 0.03);
    let fresnel = 0.02 + 0.98 * pow(1.0 - n_dot_v, 4.4);

    // Real Screen-Space Reflection of trees, far beach, rocks, Obelisk + real HDR sky/cloud reflection fallback!
    let refl_dir = reflect(-v, n);
    let ssr = trace_water_ssr(world_pos, refl_dir, dims);
    var sky_refl = post_sky_gradient(vec3f(refl_dir.xy, max(refl_dir.z, 0.02))) * 0.54;
    // Project distant sky reflection ray into screen space to mirror actual rendered cumulus clouds!
    let sky_clip = post_frame.view_proj * vec4f(world_pos + refl_dir * 90000.0, 1.0);
    if (sky_clip.w > 1.0) {
        let s_ndc = sky_clip.xyz / sky_clip.w;
        let s_uv = vec2f(s_ndc.x * 0.5 + 0.5, 0.5 - s_ndc.y * 0.5);
        if (s_uv.x > 0.01 && s_uv.x < 0.99 && s_uv.y > 0.01 && s_uv.y < 0.99) {
            let s_px = vec2i(clamp(s_uv * dims, vec2f(0.0), dims - vec2f(1.0)));
            let s_z = textureLoad(scene_depth_tex, s_px, 0);
            if (s_z <= 1e-6) {
                let s_hdr = textureSampleLevel(hdr_input, post_sampler, s_uv, 0.0).rgb;
                sky_refl = min(s_hdr, vec3f(1.35)) * 0.52;
            }
        }
    }
    let refl_col = mix(sky_refl, ssr.rgb * 0.62, ssr.a * 0.84);

    // Real underwater seabed refraction with deeper turquoise coastal lagoon absorption!
    let refr_uv = clamp(uv + grad * (0.006 * clamp(water_depth_cm * 0.005, 0.0, 1.0)), vec2f(0.001), vec2f(0.999));
    let refr_px = vec2i(clamp(refr_uv * dims, vec2f(0.0), dims - vec2f(1.0)));
    let refr_sample = textureLoad(hdr_input, refr_px, 0);
    let seabed_hdr = select(bg_hdr, refr_sample.rgb, refr_sample.a < 0.5);

    let absorb = exp(-water_depth_cm * vec3f(0.017, 0.0076, 0.0052));
    let deep_scatter = vec3f(0.015, 0.095, 0.152);
    let refr_col = seabed_hdr * absorb + deep_scatter * (vec3f(1.0) - absorb);

    let sun_dir = normalize(post_frame.sun_dir_intensity.xyz);
    let h = normalize(v + sun_dir);
    let n_dot_h = max(dot(n, h), 0.0);
    let sun_spec = (pow(n_dot_h, 220.0) * 1.4 + pow(n_dot_h, 28.0) * 0.05)
        * post_frame.sun_color_exposure.rgb * effective_sun_intensity(post_frame.sun_dir_intensity.w);
    let shadow = post_sample_shadow_water(world_pos) * post_sample_cloud_shadow_transmittance(world_pos, sun_dir);

    var shore_foam = 0.0;
    if (water_depth_cm < 46.0) {
        let foam_cell = worley_inv(p_m * 3.2 + vec2f(t * 0.14, -t * 0.09));
        let foam_wisp = vnoise_t(p_m * 1.9 - vec2f(t * 0.08, t * 0.06));
        let outer_feather = smoothstep(44.0, 4.0, water_depth_cm);
        let inner_feather = smoothstep(0.0, 5.5, water_depth_cm);
        let surf_band = outer_feather * inner_feather;
        shore_foam = surf_band * smoothstep(0.22, 0.76, foam_cell * 0.45 + foam_wisp * 0.55 + outer_feather * 0.32);
    }
    let foam_col = vec3f(0.84, 0.87, 0.87) * mix(0.68, 1.0, shadow);

    let refl_weight = clamp(0.22 + fresnel * 0.58, 0.22, 0.72);
    var col = mix(refr_col, refl_col, refl_weight) + sun_spec * shadow;
    col = mix(col, foam_col, shore_foam * 0.62);

    // Subtle high-frequency wind capillary shimmer (preserves SSR & shoreline SSIM!)
    let micro_cap = vnoise_t(vec2f(p_m.x * 26.0, p_m.y * 8.0) + vec2f(t * 0.4, -t * 0.25));
    col *= (1.0 + (micro_cap - 0.5) * 0.08);

    let edge_alpha = smoothstep(0.0, 14.0, water_depth_cm);
    return mix(bg_hdr, col, max(edge_alpha, shore_foam * 0.62));
}

// Exact UE 5.8.3 ACES filmic pipeline (Mode B), ported verbatim from
// `combine_lut/aces.rs::film_tonemap` at UE defaults (6500K, tint 0, black clip 0,
// white clip 0.04): sRGB->AP0 -> RRT glow -> RRT red modifier -> AP0->ACEScg ->
// RRT 0.96 desat -> log10 -> chained piecewise-quadratic log splines (8+14 segs)
// -> 0.02084201*(10^y - 0.02) -> blue correction (lum^-0.0189) -> AP1->sRGB ODT.
// Returns linear sRGB; caller encodes sRGB (hardware for *UnormSrgb targets,
// else linear_to_srgb_ch) exactly once. Defaults make white-balance identity.
// Segment selection unrolled (identical breakpoints/coefficients to aces.rs;
// avoids dynamic array indexing in the hot post pass).
fn ue58_spline_stage1(x: f32) -> f32 {
    if (x <= -5.2601776) { return -4.0; }
    if (x >= 4.6738124) { return 4.0; }
    var y = 0.0;
    y = select(y, -4.0 + 0.0 * (x - -5.2601776) + 0.1859704 * (x - -5.2601776) * (x - -5.2601776), x >= -5.2601776 && x < -3.7550275);
    y = select(y, -3.5786884 + 0.5598269 * (x - -3.7550275) + 0.4037789 * (x - -3.7550275) * (x - -3.7550275), x >= -3.7550275 && x < -2.2498775);
    y = select(y, -1.8213133 + 1.7753224 * (x - -2.2498775) + -0.0748505 * (x - -2.2498775) * (x - -2.2498775), x >= -2.2498775 && x < -0.7447275);
    y = select(y, 0.6812412 + 1.55 * (x - -0.7447275) + -0.1858337 * (x - -0.7447275) * (x - -0.7447275), x >= -0.7447275 && x < 1.0614525);
    y = select(y, 2.8745775 + 0.8787017 * (x - 1.0614525) + -0.1921294 * (x - 1.0614525) * (x - 1.0614525), x >= 1.0614525 && x < 1.9657348);
    y = select(y, 3.5120625 + 0.5312232 * (x - 1.9657348) + -0.1931468 * (x - 1.9657348) * (x - 1.9657348), x >= 1.9657348 && x < 2.8676324);
    y = select(y, 3.8340621 + 0.1828259 * (x - 2.8676324) + -0.0501051 * (x - 2.8676324) * (x - 2.8676324), x >= 2.8676324 && x < 3.7752604);
    y = select(y, 3.958724 + 0.0918723 * (x - 3.7752604) + -0.0511224 * (x - 3.7752604) * (x - 3.7752604), x >= 3.7752604 && x < 4.6738124);
    return y;
}

fn ue58_spline_stage2(x: f32) -> f32 {
    if (x <= -2.5406237) { return -1.6989699602127075; }
    if (x >= 3.0024767) { return 1.6812411546707153 + 0.04 * (x - 3.0024767); }
    var y = 0.0;
    y = select(y, -1.69897 + 0.0 * (x - -2.5406237) + 0.5217727 * (x - -2.5406237) * (x - -2.5406237), x >= -2.5406237 && x < -2.0803573);
    y = select(y, -1.5884351 + 0.4803088 * (x - -2.0803573) + 0.0654487 * (x - -2.0803573) * (x - -2.0803573), x >= -2.0803573 && x < -1.6200908);
    y = select(y, -1.3535 + 0.5405565 * (x - -1.6200908) + 0.2726047 * (x - -1.6200908) * (x - -1.6200908), x >= -1.6200908 && x < -1.1598244);
    y = select(y, -1.04695 + 0.7914981 * (x - -1.1598244) + 0.1239113 * (x - -1.1598244) * (x - -1.1598244), x >= -1.1598244 && x < -0.699558);
    y = select(y, -0.6564 + 0.9055625 * (x - -0.699558) + 0.0858646 * (x - -0.699558) * (x - -0.699558), x >= -0.699558 && x < -0.2392916);
    y = select(y, -0.22141 + 0.9846037 * (x - -0.2392916) + -0.0171163 * (x - -0.2392916) * (x - -0.2392916), x >= -0.2392916 && x < 0.2209748);
    y = select(y, 0.228144 + 0.9688476 * (x - 0.2209748) + 0.0338417 * (x - 0.2209748) * (x - 0.2209748), x >= 0.2209748 && x < 0.6812412);
    y = select(y, 0.6812412 + 1.0 * (x - 0.6812412) + -0.194835 * (x - 0.6812412) * (x - 0.6812412), x >= 0.6812412 && x < 1.0128464);
    y = select(y, 0.9914219 + 0.8707834 * (x - 1.0128464) + -0.201689 * (x - 1.0128464) * (x - 1.0128464), x >= 1.0128464 && x < 1.3444514);
    y = select(y, 1.258 + 0.7370213 * (x - 1.3444514) + -0.4769833 * (x - 1.3444514) * (x - 1.3444514), x >= 1.3444514 && x < 1.6760565);
    y = select(y, 1.44995 + 0.4206811 * (x - 1.6760565) + -0.2760046 * (x - 1.6760565) * (x - 1.6760565), x >= 1.6760565 && x < 2.0076616);
    y = select(y, 1.5591 + 0.2376321 * (x - 2.0076616) + -0.1391391 * (x - 2.0076616) * (x - 2.0076616), x >= 2.0076616 && x < 2.3392665);
    y = select(y, 1.6226 + 0.1453536 * (x - 2.3392665) + -0.0922631 * (x - 2.3392665) * (x - 2.3392665), x >= 2.3392665 && x < 2.6708717);
    y = select(y, 1.6606545 + 0.0841638 * (x - 2.6708717) + -0.0665909 * (x - 2.6708717) * (x - 2.6708717), x >= 2.6708717 && x < 3.0024767);
    return y;
}

fn ue58_rrt_glow(c_in: vec3f) -> vec3f {
    let r = c_in.r;
    let g = c_in.g;
    let b = c_in.b;
    let spr = sqrt((b - g) * (b - g) + (g - r) * (g - r) + (r - b) * (r - b));
    let t = r + g + b + 1.75 * spr;
    if (t == 0.0) { return c_in; }
    let avg = t / 3.0;
    let mx = max(r, max(g, b));
    let mn = min(r, min(g, b));
    let sat = (max(mx, 1e-10) - max(mn, 1e-10)) / max(mx, 0.01);
    let u = (sat - 0.4) * 5.0;
    let w = max(1.0 - 0.5 * abs(u), 0.0);
    let sgn = select(select(-1.0, 1.0, u > 0.0), 0.0, u == 0.0);
    let amt0 = 0.025 * (1.0 + sgn * (1.0 - w * w));
    var amt = amt0;
    if (avg > 0.05333333) { amt = amt0 * (0.24 / t - 0.5); }
    if (avg > 0.16) { amt = 0.0; }
    return c_in * (1.0 + amt);
}

fn ue58_rrt_red_modifier(c_in: vec3f) -> vec3f {
    let r = c_in.r;
    let g = c_in.g;
    let b = c_in.b;
    let num = 1.7320507764816284 * (g - b);
    let den = 2.0 * r - g - b;
    var h: f32;
    if (den == 0.0 && num < 0.0) {
        h = -0.6666667461395264;
    } else if (den == 0.0 && num >= 0.0) {
        h = 4.6666669845581055;
    } else {
        let a = atan(num / den);
        var ang = a;
        if (den < 0.0 && num >= 0.0) { ang = a + 3.141592653589793; }
        if (den < 0.0 && num < 0.0) { ang = a - 3.141592653589793; }
        h = ang * 1.6976526975631714 + 2.0;
    }
    let hc = clamp(h, 0.0, 4.0);
    let seg = i32(min(hc, 3.0));
    let t = hc - f32(seg);
    let s1 = select(0.0, 1.0, seg == 1);
    let s2 = select(0.0, 1.0, seg == 2);
    let s3 = select(0.0, 1.0, seg == 3);
    let d338 = s1 * 0.75;
    let d340 = s1 * 0.25;
    let d345 = s1 + 0.5;
    let d346 = -1.5 - d338;
    let d348 = 1.0 - d340;
    let c0 = d345 * s2 + (0.25 - s1);
    let c1 = d346 * s2 + d338;
    let c2 = d338 - d338 * s2;
    let c3 = d348 * s2 + d340;
    let k0 = (-0.25 - c0) * s3 + c0;
    let k1 = (0.75 - c1) * s3 + c1;
    let k2 = (-0.75 - c2) * s3 + c2;
    let k3 = (0.25 - c3) * s3 + c3;
    let hadj = k0 * t * t * t + k1 * t * t + k2 * t + k3;
    let mx = max(r, max(g, b));
    let mn = min(r, min(g, b));
    let sat2 = (max(mx, 1e-10) - max(mn, 1e-10)) / max(mx, 0.01);
    let r3 = r + hadj * 0.18 * sat2 * (0.03 - r);
    return vec3f(max(r3, 0.0), max(g, 0.0), max(b, 0.0));
}

fn ue58_film_tonemap(rgb_in: vec3f) -> vec3f {
    let x = max(rgb_in, vec3f(0.0));
    let ap0_0 = 0.43963298201560974 * x.x + 0.38298869132995605 * x.y + 0.1773783266544342 * x.z;
    let ap0_1 = 0.08977644145488739 * x.x + 0.8134394288063049 * x.y + 0.09678412973880768 * x.z;
    let ap0_2 = 0.017541170120239258 * x.x + 0.11154655367136002 * x.y + 0.8709122538566589 * x.z;
    var ap0_ = vec3f(ap0_0, ap0_1, ap0_2);
    var c = ue58_rrt_red_modifier(ue58_rrt_glow(ap0_));
    let ap1raw_0 = 1.4514392614364624 * c.x + -0.2365107536315918 * c.y + -0.21492856740951538 * c.z;
    let ap1raw_1 = -0.07655377686023712 * c.x + 1.17622971534729 * c.y + -0.09967592358589172 * c.z;
    let ap1raw_2 = 0.008316148072481155 * c.x + -0.006032449658960104 * c.y + 0.9977163076400757 * c.z;
    var ap1raw_ = vec3f(ap1raw_0, ap1raw_1, ap1raw_2);
    let ap1_sat_in = max(ap1raw_, vec3f(0.0));
    let cs_0 = 0.970889151096344 * ap1_sat_in.x + 0.02696327120065689 * ap1_sat_in.y + 0.0021475807297974825 * ap1_sat_in.z;
    let cs_1 = 0.010889148339629173 * ap1_sat_in.x + 0.9869632720947266 * ap1_sat_in.y + 0.0021475807297974825 * ap1_sat_in.z;
    let cs_2 = 0.010889148339629173 * ap1_sat_in.x + 0.02696327120065689 * ap1_sat_in.y + 0.96214759349823 * ap1_sat_in.z;
    var cs_ = vec3f(cs_0, cs_1, cs_2);
    let lg = (log2(max(cs_, vec3f(1.1754943508222875e-38))) * 0.3010299956639812);
    let v = vec3f(
        exp2(ue58_spline_stage2(ue58_spline_stage1(lg.r)) * 3.321928094887362),
        exp2(ue58_spline_stage2(ue58_spline_stage1(lg.g)) * 3.321928094887362),
        exp2(ue58_spline_stage2(ue58_spline_stage1(lg.b)) * 3.321928094887362),
    );
    let out_pre = v * 0.020842017605900764 - vec3f(0.0004168403393123299);
    let lum = max(
        v.r * 0.005673795938491821 + v.g * 0.014049223624169827 + v.b * 0.001118997810408473 - 0.0004168403393123299,
        1e-10,
    );
    let f = pow(lum, -0.018899977207183838);
    let scaled = out_pre * f;
    let srgb_0 = 1.6047533750534058 * scaled.x + -0.531080961227417 * scaled.y + -0.07367248833179474 * scaled.z;
    let srgb_1 = -0.10208246111869812 * scaled.x + 1.108134150505066 * scaled.y + -0.006051670294255018 * scaled.z;
    let srgb_2 = -0.003267111722379923 * scaled.x + -0.07275542616844177 * scaled.y + 1.0760225057601929 * scaled.z;
    var srgb_ = vec3f(srgb_0, srgb_1, srgb_2);
    return clamp(srgb_, vec3f(0.0), vec3f(1.0));
}

fn linear_to_srgb_ch(x: f32) -> f32 {
    let c = clamp(x, 0.0, 1.0);
    if (c <= 0.0031308) {
        return c * 12.92;
    }
    return 1.055 * pow(c, 1.0 / 2.4) - 0.055;
}

fn linear_to_srgb(c: vec3f) -> vec3f {
    return vec3f(
        linear_to_srgb_ch(c.r),
        linear_to_srgb_ch(c.g),
        linear_to_srgb_ch(c.b),
    );
}

fn luma_perceptual(c: vec3f) -> f32 {
    return sqrt(max(dot(c, vec3f(0.299, 0.587, 0.114)), 0.0));
}

fn post_world_from_px(px: vec2i, dims: vec2f) -> vec3f {
    let z = textureLoad(scene_depth_tex, px, 0);
    let uv = (vec2f(px) + vec2f(0.5)) / dims;
    let ndc = vec2f(uv.x * 2.0 - 1.0, 1.0 - uv.y * 2.0);
    let clip = post_frame.inv_view_proj * vec4f(ndc, max(z, 1e-6), 1.0);
    return clip.xyz / clip.w;
}

// Normal-aware 8-tap horizon SSAO/GTAO from reversed-Z depth buffer:
// ZERO false darkening on flat beach slopes (dot(dir, surf_n) == 0), crisp contact AO on boulders, crevices & 1P fingers!
fn eval_ssao(px: vec2i, uv: vec2f, center_depth: f32, dims: vec2f) -> f32 {
    if (center_depth <= 0.0004) {
        return 1.0;
    }
    let c_world = post_world_from_px(px, dims);
    let cam_dist = length(c_world);
    if (cam_dist > 14000.0) {
        return 1.0;
    }
    // Reconstruct true geometric surface normal from neighboring depth texels (zero false slope occlusion!)
    let px_r = min(px + vec2i(1, 0), vec2i(dims) - vec2i(1));
    let px_d = min(px + vec2i(0, 1), vec2i(dims) - vec2i(1));
    let p_r = post_world_from_px(px_r, dims);
    let p_d = post_world_from_px(px_d, dims);
    var surf_n = cross(p_d - c_world, p_r - c_world);
    let n_len = length(surf_n);
    if (n_len < 1e-5) {
        return 1.0;
    }
    surf_n = surf_n / n_len;
    if (dot(surf_n, -c_world) < 0.0) {
        surf_n = -surf_n;
    }

    let world_rad = mix(7.0, 52.0, smoothstep(80.0, 600.0, cam_dist));
    let px_rad = clamp((world_rad / max(cam_dist, 30.0)) * dims.y * 0.72, 3.0, 24.0);

    var occ = 0.0;
    let dirs = array<vec2f, 8>(
        vec2f(1.0, 0.0),
        vec2f(-1.0, 0.0),
        vec2f(0.0, 1.0),
        vec2f(0.0, -1.0),
        vec2f(0.707, 0.707),
        vec2f(-0.707, 0.707),
        vec2f(0.707, -0.707),
        vec2f(-0.707, -0.707),
    );
    for (var i = 0; i < 8; i++) {
        let tap_px = vec2i(clamp(vec2f(px) + dirs[i] * px_rad, vec2f(0.0), dims - vec2f(1.0)));
        let tap_z = textureLoad(scene_depth_tex, tap_px, 0);
        if (tap_z > center_depth) {
            let t_world = post_world_from_px(tap_px, dims);
            let diff = t_world - c_world;
            let d = length(diff);
            if (d > 2.5 && d < world_rad * 2.4) {
                let elev = dot(diff / d, surf_n);
                // Strictly require occluder to rise ABOVE the local tangent plane (> 0.22)!
                if (elev > 0.22) {
                    let falloff = 1.0 - d / (world_rad * 2.4);
                    occ += (elev - 0.22) * falloff;
                }
            }
        }
    }
    let ao_intensity = clamp(post_frame.post_params.z, 0.0, 2.0);
    // Ease close-range viewmodel SSAO (<1.3 m) so 1P fingers keep crisp creases without pitch-dark self-crushing.
    let near_1p_ease = mix(0.38, 1.0, smoothstep(45.0, 140.0, cam_dist));
    let ao = 1.0 - clamp(occ * 0.28 * ao_intensity * near_1p_ease, 0.0, 0.42);
    let dist_fade = 1.0 - smoothstep(6000.0, 14000.0, cam_dist);
    return mix(1.0, ao, dist_fade);
}

fn eval_post_mapped(in: PostOut) -> vec3f {
    let dims = vec2f(post_frame.water_and_cam.w, post_frame.viewport_and_lights.x);
    let inv_dims = vec2f(1.0) / dims;
    let px = vec2i(clamp(in.clip.xy, vec2f(0.0), dims - vec2f(1.0)));
    let raw = textureLoad(hdr_input, px, 0);
    var hdr = raw.rgb;

    if (raw.a < 0.5 && post_frame.water_and_cam.y > 0.5) {
        hdr = eval_water_composite(px, in.uv, hdr, dims);
    } else {
        // Surgical perceptual-luma FXAA on strong silhouette & foliage-cutout edges
        let nw = textureSampleLevel(hdr_input, post_sampler, in.uv + vec2f(-0.5, -0.5) * inv_dims, 0.0).rgb;
        let ne = textureSampleLevel(hdr_input, post_sampler, in.uv + vec2f(0.5, -0.5) * inv_dims, 0.0).rgb;
        let sw = textureSampleLevel(hdr_input, post_sampler, in.uv + vec2f(-0.5, 0.5) * inv_dims, 0.0).rgb;
        let se = textureSampleLevel(hdr_input, post_sampler, in.uv + vec2f(0.5, 0.5) * inv_dims, 0.0).rgb;
        let lc = luma_perceptual(hdr);
        let l_nw = luma_perceptual(nw);
        let l_ne = luma_perceptual(ne);
        let l_sw = luma_perceptual(sw);
        let l_se = luma_perceptual(se);
        let l_min = min(lc, min(min(l_nw, l_ne), min(l_sw, l_se)));
        let l_max = max(lc, max(max(l_nw, l_ne), max(l_sw, l_se)));
        let contrast = l_max - l_min;
        if (contrast > max(0.085, l_max * 0.18)) {
            var dir = vec2f(
                -((l_nw + l_ne) - (l_sw + l_se)),
                (l_nw + l_sw) - (l_ne + l_se)
            );
            let dir_reduce = max((l_nw + l_ne + l_sw + l_se) * 0.03125, 0.0078125);
            let rcp_dir_min = 1.0 / (min(abs(dir.x), abs(dir.y)) + dir_reduce);
            dir = clamp(dir * rcp_dir_min, vec2f(-1.5), vec2f(1.5)) * inv_dims;
            let a = textureSampleLevel(hdr_input, post_sampler, in.uv + dir * (-0.30), 0.0).rgb;
            let b = textureSampleLevel(hdr_input, post_sampler, in.uv + dir * 0.30, 0.0).rgb;
            let aa_col = 0.5 * (a + b);
            let aa_w = smoothstep(0.085, 0.30, contrast) * 0.36;
            hdr = mix(hdr, aa_col, aa_w);
        }

        // Physical screen-space contact AO (grounds boulders, cliffs, tree trunks & 1P hands!)
        let center_depth = textureLoad(scene_depth_tex, px, 0);
        let ssao = eval_ssao(px, in.uv, center_depth, dims);
        hdr *= ssao;

        // Subtle 4-tap physical highlight bloom driven by live APostProcessVolume BloomIntensity
        // (normalized so UE5's 0.675 multi-pass pyramid default does not wash out 4-tap bloom).
        let raw_bloom = clamp(post_frame.post_params.y, 0.0, 2.0);
        let bloom_weight = raw_bloom / (1.0 + raw_bloom * 3.5);
        let b0 = textureSampleLevel(hdr_input, post_sampler, in.uv + vec2f(-2.5, -2.5) * inv_dims, 0.0).rgb;
        let b1 = textureSampleLevel(hdr_input, post_sampler, in.uv + vec2f(2.5, -2.5) * inv_dims, 0.0).rgb;
        let b2 = textureSampleLevel(hdr_input, post_sampler, in.uv + vec2f(-2.5, 2.5) * inv_dims, 0.0).rgb;
        let b3 = textureSampleLevel(hdr_input, post_sampler, in.uv + vec2f(2.5, 2.5) * inv_dims, 0.0).rgb;
        let bloom_avg = (max(b0 - vec3f(0.85), vec3f(0.0)) + max(b1 - vec3f(0.85), vec3f(0.0))
            + max(b2 - vec3f(0.85), vec3f(0.0)) + max(b3 - vec3f(0.85), vec3f(0.0))) * 0.25;
        hdr += bloom_avg * bloom_weight;
    }

    let raw_sun = max(post_frame.sun_dir_intensity.w, 0.0);
    let ev_bias = post_frame.post_params.x;
    var exposure = post_frame.sun_color_exposure.w;
    if (raw_sun > 4.5) {
        // UE5 physical daylight sun_intensity (8.0..11.4) expects eye-adaptation compensation;
        // APostProcessVolume::AutoExposureBias (+0.78) is a post-adaptation trim, not raw exposure!
        let sun_adapt_ev = -0.45 * log2(raw_sun / 4.0);
        let trim_ev = clamp(ev_bias, -2.5, 2.5) * select(1.0, 0.35, ev_bias > 0.0);
        exposure = clamp(1.08 * exp2(sun_adapt_ev + trim_ev), 0.15, 3.5);
    }
    // UE 5.8.3 spline maps mid-grey 0.18 -> 0.104 linear vs Narkowicz 0.145 (ratio 1.39x);
    // preserve the prior exposure calibration across both exposure branches.
    exposure *= 1.39;
    return ue58_film_tonemap(max(hdr * exposure, vec3f(0.0)));
}

@fragment fn fs_post(in: PostOut) -> @location(0) vec4f {
    let mapped = eval_post_mapped(in);
    // Output target is Rgba8UnormSrgb so hardware performs exact linear -> sRGB encoding!
    return vec4f(mapped, 1.0);
}

// --- Pass 6: Direct SwapChain ACES Tonemap + Native UE5 Slate HUD Alpha Composite ---
@fragment fn fs_post_composite(in: PostOut) -> @location(0) vec4f {
    let mapped = eval_post_mapped(in);
    // D3D12 flip-model swapchains are typically linear UNORM where UE5 outputs sRGB-encoded pixels.
    let encode_srgb = post_frame.viewport_and_lights.w > 0.5;
    let scene_col = select(mapped, linear_to_srgb(mapped), encode_srgb);

    let slate = textureSample(slate_input, post_sampler, in.uv);
    let blend_mode = u32(post_frame.viewport_and_lights.z + 0.5);
    let sa = clamp(slate.a, 0.0, 1.0);

    var out_rgb: vec3f;
    if (blend_mode == 0u) {
        // Straight alpha (non-premultiplied RGBA8 Slate overlay)
        out_rgb = mix(scene_col, slate.rgb, sa);
    } else if (blend_mode == 1u) {
        // Premultiplied alpha (UE5 Slate rendered over [0, 0, 0, 0])
        out_rgb = clamp(slate.rgb + scene_col * (1.0 - sa), vec3f(0.0), vec3f(1.0));
    } else if (blend_mode == 2u) {
        // UE5 adaptive over [0,0,0,0]: premultiplied alpha when alpha > 0, plus RGB-only fallback
        // if a Slate pass wrote color with CW_RGB leaving alpha == 0.
        let max_rgb = max(slate.r, max(slate.g, slate.b));
        if (sa > 0.002) {
            out_rgb = clamp(slate.rgb + scene_col * (1.0 - sa), vec3f(0.0), vec3f(1.0));
        } else if (max_rgb > 0.004) {
            out_rgb = slate.rgb;
        } else {
            out_rgb = scene_col;
        }
    } else {
        // Mode 3: UE5 Slate transmittance over [0,0,0,1] clear (BF_Zero, BF_InverseSourceAlpha)!
        // Untouched background stays [0,0,0,1] -> transmittance=1.0 -> scene_col.
        // Translucent dark hotbar boxes reduce alpha -> scene_col * sa + slate.rgb!
        // Opaque icons & text drive alpha -> 0 -> slate.rgb, with CW_RGB fallback when sa ~= 1.
        let max_rgb = max(slate.r, max(slate.g, slate.b));
        if (sa < 0.996) {
            out_rgb = clamp(slate.rgb + scene_col * sa, vec3f(0.0), vec3f(1.0));
        } else if (max_rgb > 0.001) {
            out_rgb = slate.rgb;
        } else {
            out_rgb = scene_col;
        }
    }
    return vec4f(out_rgb, 1.0);
}
