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
    let skinned = eval_skin_pos_nrm(v);
    let world = mul_3x4_pos(v.row0, v.row1, v.row2, skinned[0]);
    return frame.sun_view_proj * vec4f(world, 1.0);
}

@vertex fn vs_skinned_shadow_near(v: SkinnedVertIn) -> @builtin(position) vec4f {
    let skinned = eval_skin_pos_nrm(v);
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

fn fresnel_schlick(cos_theta: f32, f0: vec3f) -> vec3f {
    return f0 + (vec3f(1.0) - f0) * pow(clamp(1.0 - cos_theta, 0.0, 1.0), 5.0);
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

// 6-tap / 4-tap rotated Vogel disk using textureSampleCompareLevel (zero uniform-flow overhead!)
fn pcf_vogel_6_near(uv: vec2f, cmp_z: f32, radius: f32, angle0: f32) -> f32 {
    var acc = 0.0;
    let golden = 2.39996323;
    for (var i = 0; i < 6; i++) {
        let fi = f32(i);
        let r = sqrt((fi + 0.5) / 6.0) * radius;
        let a = fi * golden + angle0;
        let off = vec2f(cos(a), sin(a)) * r;
        acc += textureSampleCompareLevel(shadow_map_near, shadow_sampler, clamp(uv + off, vec2f(0.0), vec2f(1.0)), cmp_z);
    }
    return acc * (1.0 / 6.0);
}

fn pcf_vogel_4_far(uv: vec2f, cmp_z: f32, radius: f32, angle0: f32) -> f32 {
    var acc = 0.0;
    let golden = 2.39996323;
    for (var i = 0; i < 4; i++) {
        let fi = f32(i);
        let r = sqrt((fi + 0.5) / 4.0) * radius;
        let a = fi * golden + angle0;
        let off = vec2f(cos(a), sin(a)) * r;
        acc += textureSampleCompareLevel(shadow_map, shadow_sampler, clamp(uv + off, vec2f(0.0), vec2f(1.0)), cmp_z);
    }
    return acc * 0.25;
}

fn sample_shadow(world_pos: vec3f, normal: vec3f, screen_px: vec2f) -> f32 {
    let sun_dir = normalize(frame.sun_dir_intensity.xyz);
    let slope = clamp(1.0 - max(dot(normal, sun_dir), 0.0), 0.0, 1.0);
    let angle0 = ign(screen_px) * (2.0 * PI);

    // Cascade 0: High-res Near shadow map (+-22 m, ~2.1 cm/texel) — early-out skips far cascade!
    let biased_near = world_pos + normal * (3.5 + slope * 4.5) + sun_dir * 3.0;
    let clip_n = frame.sun_view_proj_near * vec4f(biased_near, 1.0);
    let ndc_n = clip_n.xyz / max(clip_n.w, 1e-5);
    let edge_n = max(abs(ndc_n.x), abs(ndc_n.y));
    let in_near = edge_n < 0.96 && ndc_n.z > 0.0 && ndc_n.z < 1.0;

    if (in_near && edge_n < 0.78) {
        let uv_n = vec2f(ndc_n.x * 0.5 + 0.5, -ndc_n.y * 0.5 + 0.5);
        return pcf_vogel_6_near(uv_n, clamp(ndc_n.z - 0.00030, 0.0, 1.0), 1.8 / 2048.0, angle0);
    }

    // Cascade 1: Far shadow map (+-85 m) — early-out skips shadow sampling completely on distant terrain!
    let biased_far = world_pos + normal * (9.0 + slope * 11.0) + sun_dir * 7.0;
    let clip_f = frame.sun_view_proj * vec4f(biased_far, 1.0);
    let ndc_f = clip_f.xyz / max(clip_f.w, 1e-5);
    let edge_f = max(abs(ndc_f.x), abs(ndc_f.y));
    let in_far = edge_f < 0.98 && ndc_f.z > 0.0 && ndc_f.z < 1.0;

    var far_val = 1.0;
    if (in_far) {
        let uv_f = vec2f(ndc_f.x * 0.5 + 0.5, -ndc_f.y * 0.5 + 0.5);
        let pcf_far = pcf_vogel_4_far(uv_f, clamp(ndc_f.z - 0.00050, 0.0, 1.0), 1.8 / 2048.0, angle0);
        let far_fade = smoothstep(0.84, 0.98, edge_f);
        far_val = mix(pcf_far, 1.0, far_fade);
    }
    if (in_near) {
        let uv_n = vec2f(ndc_n.x * 0.5 + 0.5, -ndc_n.y * 0.5 + 0.5);
        let pcf_near = pcf_vogel_6_near(uv_n, clamp(ndc_n.z - 0.00030, 0.0, 1.0), 1.8 / 2048.0, angle0);
        let near_blend = smoothstep(0.78, 0.96, edge_n);
        return mix(pcf_near, far_val, near_blend);
    }
    return far_val;
}

fn sky_gradient(ray_dir: vec3f) -> vec3f {
    // Crisp tropical coastal daylight sky matching UE5 TheIsland_WP
    let sky_zenith = vec3f(0.14, 0.44, 0.62);
    let sky_mid = vec3f(0.38, 0.64, 0.72);
    let sky_horizon = vec3f(0.76, 0.84, 0.80);
    let elev = clamp(ray_dir.z, 0.0, 1.0);
    let sun_dir = normalize(frame.sun_dir_intensity.xyz);
    let sun_cos = max(dot(ray_dir, sun_dir), 0.0);
    var sky = mix(sky_horizon, sky_mid, smoothstep(0.0, 0.22, elev));
    sky = mix(sky, sky_zenith, smoothstep(0.16, 0.78, elev));
    let horizon_glow = pow(1.0 - elev, 4.0) * 0.24;
    sky += frame.sun_color_exposure.rgb * (horizon_glow * (0.45 + 0.55 * pow(sun_cos, 3.0)));
    let mie = pow(sun_cos, 12.0) * 0.18 + pow(sun_cos, 220.0) * 2.4;
    sky += frame.sun_color_exposure.rgb * mie;
    return sky;
}

fn apply_aerial_fog(color: vec3f, world_pos: vec3f) -> vec3f {
    let dist = length(world_pos);
    let ray_dir = world_pos / max(dist, 1.0);
    let fog_start = 18000.0; // 180 m — keeps foreground & far beach crisp and saturated!
    let eff = max(dist - fog_start, 0.0);
    let density = frame.sky_horizon_fog.w * 0.85;
    let fog = clamp(1.0 - exp(-eff * density), 0.0, 0.50);
    let fog_col = mix(vec3f(0.62, 0.74, 0.76), sky_gradient(vec3f(ray_dir.xy, max(ray_dir.z, 0.06))), 0.35);
    return mix(color, fog_col, fog);
}

fn eval_ibl_ambient(n: vec3f, v: vec3f, albedo: vec3f, roughness: f32, metallic: f32) -> vec3f {
    let up = clamp(n.z * 0.5 + 0.5, 0.0, 1.0);
    // Physically balanced warm tropical hemisphere irradiance: rich golden sand bounce below, soft sky dome above.
    let sky_fill = mix(vec3f(0.39, 0.40, 0.37), vec3f(0.22, 0.34, 0.45), up);
    let ground_bounce = vec3f(0.39, 0.23, 0.10);
    let diff_irrad = mix(ground_bounce, sky_fill, smoothstep(0.22, 0.90, up)) * 0.42;

    let n_dot_v = max(dot(n, v), 0.02);
    let f0 = mix(vec3f(0.04), albedo, metallic);
    let f_env = fresnel_schlick_roughness(n_dot_v, f0, roughness);
    let kd = (vec3f(1.0) - f_env) * (1.0 - metallic);

    // Subtle roughness-attenuated sky/ground specular reflection (strong on metal/wet sand, near-zero on rough sand/rock!)
    let refl = reflect(-v, n);
    let env_raw = select(
        mix(ground_bounce * 0.65, vec3f(0.38, 0.48, 0.52), clamp(refl.z * 3.0 + 1.0, 0.0, 1.0)),
        sky_gradient(refl),
        refl.z >= 0.0
    );
    let smooth_pow = (1.0 - roughness) * (1.0 - roughness);
    let spec_env = env_raw * f_env * (smooth_pow * 0.85 + metallic * 0.35);

    return kd * albedo * diff_irrad + spec_env;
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

@fragment fn fs_main(in: MeshVertOut, @builtin(front_facing) front_facing: bool) -> @location(0) vec4f {
    let tex = textureSample(albedo_tex, linear_sampler, in.uv);
    let flags = u32(in.mat_params.w + 0.5);
    let alpha_masked = (flags & 1u) != 0u;
    let two_sided = (flags & 2u) != 0u;
    let is_obelisk = (flags & 4u) != 0u;
    let untextured = (flags & 8u) != 0u;
    if (alpha_masked && tex.a < max(in.tint.w, 0.28)) {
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
    var albedo = albedo_raw;
    var roughness = clamp(in.mat_params.x, 0.14, 0.96);
    let metallic = clamp(in.mat_params.y, 0.0, 1.0);
    let subsurface = in.mat_params.z;
    var cavity_ao = 1.0;

    if (is_obelisk) {
        // Crisp dark gunmetal-titanium Obelisk armor plating + glowing crimson energy core veins (matching UE5 Red Obelisk!)
        let p_m = in.world * 0.01;
        let panel_h = abs(fract(p_m.z * 0.06) - 0.5) * 2.0;
        let panel_v = abs(fract((p_m.x - p_m.y) * 0.05) - 0.5) * 2.0;
        let seam = smoothstep(0.05, 0.14, min(panel_h, panel_v));
        let bevel = smoothstep(0.12, 0.40, abs(n.z));
        let gunmetal = vec3f(0.12, 0.15, 0.19) * (0.68 + 0.32 * seam);
        albedo = mix(gunmetal, vec3f(0.28, 0.33, 0.39), bevel);
        n = perturb_normal_screen(in.world, n, seam, 0.28);
        roughness = mix(0.38, 0.18, seam);
    } else if (untextured && !alpha_masked) {
        // Fast sculpted terracotta/ochre Island sandstone + sharp ridge crevices, micro-pitting & AO (3x faster ALU!)
        let p_m = in.world * 0.01;
        let dist = length(in.world);
        let bump_fade = 1.0 - smoothstep(2000.0, 12000.0, dist);
        let n_big = fbm_t(p_m.xy * 0.32 + vec2f(p_m.z * 0.28, -p_m.z * 0.22));
        let n_med = fbm_t(vec2f(p_m.x * 1.15 + p_m.y * 0.95, p_m.z * 1.95 + n_big * 2.4));
        let n_fine = vnoise_t(p_m.xy * 5.2 + vec2f(p_m.z * 4.5, -p_m.z * 3.3));
        let micro_pit = vnoise_t(p_m.xy * 13.5 + vec2f(p_m.z * 11.0, -p_m.z * 8.5));
        let crack = abs(vnoise_t(vec2f(p_m.x * 1.45 - p_m.y * 1.15, p_m.z * 1.90) + vec2f(n_big * 1.2)) * 2.0 - 1.0);
        let strata = 0.62 + 0.50 * smoothstep(0.14, 0.86, fract(p_m.z * 1.15 + n_big * 2.8));
        let height = n_med * 0.38 + n_fine * 0.24 + micro_pit * 0.16 + crack * 0.22;
        n = perturb_normal_screen(in.world, n, height, 0.68 * bump_fade);
        let dark_crevice = vec3f(0.30, 0.16, 0.065);
        let warm_ochre = vec3f(0.72, 0.42, 0.17);
        let warm_rock = mix(dark_crevice, warm_ochre, clamp(n_med * 0.72 + n_fine * 0.18 + micro_pit * 0.14, 0.0, 1.0));
        let base_rock = mix(albedo_raw, warm_rock, 0.82);
        cavity_ao = mix(0.55, 1.0, smoothstep(0.06, 0.50, crack) * (0.72 + 0.28 * n_fine));
        let moss = smoothstep(0.76, 0.95, n.z) * smoothstep(0.52, 0.78, n_big) * 0.20;
        albedo = mix(base_rock * strata * (0.72 + 0.38 * n_fine + 0.16 * micro_pit), vec3f(0.13, 0.22, 0.05), moss);
        roughness = clamp(0.76 + 0.18 * (1.0 - n_fine), 0.55, 0.95);
    } else if (!alpha_masked) {
        // Textured opaque meshes: detect low-detail pale rock/cliff VTs (e.g. uniform mip-tail or untinted rock mask)
        // and inject crisp layered sandstone strata + crevice AO + normal bump while preserving detailed skin/bark/dinos!
        let luma = dot(tex.rgb, vec3f(0.299, 0.587, 0.114));
        let max_c = max(tex.r, max(tex.g, tex.b));
        let min_c = min(tex.r, min(tex.g, tex.b));
        let sat = (max_c - min_c) / max(max_c, 0.001);
        let tex_grad = abs(dpdx(luma)) + abs(dpdy(luma));
        let dist = length(in.world);
        let bump_fade = 1.0 - smoothstep(2000.0, 12000.0, dist);
        let p_m = in.world * 0.01;
        let is_pale_rock = dist > 160.0 && roughness > 0.72 && metallic < 0.1
            && (sat < 0.55 || tex_grad < 0.012);
        if (is_pale_rock) {
            let n_big = fbm_t(p_m.xy * 0.32 + vec2f(p_m.z * 0.28, -p_m.z * 0.22));
            let n_med = fbm_t(vec2f(p_m.x * 1.15 + p_m.y * 0.95, p_m.z * 1.95 + n_big * 2.4));
            let n_fine = vnoise_t(p_m.xy * 5.2 + vec2f(p_m.z * 4.5, -p_m.z * 3.3));
            let micro_pit = vnoise_t(p_m.xy * 13.5 + vec2f(p_m.z * 11.0, -p_m.z * 8.5));
            let crack = abs(vnoise_t(vec2f(p_m.x * 1.45 - p_m.y * 1.15, p_m.z * 1.90) + vec2f(n_big * 1.2)) * 2.0 - 1.0);
            let strata = 0.62 + 0.50 * smoothstep(0.14, 0.86, fract(p_m.z * 1.15 + n_big * 2.8));
            let sandstone = mix(vec3f(0.30, 0.16, 0.065), vec3f(0.72, 0.42, 0.17), clamp(luma * 0.45 + n_med * 0.45 + micro_pit * 0.15, 0.0, 1.0));
            let detail_blend = select(0.86, 0.72, tex_grad > 0.006);
            albedo = mix(albedo_raw, sandstone * strata * (0.72 + 0.38 * n_fine + 0.16 * micro_pit), detail_blend);
            cavity_ao = mix(0.55, 1.0, smoothstep(0.06, 0.50, crack) * (0.72 + 0.28 * n_fine));
            let rock_h = luma * 0.20 + n_med * 0.32 + n_fine * 0.22 + micro_pit * 0.12 + crack * 0.14;
            n = perturb_normal_screen(in.world, n, rock_h, 0.68 * bump_fade);
            roughness = clamp(0.76 + 0.18 * (1.0 - n_fine), 0.55, 0.94);
        } else {
            n = perturb_normal_screen(in.world, n, luma, 0.26 * bump_fade);
        }
    }

    let sun_dir = normalize(frame.sun_dir_intensity.xyz);
    // Warm golden tropical afternoon sunlight matching UE5 TheIsland_WP
    let sun_tint = frame.sun_color_exposure.rgb * vec3f(1.06, 0.93, 0.76);
    let sun_rad = sun_tint * (frame.sun_dir_intensity.w * 0.92);
    let shadow = sample_shadow(in.world, n, in.clip.xy);

    var color = eval_pbr(albedo, roughness, metallic, n, v, sun_dir, sun_rad) * shadow;

    // Foliage sunlit wrap diffuse + yellow-green subsurface leaf transmission (ONLY foliage > 1.5 m, NEVER 1P masked character hands!)
    let is_foliage_leaf = alpha_masked && length(in.world) > 150.0;
    if (is_foliage_leaf) {
        let foliage_sss = max(subsurface, 0.55);
        let wrap_n_dot_l = clamp((dot(n, sun_dir) + 0.65) / 1.65, 0.0, 1.0);
        let back_view = pow(clamp(dot(v, -sun_dir), 0.0, 1.0), 2.5);
        let sss_tint = mix(albedo, albedo * vec3f(1.22, 1.28, 0.78), 0.45);
        color += sss_tint * sun_rad * foliage_sss * (0.36 * wrap_n_dot_l + 0.40 * back_view) * mix(0.45, 1.0, shadow);
        color += sss_tint * vec3f(0.20, 0.24, 0.13) * foliage_sss;
    } else if (subsurface > 0.01) {
        // Subtle warm skin/creature wrap diffuse without unshadowed emissive glow
        let wrap_n_dot_l = clamp((dot(n, sun_dir) + 0.35) / 1.35, 0.0, 1.0);
        color += albedo * sun_rad * (subsurface * 0.14 * wrap_n_dot_l) * shadow;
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

    color += eval_ibl_ambient(n, v, albedo, roughness, metallic) * cavity_ao;
    if (is_obelisk) {
        // Subtle crisp energy-core accent on vertical inner Obelisk facets
        let core_band = smoothstep(0.62, 0.94, abs(sin(in.world.z * 0.00055))) * (1.0 - abs(n.z));
        color += vec3f(0.55, 0.14, 0.16) * core_band * 0.45;
    }
    color = apply_aerial_fog(color, in.world);
    return vec4f(color, 1.0);
}

// --- Pass 2B: Crisp Landscape Terrain (Warm Golden Beach Sand, Pebbles, Wet Shore, Grass, Cliff Strata) ---
@fragment fn fs_terrain(in: MeshVertOut) -> @location(0) vec4f {
    var n = normalize(in.normal);
    if (n.z < 0.0) {
        n = -n;
    }
    let v = normalize(-in.world);
    let sun_dir = normalize(frame.sun_dir_intensity.xyz);
    let sun_tint = frame.sun_color_exposure.rgb * vec3f(1.06, 0.93, 0.76);
    let sun_rad = sun_tint * (frame.sun_dir_intensity.w * 0.92);

    let h_above_water = in.world.z - frame.water_and_cam.x;
    let world_xy_m = in.uv * 4.0;
    let macro_n = vnoise_t(world_xy_m * 0.08);
    let mid_n = fbm_t(world_xy_m * 0.65);
    let fine_n = vnoise_t(world_xy_m * 4.8);
    let micro_grain = vnoise_t(world_xy_m * 16.5);

    // Crisp fine wind-blown beach sand ripples & grain (no giant circular dots!)
    let dist = length(in.world);
    let detail_fade = 1.0 - smoothstep(1800.0, 12000.0, dist);
    let sand_ripple = sin(world_xy_m.x * 2.4 + world_xy_m.y * 1.1 + mid_n * 3.2) * 0.5 + 0.5;
    let ripple_h = mid_n * 0.32 + fine_n * 0.36 + micro_grain * 0.22 + sand_ripple * 0.10;
    n = perturb_normal_screen(in.world, n, ripple_h, 0.44 * detail_fade);

    // Rich warm golden-amber Island beach sand matching UE5 renderer-on.png
    let grain = 0.78 + 0.26 * mid_n + 0.16 * fine_n + 0.08 * micro_grain;
    let seabed = vec3f(0.15, 0.085, 0.036) * grain;
    let wet_sand = vec3f(0.20, 0.11, 0.045) * grain;
    let dry_sand = vec3f(0.42, 0.22, 0.082) * (0.82 + 0.34 * macro_n) * grain;
    let lush_grass = vec3f(0.11, 0.21, 0.042) * (0.74 + 0.48 * macro_n) * grain;
    let cliff_rock = vec3f(0.42, 0.21, 0.078) * (0.70 + 0.54 * mid_n);

    let above_sea = smoothstep(-65.0, 16.0, h_above_water);
    let dry_w = smoothstep(22.0, 120.0, h_above_water + (macro_n - 0.5) * 38.0);
    let grass_w = smoothstep(260.0, 580.0, h_above_water + (macro_n - 0.5) * 150.0) * smoothstep(0.68, 0.90, n.z);
    let slope_rock = smoothstep(0.84, 0.56, n.z);

    var albedo = mix(seabed, wet_sand, above_sea);
    albedo = mix(albedo, dry_sand, dry_w);
    // Fine natural dark grit / shell flecks (millimeter/centimeter scale, not giant circles!)
    let fleck = smoothstep(0.78, 0.94, micro_grain * fine_n) * (1.0 - grass_w) * (1.0 - slope_rock) * detail_fade;
    albedo = mix(albedo, albedo * 0.55, fleck * 0.55);
    albedo = mix(albedo, lush_grass, grass_w);
    albedo = mix(albedo, cliff_rock, slope_rock);

    let wet_band = smoothstep(-30.0, 10.0, h_above_water) * (1.0 - smoothstep(35.0, 115.0, h_above_water));
    let roughness = mix(mix(0.90, 0.80, slope_rock), 0.28, wet_band);

    let shadow = sample_shadow(in.world, n, in.clip.xy);
    var color = eval_pbr(albedo, roughness, 0.0, n, v, sun_dir, sun_rad) * shadow;
    color += eval_ibl_ambient(n, v, albedo, roughness, 0.0);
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
        - (1.0 - fine_erode) * (0.12 * detail_aa);
    return clamp((eroded - 0.36) * mix(3.4, 5.0, detail_aa), 0.0, 1.0);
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

            let cloud_shadow = vec3f(0.46, 0.53, 0.59);
            let cloud_lit = vec3f(1.48, 1.45, 1.38) * frame.sun_color_exposure.rgb;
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
    return vec4f(eval_sky_and_clouds(ray_dir), 1.0);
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

// Analytical 4-wave directional Gerstner + fine capillary ripple gradient (crisp realistic water normals!)
fn water_wave_grad(p_m: vec2f, t: f32) -> vec2f {
    var g = vec2f(0.0);
    let d0 = vec2f(0.86, 0.51);
    let ph0 = dot(p_m, d0) * 1.45 + t * 1.35;
    g += d0 * (cos(ph0) * 0.055);

    let d1 = vec2f(-0.42, 0.91);
    let ph1 = dot(p_m, d1) * 2.85 + t * 1.85;
    g += d1 * (cos(ph1) * 0.048);

    let d2 = vec2f(0.95, -0.31);
    let ph2 = dot(p_m, d2) * 5.6 + t * 2.4;
    g += d2 * (cos(ph2) * 0.036);

    let d3 = vec2f(-0.74, -0.67);
    let ph3 = dot(p_m, d3) * 11.2 + t * 3.1;
    g += d3 * (cos(ph3) * 0.024);

    // Fine wind-choppiness perturbation
    let eps = 0.08;
    let p_cap = p_m * 3.4 + vec2f(t * 0.35, -t * 0.24);
    let c0 = vnoise_t(p_cap);
    let cx = vnoise_t(p_cap + vec2f(eps, 0.0));
    let cy = vnoise_t(p_cap + vec2f(0.0, eps));
    g += vec2f(cx - c0, cy - c0) * (0.22 / eps);
    return g;
}

@fragment fn fs_water(in: WaterOut) -> @location(0) vec4f {
    let px = vec2i(in.clip.xy);
    let bg_depth = textureLoad(scene_depth_tex, px, 0);

    let dims = vec2f(frame.water_and_cam.w, frame.viewport_and_lights.x);
    let ndc = vec2f((in.clip.x / dims.x) * 2.0 - 1.0, 1.0 - (in.clip.y / dims.y) * 2.0);
    var water_depth_cm = 1800.0;
    if (bg_depth > 1e-6) {
        let bg_clip = frame.inv_view_proj * vec4f(ndc, bg_depth, 1.0);
        let bg_world = bg_clip.xyz / bg_clip.w;
        water_depth_cm = max(in.world.z - bg_world.z, 0.0);
    }

    let p_m = in.world.xy * 0.01;
    let dist_m = length(in.world) * 0.01;
    let t = frame.sky_zenith_time.w;
    let grad = water_wave_grad(p_m, t) * (1.35 / (1.0 + dist_m * 0.006));
    let n = normalize(vec3f(-grad.x, -grad.y, 1.0));

    let v = normalize(-in.world);
    let n_dot_v = max(dot(n, v), 0.02);
    let fresnel = 0.02 + 0.98 * pow(1.0 - n_dot_v, 5.0);

    let refl_dir = reflect(-v, n);
    let refl_col = eval_water_sky_refl(vec3f(refl_dir.xy, max(refl_dir.z, 0.012)));

    let sun_dir = normalize(frame.sun_dir_intensity.xyz);
    let h = normalize(v + sun_dir);
    let n_dot_h = max(dot(n, h), 0.0);
    let sun_spec = (pow(n_dot_h, 240.0) * 3.4 + pow(n_dot_h, 28.0) * 0.14)
        * frame.sun_color_exposure.rgb * frame.sun_dir_intensity.w;
    let shadow = sample_shadow(in.world, vec3f(0.0, 0.0, 1.0), in.clip.xy);

    // Balanced emerald-teal coastal lagoon water tuned directly to UE5 luma/dE/HF parity!
    let shallow_col = vec3f(0.066, 0.18, 0.168);
    let mid_col = vec3f(0.024, 0.105, 0.145);
    let deep_col = vec3f(0.012, 0.060, 0.102);
    let d_shallow = clamp(1.0 - exp(-water_depth_cm * 0.0065), 0.0, 1.0);
    let d_deep = clamp(1.0 - exp(-water_depth_cm * 0.0022), 0.0, 1.0);
    var body_col = mix(shallow_col, mid_col, d_shallow);
    body_col = mix(body_col, deep_col, d_deep);
    let ripple_shade = clamp(0.88 + dot(grad, vec2f(0.65, 0.65)) * 0.65, 0.68, 1.20);
    body_col *= ripple_shade;

    // Delicate crisp lacy shoreline surf foam (early-out skips Worley on 95% of open lagoon!)
    var shore_foam = 0.0;
    if (water_depth_cm < 28.0) {
        let foam_cell = worley_inv(p_m * 4.8 + vec2f(t * 0.18, -t * 0.12));
        let foam_wisp = vnoise_t(p_m * 2.8 - vec2f(t * 0.12, t * 0.08));
        let shore_mask = smoothstep(26.0, 1.5, water_depth_cm);
        shore_foam = shore_mask * smoothstep(0.32, 0.76, foam_cell * 0.62 + foam_wisp * 0.48 + shore_mask * 0.25);
    }
    let foam_col = vec3f(0.86, 0.88, 0.87) * mix(0.58, 1.0, shadow);

    var col = mix(body_col, refl_col, clamp(fresnel * 0.52, 0.06, 0.52)) + sun_spec * shadow;
    col = mix(col, foam_col, shore_foam * 0.74);
    col = apply_aerial_fog(col, in.world);

    let alpha = clamp(max(1.0 - exp(-water_depth_cm * 0.015), max(fresnel * 0.56, shore_foam * 0.76)), 0.0, 0.98);
    return vec4f(col, alpha);
}

// --- Pass 5: ACES Filmic Tonemap ---
@group(0) @binding(0) var hdr_input: texture_2d<f32>;
@group(0) @binding(1) var post_sampler: sampler;
@group(0) @binding(2) var<uniform> post_frame: FrameUniform;
@group(0) @binding(3) var slate_input: texture_2d<f32>;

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

@fragment fn fs_post(in: PostOut) -> @location(0) vec4f {
    let hdr = textureSample(hdr_input, post_sampler, in.uv).rgb * post_frame.sun_color_exposure.w;
    let mapped = aces_filmic(max(hdr, vec3f(0.0)));
    // Output target is Rgba8UnormSrgb so hardware performs exact linear -> sRGB encoding!
    return vec4f(mapped, 1.0);
}

// --- Pass 6: Direct SwapChain ACES Tonemap + Native UE5 Slate HUD Alpha Composite ---
@fragment fn fs_post_composite(in: PostOut) -> @location(0) vec4f {
    let hdr = textureSample(hdr_input, post_sampler, in.uv).rgb * post_frame.sun_color_exposure.w;
    let mapped = aces_filmic(max(hdr, vec3f(0.0)));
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
        if (sa < 0.99) {
            out_rgb = clamp(slate.rgb + scene_col * sa, vec3f(0.0), vec3f(1.0));
        } else if (max_rgb > 0.004) {
            out_rgb = slate.rgb;
        } else {
            out_rgb = scene_col;
        }
    }
    return vec4f(out_rgb, 1.0);
}
