//! WGSL shaders for the 6-pass embedded Rust Vulkan/DX12 renderer:
//! - Shared `SceneFrameHeader` / `MeshInstance` / `BoneMatrix3x4` / `PointSpotLight` layouts
//! - Directional shadow depth pass
//! - Depth prepass + compute Hi-Z pyramid downsample
//! - Compute DDGI irradiance probe update
//! - GPU-driven instanced PBR (opaque + foliage), GPU 3x4 skeletal skinning PBR, and terrain PBR
//! - HZB-gated atmosphere & volumetric cloud raymarch (with space zero-G starfield mode)
//! - ACES filmic post-process + native UE Slate UI alpha composite

/// Shared WGSL struct definitions matching `crate::scene_abi` byte-for-byte.
pub const WGSL_COMMON_TYPES: &str = r#"
struct SceneFrameUniform {
    header_meta: vec4<u32>,          // magic, abi_version, engine_flavor, flags
    frame_time_bits: vec4<u32>,      // frame_index (u64), timestamp_sec (f64)
    delta_time_sec: f32,
    exposure: f32,
    viewport_width: u32,
    viewport_height: u32,
    render_width: u32,
    render_height: u32,
    point_light_count: u32,
    terrain_chunk_count: u32,
    camera_pos_near: vec4<f32>,
    camera_forward_far: vec4<f32>,
    view_matrix: mat4x4<f32>,
    proj_matrix: mat4x4<f32>,
    view_proj_matrix: mat4x4<f32>,
    prev_view_proj_matrix: mat4x4<f32>,
    sun_view_proj_matrix: mat4x4<f32>,
    sun_direction: vec4<f32>,
    sun_color_intensity: vec4<f32>,
    sky_zenith_color: vec4<f32>,
    sky_horizon_color: vec4<f32>,
    fog_params: vec4<f32>,
    fog_color: vec4<f32>,
    water_params: vec4<f32>,
    gravity_zero_g: vec4<f32>,
    jitter_prev_jitter: vec4<f32>,
};

struct MeshInstance {
    row0: vec4<f32>,
    row1: vec4<f32>,
    row2: vec4<f32>,
    prev_row0: vec4<f32>,
    prev_row1: vec4<f32>,
    prev_row2: vec4<f32>,
    aabb_min: vec4<f32>,
    aabb_max: vec4<f32>,
    mesh_handle: u32,
    material_handle: u32,
    vis_mask: u32,
    lod_flags: u32,
};

struct BoneMatrix3x4 {
    row0: vec4<f32>,
    row1: vec4<f32>,
    row2: vec4<f32>,
};

struct SkeletalInstance {
    row0: vec4<f32>,
    row1: vec4<f32>,
    row2: vec4<f32>,
    prev_row0: vec4<f32>,
    prev_row1: vec4<f32>,
    prev_row2: vec4<f32>,
    aabb_min: vec4<f32>,
    aabb_max: vec4<f32>,
    mesh_handle: u32,
    material_handle: u32,
    vis_mask: u32,
    lod_flags: u32,
    bone_offset: u32,
    bone_count: u32,
    prev_bone_offset: u32,
    anim_state_flags: u32,
};

struct MaterialDesc {
    base_color: vec4<f32>,
    emissive: vec4<f32>,
    pbr_params: vec4<f32>, // roughness, metallic, alpha_cutoff, wind_amplitude
    albedo_tex: u32,
    normal_tex: u32,
    orm_tex: u32,
    pipeline_bucket: u32,
};

struct PointSpotLight {
    position_radius: vec4<f32>,
    color_intensity: vec4<f32>,
    direction_cos_outer: vec4<f32>,
    spot_inner_shadow_flags: vec4<f32>,
};

fn mul_3x4_pos(r0: vec4<f32>, r1: vec4<f32>, r2: vec4<f32>, p: vec3<f32>) -> vec3<f32> {
    let p4 = vec4<f32>(p, 1.0);
    return vec3<f32>(dot(r0, p4), dot(r1, p4), dot(r2, p4));
}

fn mul_3x4_dir(r0: vec4<f32>, r1: vec4<f32>, r2: vec4<f32>, d: vec3<f32>) -> vec3<f32> {
    return vec3<f32>(dot(r0.xyz, d), dot(r1.xyz, d), dot(r2.xyz, d));
}
"#;

/// Shared Cook-Torrance GGX PBR + PCF shadow + DDGI probe + exponential height fog lighting helper.
pub const WGSL_PBR_LIGHTING: &str = r#"
const PI: f32 = 3.14159265359;

fn distribution_ggx(n_dot_h: f32, roughness: f32) -> f32 {
    let a = roughness * roughness;
    let a2 = a * a;
    let denom = (n_dot_h * n_dot_h) * (a2 - 1.0) + 1.0;
    return a2 / max(PI * denom * denom, 1e-5);
}

fn geometry_smith(n_dot_v: f32, n_dot_l: f32, roughness: f32) -> f32 {
    let r = roughness + 1.0;
    let k = (r * r) * 0.125;
    let gv = n_dot_v / (n_dot_v * (1.0 - k) + k);
    let gl = n_dot_l / (n_dot_l * (1.0 - k) + k);
    return gv * gl;
}

fn fresnel_schlick(cos_theta: f32, f0: vec3<f32>) -> vec3<f32> {
    let f = pow(clamp(1.0 - cos_theta, 0.0, 1.0), 5.0);
    return f0 + (vec3<f32>(1.0) - f0) * f;
}

fn eval_brdf(
    albedo: vec3<f32>,
    roughness: f32,
    metallic: f32,
    n: vec3<f32>,
    v: vec3<f32>,
    l: vec3<f32>,
    radiance: vec3<f32>,
) -> vec3<f32> {
    let n_dot_l = max(dot(n, l), 0.0);
    if (n_dot_l <= 0.0) {
        return vec3<f32>(0.0);
    }
    let n_dot_v = max(dot(n, v), 1e-4);
    let h = normalize(v + l);
    let n_dot_h = max(dot(n, h), 0.0);
    let h_dot_v = max(dot(h, v), 0.0);

    let f0 = mix(vec3<f32>(0.04), albedo, metallic);
    let d = distribution_ggx(n_dot_h, roughness);
    let g = geometry_smith(n_dot_v, n_dot_l, roughness);
    let f = fresnel_schlick(h_dot_v, f0);

    let spec = (d * g * f) / max(4.0 * n_dot_v * n_dot_l, 1e-4);
    let kd = (vec3<f32>(1.0) - f) * (1.0 - metallic);
    return (kd * albedo / PI + spec) * radiance * n_dot_l;
}

fn sample_shadow_pcf(
    shadow_map: texture_depth_2d,
    shadow_sampler: sampler_comparison,
    world_pos: vec3<f32>,
    normal: vec3<f32>,
    sun_vp: mat4x4<f32>,
) -> f32 {
    let biased = world_pos + normal * 0.12;
    let clip = sun_vp * vec4<f32>(biased, 1.0);
    let ndc = clip.xyz / max(clip.w, 1e-5);
    let uv = vec2<f32>(ndc.x * 0.5 + 0.5, -ndc.y * 0.5 + 0.5);
    if (uv.x < 0.01 || uv.x > 0.99 || uv.y < 0.01 || uv.y > 0.99 || ndc.z <= 0.0 || ndc.z >= 1.0) {
        return 1.0;
    }
    let texel = vec2<f32>(1.0 / 1024.0, 1.0 / 1024.0);
    var acc = 0.0;
    for (var dy: i32 = -1; dy <= 1; dy = dy + 1) {
        for (var dx: i32 = -1; dx <= 1; dx = dx + 1) {
            let offset = vec2<f32>(f32(dx), f32(dy)) * texel;
            acc = acc + textureSampleCompare(shadow_map, shadow_sampler, uv + offset, ndc.z - 0.0015);
        }
    }
    return acc / 9.0;
}

fn apply_height_fog(
    color: vec3<f32>,
    world_pos: vec3<f32>,
    frame: SceneFrameUniform,
) -> vec3<f32> {
    if ((frame.header_meta.w & 4u) == 0u || frame.gravity_zero_g.w > 0.5) {
        return color;
    }
    let dist = length(world_pos - frame.camera_pos_near.xyz);
    let start_dist = frame.fog_params.z;
    let eff_dist = max(dist - start_dist, 0.0);
    let height_factor = exp(-max(world_pos.y, 0.0) * frame.fog_params.y);
    let fog_amount = clamp((1.0 - exp(-eff_dist * frame.fog_params.x * height_factor)), 0.0, frame.fog_params.w);
    return mix(color, frame.fog_color.rgb, fog_amount);
}
"#;

/// Pass 1/2 Compute Shader: Downsamples `Depth32Float` scene depth into conservative `max` Hi-Z mip 0.
pub const WGSL_HIZ_DOWNSAMPLE: &str = r#"
@group(0) @binding(0) var scene_depth: texture_depth_2d;
@group(0) @binding(1) var hiz_out: texture_storage_2d<r32float, write>;

@compute @workgroup_size(8, 8, 1)
fn cs_hiz_downsample(@builtin(global_invocation_id) gid: vec3<u32>) {
    let out_dims = textureDimensions(hiz_out);
    if (gid.x >= out_dims.x || gid.y >= out_dims.y) {
        return;
    }
    let in_dims = textureDimensions(scene_depth);
    let p = vec2<i32>(gid.xy * 2u);
    let p00 = clamp(p, vec2<i32>(0), vec2<i32>(in_dims) - vec2<i32>(1));
    let p10 = clamp(p + vec2<i32>(1, 0), vec2<i32>(0), vec2<i32>(in_dims) - vec2<i32>(1));
    let p01 = clamp(p + vec2<i32>(0, 1), vec2<i32>(0), vec2<i32>(in_dims) - vec2<i32>(1));
    let p11 = clamp(p + vec2<i32>(1, 1), vec2<i32>(0), vec2<i32>(in_dims) - vec2<i32>(1));

    let d00 = textureLoad(scene_depth, p00, 0);
    let d10 = textureLoad(scene_depth, p10, 0);
    let d01 = textureLoad(scene_depth, p01, 0);
    let d11 = textureLoad(scene_depth, p11, 0);
    let max_d = max(max(d00, d10), max(d01, d11));
    textureStore(hiz_out, vec2<i32>(gid.xy), vec4<f32>(max_d, 0.0, 0.0, 1.0));
}
"#;

/// Pass 3 Compute Shader: DDGI irradiance probe atlas update from sky dome + sun + ground bounce.
pub fn wgsl_ddgi_probe_update() -> String {
    format!(
        "{WGSL_COMMON_TYPES}\n{}",
        r#"
@group(0) @binding(0) var<uniform> frame: SceneFrameUniform;
@group(0) @binding(1) var ddgi_atlas: texture_storage_2d<rgba16float, write>;

@compute @workgroup_size(8, 8, 1)
fn cs_ddgi_update(@builtin(global_invocation_id) gid: vec3<u32>) {
    let dims = textureDimensions(ddgi_atlas);
    if (gid.x >= dims.x || gid.y >= dims.y) {
        return;
    }
    // Octahedral-like normal direction encoded across probe atlas UV
    let uv = (vec2<f32>(gid.xy) + 0.5) / vec2<f32>(dims);
    let up_blend = clamp(uv.y, 0.0, 1.0);
    let sky_irrad = mix(frame.sky_horizon_color.rgb, frame.sky_zenith_color.rgb, up_blend) * 0.42;
    let sun_bounce = frame.sun_color_intensity.rgb * (frame.sun_color_intensity.w * 0.06);
    let ground_bounce = vec3<f32>(0.10, 0.14, 0.08) + sun_bounce * 0.5;
    let probe_rad = mix(ground_bounce, sky_irrad + sun_bounce * 0.35, up_blend);
    textureStore(ddgi_atlas, vec2<i32>(gid.xy), vec4<f32>(probe_rad, 1.0));
}
"#
    )
}

/// GPU-driven Instanced Static & Foliage PBR shader (also provides shadow & depth-only entry points).
pub fn wgsl_instanced_pbr() -> String {
    format!(
        "{WGSL_COMMON_TYPES}\n{WGSL_PBR_LIGHTING}\n{}",
        r#"
@group(0) @binding(0) var<uniform> frame: SceneFrameUniform;
@group(0) @binding(1) var<storage, read> instances: array<MeshInstance>;
@group(0) @binding(2) var<storage, read> visible_indices: array<u32>;
@group(0) @binding(3) var<storage, read> materials: array<MaterialDesc>;
@group(0) @binding(4) var<storage, read> lights: array<PointSpotLight>;
@group(0) @binding(5) var shadow_map: texture_depth_2d;
@group(0) @binding(6) var shadow_sampler: sampler_comparison;
@group(0) @binding(7) var ddgi_atlas: texture_2d<f32>;
@group(0) @binding(8) var linear_sampler: sampler;

struct VertexIn {
    @location(0) pos: vec3<f32>,
    @location(1) normal: vec3<f32>,
    @location(2) uv: vec2<f32>,
};

struct VertexOut {
    @builtin(position) clip_pos: vec4<f32>,
    @location(0) world_pos: vec3<f32>,
    @location(1) world_normal: vec3<f32>,
    @location(2) uv: vec2<f32>,
    @location(3) @interpolate(flat) material_handle: u32,
};

@vertex
fn vs_shadow(v: VertexIn, @builtin(instance_index) draw_inst: u32) -> @builtin(position) vec4<f32> {
    let inst_idx = visible_indices[draw_inst];
    let inst = instances[inst_idx];
    let world_pos = mul_3x4_pos(inst.row0, inst.row1, inst.row2, v.pos);
    return frame.sun_view_proj_matrix * vec4<f32>(world_pos, 1.0);
}

@vertex
fn vs_depth(v: VertexIn, @builtin(instance_index) draw_inst: u32) -> @builtin(position) vec4<f32> {
    let inst_idx = visible_indices[draw_inst];
    let inst = instances[inst_idx];
    let world_pos = mul_3x4_pos(inst.row0, inst.row1, inst.row2, v.pos);
    return frame.view_proj_matrix * vec4<f32>(world_pos, 1.0);
}

@vertex
fn vs_main(v: VertexIn, @builtin(instance_index) draw_inst: u32) -> VertexOut {
    let inst_idx = visible_indices[draw_inst];
    let inst = instances[inst_idx];
    let mat = materials[inst.material_handle];
    var local_p = v.pos;
    // Gentle deterministic foliage wind sway for foliage pipeline bucket
    if (mat.pbr_params.w > 0.001 && v.pos.y > 0.2) {
        let sway = sin(inst.row0.w * 0.37 + inst.row2.w * 0.29 + f32(frame.frame_time_bits.x) * 0.05)
            * mat.pbr_params.w * v.pos.y;
        local_p.x = local_p.x + sway;
    }
    let world_pos = mul_3x4_pos(inst.row0, inst.row1, inst.row2, local_p);
    let world_normal = normalize(mul_3x4_dir(inst.row0, inst.row1, inst.row2, v.normal));

    var out: VertexOut;
    out.clip_pos = frame.view_proj_matrix * vec4<f32>(world_pos, 1.0);
    out.world_pos = world_pos;
    out.world_normal = world_normal;
    out.uv = v.uv;
    out.material_handle = inst.material_handle;
    return out;
}

@fragment
fn fs_main(in: VertexOut) -> @location(0) vec4<f32> {
    let mat = materials[in.material_handle];
    let n = normalize(in.world_normal);
    let v = normalize(frame.camera_pos_near.xyz - in.world_pos);
    let sun_l = normalize(frame.sun_direction.xyz);
    let sun_rad = frame.sun_color_intensity.rgb * frame.sun_color_intensity.w;

    // Subtle procedural variation across bark/foliage/stone surfaces
    let grain = 0.90 + 0.10 * sin(in.world_pos.x * 2.1 + in.world_pos.z * 1.7 + in.uv.y * 6.0);
    let albedo = mat.base_color.rgb * grain;
    let roughness = clamp(mat.pbr_params.x, 0.08, 0.98);
    let metallic = clamp(mat.pbr_params.y, 0.0, 1.0);

    let shadow = sample_shadow_pcf(shadow_map, shadow_sampler, in.world_pos, n, frame.sun_view_proj_matrix);
    var color = eval_brdf(albedo, roughness, metallic, n, v, sun_l, sun_rad) * shadow;

    // Point / spot lights
    let lcount = frame.point_light_count;
    for (var i: u32 = 0u; i < lcount; i = i + 1u) {
        let light = lights[i];
        let to_l = light.position_radius.xyz - in.world_pos;
        let dist_sq = dot(to_l, to_l);
        let radius = light.position_radius.w;
        if (dist_sq < radius * radius) {
            let dist = sqrt(max(dist_sq, 1e-4));
            let atten = pow(clamp(1.0 - dist / radius, 0.0, 1.0), 2.0) / (1.0 + dist_sq * 0.08);
            let l_dir = to_l / dist;
            color = color + eval_brdf(
                albedo,
                roughness,
                metallic,
                n,
                v,
                l_dir,
                light.color_intensity.rgb * (light.color_intensity.w * atten),
            );
        }
    }

    // Sample DDGI irradiance probe atlas using surface normal hemisphere
    let probe_uv = vec2<f32>(0.5, clamp(n.y * 0.5 + 0.5, 0.02, 0.98));
    let gi = textureSample(ddgi_atlas, linear_sampler, probe_uv).rgb;
    color = color + albedo * gi + mat.emissive.rgb * mat.emissive.w;
    color = apply_height_fog(color, in.world_pos, frame);
    return vec4<f32>(color, 1.0);
}
"#
    )
}

/// GPU 3x4 Affine Skeletal Skinning PBR shader for animated ARK dinos & characters.
pub fn wgsl_skeletal_pbr() -> String {
    format!(
        "{WGSL_COMMON_TYPES}\n{WGSL_PBR_LIGHTING}\n{}",
        r#"
@group(0) @binding(0) var<uniform> frame: SceneFrameUniform;
@group(0) @binding(1) var<storage, read> skel_instances: array<SkeletalInstance>;
@group(0) @binding(2) var<storage, read> visible_skel_indices: array<u32>;
@group(0) @binding(3) var<storage, read> bones: array<BoneMatrix3x4>;
@group(0) @binding(4) var<storage, read> materials: array<MaterialDesc>;
@group(0) @binding(5) var<storage, read> lights: array<PointSpotLight>;
@group(0) @binding(6) var shadow_map: texture_depth_2d;
@group(0) @binding(7) var shadow_sampler: sampler_comparison;
@group(0) @binding(8) var ddgi_atlas: texture_2d<f32>;
@group(0) @binding(9) var linear_sampler: sampler;

struct SkelVertexIn {
    @location(0) pos: vec3<f32>,
    @location(1) normal: vec3<f32>,
    @location(2) uv: vec2<f32>,
    @location(3) bone_indices: vec4<u32>,
    @location(4) bone_weights: vec4<f32>,
};

struct SkelVertexOut {
    @builtin(position) clip_pos: vec4<f32>,
    @location(0) world_pos: vec3<f32>,
    @location(1) world_normal: vec3<f32>,
    @location(2) uv: vec2<f32>,
    @location(3) @interpolate(flat) material_handle: u32,
};

fn skin_vertex(v: SkelVertexIn, bone_offset: u32) -> array<vec3<f32>, 2> {
    let b0 = bones[bone_offset + v.bone_indices.x];
    let b1 = bones[bone_offset + v.bone_indices.y];
    let b2 = bones[bone_offset + v.bone_indices.z];
    let b3 = bones[bone_offset + v.bone_indices.w];

    let r0 = b0.row0 * v.bone_weights.x + b1.row0 * v.bone_weights.y + b2.row0 * v.bone_weights.z + b3.row0 * v.bone_weights.w;
    let r1 = b0.row1 * v.bone_weights.x + b1.row1 * v.bone_weights.y + b2.row1 * v.bone_weights.z + b3.row1 * v.bone_weights.w;
    let r2 = b0.row2 * v.bone_weights.x + b1.row2 * v.bone_weights.y + b2.row2 * v.bone_weights.z + b3.row2 * v.bone_weights.w;

    let pos = mul_3x4_pos(r0, r1, r2, v.pos);
    let nrm = normalize(mul_3x4_dir(r0, r1, r2, v.normal));
    return array<vec3<f32>, 2>(pos, nrm);
}

@vertex
fn vs_skel_shadow(v: SkelVertexIn, @builtin(instance_index) draw_inst: u32) -> @builtin(position) vec4<f32> {
    let inst = skel_instances[visible_skel_indices[draw_inst]];
    let skinned = skin_vertex(v, inst.bone_offset);
    let world_pos = mul_3x4_pos(inst.row0, inst.row1, inst.row2, skinned[0]);
    return frame.sun_view_proj_matrix * vec4<f32>(world_pos, 1.0);
}

@vertex
fn vs_skel_depth(v: SkelVertexIn, @builtin(instance_index) draw_inst: u32) -> @builtin(position) vec4<f32> {
    let inst = skel_instances[visible_skel_indices[draw_inst]];
    let skinned = skin_vertex(v, inst.bone_offset);
    let world_pos = mul_3x4_pos(inst.row0, inst.row1, inst.row2, skinned[0]);
    return frame.view_proj_matrix * vec4<f32>(world_pos, 1.0);
}

@vertex
fn vs_skel_main(v: SkelVertexIn, @builtin(instance_index) draw_inst: u32) -> SkelVertexOut {
    let inst = skel_instances[visible_skel_indices[draw_inst]];
    let skinned = skin_vertex(v, inst.bone_offset);
    let world_pos = mul_3x4_pos(inst.row0, inst.row1, inst.row2, skinned[0]);
    let world_normal = normalize(mul_3x4_dir(inst.row0, inst.row1, inst.row2, skinned[1]));

    var out: SkelVertexOut;
    out.clip_pos = frame.view_proj_matrix * vec4<f32>(world_pos, 1.0);
    out.world_pos = world_pos;
    out.world_normal = world_normal;
    out.uv = v.uv;
    out.material_handle = inst.material_handle;
    return out;
}

@fragment
fn fs_skel_main(in: SkelVertexOut) -> @location(0) vec4<f32> {
    let mat = materials[in.material_handle];
    let n = normalize(in.world_normal);
    let v = normalize(frame.camera_pos_near.xyz - in.world_pos);
    let sun_l = normalize(frame.sun_direction.xyz);
    let sun_rad = frame.sun_color_intensity.rgb * frame.sun_color_intensity.w;

    // Dino scale / stripe pattern modulation
    let stripe = 0.85 + 0.15 * sin(in.uv.x * 18.0 + in.uv.y * 8.0);
    let albedo = mat.base_color.rgb * stripe;
    let roughness = clamp(mat.pbr_params.x, 0.12, 0.95);
    let metallic = clamp(mat.pbr_params.y, 0.0, 1.0);

    let shadow = sample_shadow_pcf(shadow_map, shadow_sampler, in.world_pos, n, frame.sun_view_proj_matrix);
    var color = eval_brdf(albedo, roughness, metallic, n, v, sun_l, sun_rad) * shadow;

    let lcount = frame.point_light_count;
    for (var i: u32 = 0u; i < lcount; i = i + 1u) {
        let light = lights[i];
        let to_l = light.position_radius.xyz - in.world_pos;
        let dist_sq = dot(to_l, to_l);
        let radius = light.position_radius.w;
        if (dist_sq < radius * radius) {
            let dist = sqrt(max(dist_sq, 1e-4));
            let atten = pow(clamp(1.0 - dist / radius, 0.0, 1.0), 2.0) / (1.0 + dist_sq * 0.08);
            color = color + eval_brdf(
                albedo,
                roughness,
                metallic,
                n,
                v,
                to_l / dist,
                light.color_intensity.rgb * (light.color_intensity.w * atten),
            );
        }
    }

    let probe_uv = vec2<f32>(0.5, clamp(n.y * 0.5 + 0.5, 0.02, 0.98));
    let gi = textureSample(ddgi_atlas, linear_sampler, probe_uv).rgb;
    color = color + albedo * gi + mat.emissive.rgb * mat.emissive.w;
    color = apply_height_fog(color, in.world_pos, frame);
    return vec4<f32>(color, 1.0);
}
"#
    )
}

/// Terrain PBR shader with elevation + slope biome blending (sand beach -> jungle grass -> rock ridge).
pub fn wgsl_terrain_pbr() -> String {
    format!(
        "{WGSL_COMMON_TYPES}\n{WGSL_PBR_LIGHTING}\n{}",
        r#"
@group(0) @binding(0) var<uniform> frame: SceneFrameUniform;
@group(0) @binding(1) var<storage, read> lights: array<PointSpotLight>;
@group(0) @binding(2) var shadow_map: texture_depth_2d;
@group(0) @binding(3) var shadow_sampler: sampler_comparison;
@group(0) @binding(4) var ddgi_atlas: texture_2d<f32>;
@group(0) @binding(5) var linear_sampler: sampler;

struct TerrainVertexIn {
    @location(0) pos: vec3<f32>,
    @location(1) normal: vec3<f32>,
    @location(2) uv: vec2<f32>,
};

struct TerrainVertexOut {
    @builtin(position) clip_pos: vec4<f32>,
    @location(0) world_pos: vec3<f32>,
    @location(1) world_normal: vec3<f32>,
    @location(2) uv: vec2<f32>,
};

@vertex
fn vs_terrain_depth(v: TerrainVertexIn) -> @builtin(position) vec4<f32> {
    return frame.view_proj_matrix * vec4<f32>(v.pos, 1.0);
}

@vertex
fn vs_terrain_main(v: TerrainVertexIn) -> TerrainVertexOut {
    var out: TerrainVertexOut;
    out.clip_pos = frame.view_proj_matrix * vec4<f32>(v.pos, 1.0);
    out.world_pos = v.pos;
    out.world_normal = v.normal;
    out.uv = v.uv;
    return out;
}

@fragment
fn fs_terrain_main(in: TerrainVertexOut) -> @location(0) vec4<f32> {
    let n = normalize(in.world_normal);
    let v = normalize(frame.camera_pos_near.xyz - in.world_pos);
    let sun_l = normalize(frame.sun_direction.xyz);
    let sun_rad = frame.sun_color_intensity.rgb * frame.sun_color_intensity.w;

    // Height & slope splat blending: shoreline sand, lush jungle grass, volcanic rock
    let sand = vec3<f32>(0.68, 0.60, 0.42);
    let grass = vec3<f32>(0.15, 0.34, 0.11);
    let rock = vec3<f32>(0.28, 0.27, 0.25);

    let micro = 0.92 + 0.08 * sin(in.world_pos.x * 0.9) * cos(in.world_pos.z * 0.9);
    let grass_w = smoothstep(0.4, 2.8, in.world_pos.y);
    let rock_w = clamp(smoothstep(7.0, 14.0, in.world_pos.y) + (1.0 - clamp(n.y, 0.0, 1.0)) * 1.4, 0.0, 1.0);
    let base_ground = mix(sand, grass, grass_w);
    let albedo = mix(base_ground, rock, rock_w) * micro;
    let roughness = mix(0.86, 0.72, rock_w);

    let shadow = sample_shadow_pcf(shadow_map, shadow_sampler, in.world_pos, n, frame.sun_view_proj_matrix);
    var color = eval_brdf(albedo, roughness, 0.0, n, v, sun_l, sun_rad) * shadow;

    let lcount = frame.point_light_count;
    for (var i: u32 = 0u; i < lcount; i = i + 1u) {
        let light = lights[i];
        let to_l = light.position_radius.xyz - in.world_pos;
        let dist_sq = dot(to_l, to_l);
        let radius = light.position_radius.w;
        if (dist_sq < radius * radius) {
            let dist = sqrt(max(dist_sq, 1e-4));
            let atten = pow(clamp(1.0 - dist / radius, 0.0, 1.0), 2.0) / (1.0 + dist_sq * 0.08);
            color = color + eval_brdf(
                albedo,
                roughness,
                0.0,
                n,
                v,
                to_l / dist,
                light.color_intensity.rgb * (light.color_intensity.w * atten),
            );
        }
    }

    let probe_uv = vec2<f32>(0.5, clamp(n.y * 0.5 + 0.5, 0.02, 0.98));
    let gi = textureSample(ddgi_atlas, linear_sampler, probe_uv).rgb;
    color = color + albedo * gi;
    color = apply_height_fog(color, in.world_pos, frame);
    return vec4<f32>(color, 1.0);
}
"#
    )
}

/// Pass 5: Atmosphere & Volumetric Clouds shader (runs ONLY on unoccluded sky pixels: depth == 1.0).
pub fn wgsl_atmosphere_clouds() -> String {
    format!(
        "{WGSL_COMMON_TYPES}\n{}",
        r#"
@group(0) @binding(0) var<uniform> frame: SceneFrameUniform;

struct SkyOut {
    @builtin(position) clip_pos: vec4<f32>,
    @location(0) ndc: vec2<f32>,
};

@vertex
fn vs_sky(@builtin(vertex_index) vid: u32) -> SkyOut {
    var pos = array<vec2<f32>, 3>(
        vec2<f32>(-1.0, -1.0),
        vec2<f32>(3.0, -1.0),
        vec2<f32>(-1.0, 3.0),
    );
    let p = pos[vid];
    var out: SkyOut;
    // Place sky triangle at far plane z = 1.0 so DepthCompareFunction::Equal skips all occluded pixels!
    out.clip_pos = vec4<f32>(p, 1.0, 1.0);
    out.ndc = p;
    return out;
}

fn hash21(p: vec2<f32>) -> f32 {
    let h = dot(p, vec2<f32>(127.1, 311.7));
    return fract(sin(h) * 43758.5453123);
}

fn value_noise(p: vec2<f32>) -> f32 {
    let i = floor(p);
    let f = fract(p);
    let u = f * f * (3.0 - 2.0 * f);
    let a = hash21(i);
    let b = hash21(i + vec2<f32>(1.0, 0.0));
    let c = hash21(i + vec2<f32>(0.0, 1.0));
    let d = hash21(i + vec2<f32>(1.0, 1.0));
    return mix(mix(a, b, u.x), mix(c, d, u.x), u.y);
}

fn fbm_clouds(p: vec2<f32>) -> f32 {
    var v = 0.0;
    var amp = 0.52;
    var freq = p;
    for (var i: i32 = 0; i < 4; i = i + 1) {
        v = v + amp * value_noise(freq);
        freq = freq * 2.07 + vec2<f32>(13.4, 7.1);
        amp = amp * 0.5;
    }
    return v;
}

@fragment
fn fs_sky(in: SkyOut) -> @location(0) vec4<f32> {
    // Reconstruct world ray direction from view basis & perspective projection
    let aspect = f32(frame.viewport_width) / max(f32(frame.viewport_height), 1.0);
    let tan_half_fov = 1.0 / max(frame.proj_matrix[1][1], 0.1);
    let ray_view = normalize(vec3<f32>(
        in.ndc.x * aspect * tan_half_fov,
        in.ndc.y * tan_half_fov,
        -1.0,
    ));
    // Transpose of upper 3x3 view matrix maps view space -> world space
    let right = vec3<f32>(frame.view_matrix[0][0], frame.view_matrix[1][0], frame.view_matrix[2][0]);
    let up = vec3<f32>(frame.view_matrix[0][1], frame.view_matrix[1][1], frame.view_matrix[2][1]);
    let back = vec3<f32>(frame.view_matrix[0][2], frame.view_matrix[1][2], frame.view_matrix[2][2]);
    let ray_dir = normalize(right * ray_view.x + up * ray_view.y + back * ray_view.z);

    let sun_dir = normalize(frame.sun_direction.xyz);
    let sun_cos = max(dot(ray_dir, sun_dir), 0.0);

    // Space / Zero-G biome mode
    if ((frame.header_meta.w & 16u) != 0u || frame.gravity_zero_g.w > 0.5) {
        let star_cell = floor(ray_dir.xy * 240.0 + ray_dir.z * 90.0);
        let s = step(0.994, hash21(star_cell));
        let space = vec3<f32>(0.01, 0.015, 0.035) + vec3<f32>(s * 1.4);
        return vec4<f32>(space, 1.0);
    }

    // Rayleigh gradient + Mie forward-scattering halo + sun disc
    let elev = clamp(ray_dir.y, 0.0, 1.0);
    var sky = mix(frame.sky_horizon_color.rgb, frame.sky_zenith_color.rgb, pow(elev, 0.55));
    let mie = pow(sun_cos, 12.0) * 0.45 + pow(sun_cos, 256.0) * 4.5;
    sky = sky + frame.sun_color_intensity.rgb * mie;

    // Volumetric cloud slab projection (altitude 1400..2200 m)
    if ((frame.header_meta.w & 2u) != 0u && ray_dir.y > 0.03) {
        let t_cloud = 1.6 / ray_dir.y;
        let cloud_uv = ray_dir.xz * t_cloud * 0.85 + vec2<f32>(0.25, -0.4);
        let density = smoothstep(0.46, 0.78, fbm_clouds(cloud_uv));
        let lit_density = fbm_clouds(cloud_uv + sun_dir.xz * 0.12);
        let self_shadow = clamp(1.0 - (lit_density - 0.35) * 0.85, 0.35, 1.0);
        let hg = 0.7 + 0.5 * pow(sun_cos, 6.0);
        let cloud_col = mix(
            frame.sky_horizon_color.rgb * 0.65,
            frame.sun_color_intensity.rgb * 1.35 * hg,
            self_shadow,
        );
        let horizon_fade = smoothstep(0.03, 0.20, ray_dir.y);
        sky = mix(sky, cloud_col, density * 0.82 * horizon_fade);
    }

    return vec4<f32>(sky, 1.0);
}
"#
    )
}

/// Pass 6: Exact UE 5.8.3 ACES filmic tonemap + exact IEC sRGB OETF (target `Rgba8Unorm`,
/// `backend/render.rs` Pipe_PostSlateComposite) + native UE Slate UI alpha composite.
pub const WGSL_POST_SLATE_COMPOSITE: &str = r#"
struct SlateCompositeUniform {
    viewport_width: u32,
    viewport_height: u32,
    blend_mode: u32,
    slate_enabled: u32,
    exposure: f32,
    ui_opacity: f32,
    pad0: f32,
    pad1: f32,
};

@group(0) @binding(0) var<uniform> params: SlateCompositeUniform;
@group(0) @binding(1) var hdr_scene: texture_2d<f32>;
@group(0) @binding(2) var slate_ui: texture_2d<f32>;
@group(0) @binding(3) var linear_sampler: sampler;

struct PostOut {
    @builtin(position) clip_pos: vec4<f32>,
    @location(0) uv: vec2<f32>,
};

@vertex
fn vs_post(@builtin(vertex_index) vid: u32) -> PostOut {
    var pos = array<vec2<f32>, 3>(
        vec2<f32>(-1.0, -1.0),
        vec2<f32>(3.0, -1.0),
        vec2<f32>(-1.0, 3.0),
    );
    var uvs = array<vec2<f32>, 3>(
        vec2<f32>(0.0, 1.0),
        vec2<f32>(2.0, 1.0),
        vec2<f32>(0.0, -1.0),
    );
    var out: PostOut;
    out.clip_pos = vec4<f32>(pos[vid], 0.0, 1.0);
    out.uv = uvs[vid];
    return out;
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

fn linear_to_srgb_iec_ch(x: f32) -> f32 {
    let c = clamp(x, 0.0, 1.0);
    return select(1.055 * pow(c, 1.0 / 2.4) - 0.055, c * 12.92, c <= 0.0031308);
}

fn linear_to_srgb_iec(c: vec3<f32>) -> vec3<f32> {
    return vec3<f32>(
        linear_to_srgb_iec_ch(c.r),
        linear_to_srgb_iec_ch(c.g),
        linear_to_srgb_iec_ch(c.b),
    );
}

@fragment
fn fs_post(in: PostOut) -> @location(0) vec4<f32> {
    // 1.39x preserves prior Narkowicz mid-grey calibration (UE spline: 0.18 -> 0.104 vs 0.145 linear).
    let hdr = textureSample(hdr_scene, linear_sampler, in.uv).rgb * params.exposure * 1.39;
    let ldr_linear = ue58_film_tonemap(hdr);
    var srgb = linear_to_srgb_iec(ldr_linear);

    if (params.slate_enabled != 0u) {
        let ui = textureSample(slate_ui, linear_sampler, in.uv);
        let alpha = clamp(ui.a * params.ui_opacity, 0.0, 1.0);
        if (params.blend_mode == 1u) {
            // Premultiplied alpha from UE Slate backbuffer
            srgb = ui.rgb * params.ui_opacity + srgb * (1.0 - alpha);
        } else {
            // Straight alpha composite
            srgb = mix(srgb, ui.rgb, alpha);
        }
    }

    return vec4<f32>(srgb, 1.0);
}
"#;
