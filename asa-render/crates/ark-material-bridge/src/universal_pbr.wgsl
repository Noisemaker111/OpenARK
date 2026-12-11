// Universal Black-Box UE5 & Workshop Mod PBR Material Evaluation Library (WGSL).
//
// Byte-for-byte matched to Rust `ark_material_bridge::descriptor::UniversalMaterialGpu`
// (144 bytes, 16-byte aligned, 9 x vec4 lanes, zero implicit padding).
//
// Designed for drop-in inclusion into `ark-vk-renderer`'s `live.wgsl` and verified offline
// via `naga` structural, type, uniformity, and byte-offset assertions.

const UNIVERSAL_PI: f32 = 3.14159265359;
const INVALID_TEXTURE_INDEX: u32 = 0xffffffffu;

// Feature bitflags mirroring `ark_material_bridge::descriptor::MaterialFeatureFlags`.
const MAT_FLAG_HAS_ALBEDO_TEX: u32 = 1u << 0u;
const MAT_FLAG_HAS_NORMAL_TEX: u32 = 1u << 1u;
const MAT_FLAG_HAS_ORM_TEX: u32 = 1u << 2u;
const MAT_FLAG_HAS_EMISSIVE_TEX: u32 = 1u << 3u;
const MAT_FLAG_HAS_SUBSURFACE: u32 = 1u << 4u;
const MAT_FLAG_TWO_SIDED_FOLIAGE: u32 = 1u << 5u;
const MAT_FLAG_ALPHA_MASKED: u32 = 1u << 6u;
const MAT_FLAG_TRIPLANAR_WORLD_ALIGNED: u32 = 1u << 7u;
const MAT_FLAG_WIND_WPO: u32 = 1u << 8u;
const MAT_FLAG_DETAIL_NORMAL: u32 = 1u << 9u;
const MAT_FLAG_CLEAR_COAT: u32 = 1u << 10u;
const MAT_FLAG_UNLIT: u32 = 1u << 11u;
const MAT_FLAG_WETNESS_RESPONSE: u32 = 1u << 12u;
const MAT_FLAG_HAS_SUBSURFACE_TEX: u32 = 1u << 13u;
const MAT_FLAG_HAS_ALPHA_MASK_TEX: u32 = 1u << 14u;
const MAT_FLAG_TWO_SIDED: u32 = 1u << 15u;
const MAT_FLAG_NORMAL_IS_BC5: u32 = 1u << 16u;
const MAT_FLAG_ALPHA_TO_COVERAGE: u32 = 1u << 17u;
const MAT_FLAG_TRANSLUCENT: u32 = 1u << 18u;
const MAT_FLAG_DETAIL_NORMAL_IS_BC5: u32 = 1u << 19u;

// ORM swizzle nibble codes mirroring `ark_material_bridge::descriptor::ChannelSource`.
const SWIZZLE_SRC_R: u32 = 0u;
const SWIZZLE_SRC_G: u32 = 1u;
const SWIZZLE_SRC_B: u32 = 2u;
const SWIZZLE_SRC_A: u32 = 3u;
const SWIZZLE_SRC_CONST_ZERO: u32 = 4u;
const SWIZZLE_SRC_CONST_ONE: u32 = 5u;
const SWIZZLE_SRC_FALLBACK: u32 = 6u;

/// GPU storage-buffer descriptor matching `UniversalMaterialGpu` (144 bytes, align 16).
struct UniversalMaterialGpu {
    tex_primary: vec4<u32>,
    tex_secondary: vec4<u32>,
    flags_and_swizzle: vec4<u32>,
    base_color_alpha_clip: vec4<f32>,
    pbr_scalars: vec4<f32>,
    emissive_color_intensity: vec4<f32>,
    subsurface_color_strength: vec4<f32>,
    detail_triplanar_wind: vec4<f32>,
    coat_wetness_uv: vec4<f32>,
};

/// Evaluated surface parameters ready for direct + IBL PBR lighting.
struct UniversalPbrSurface {
    albedo: vec3<f32>,
    alpha: f32,
    normal: vec3<f32>,
    roughness: f32,
    metallic: f32,
    ao: f32,
    emissive: vec3<f32>,
    subsurface_color: vec3<f32>,
    subsurface_strength: f32,
    clear_coat: f32,
    clear_coat_roughness: f32,
    wetness_response: f32,
    should_discard: bool,
};

fn mat_has_flag(mat: UniversalMaterialGpu, flag: u32) -> bool {
    return (mat.flags_and_swizzle.x & flag) != 0u;
}

/// Extracts a single scalar channel from a sampled ORM/ORD/MRAO/RMO/SRM/BC4 texel.
fn unpack_orm_channel(orm_sample: vec4<f32>, swizzle_code: u32, fallback: f32) -> f32 {
    switch swizzle_code {
        case SWIZZLE_SRC_R: { return orm_sample.r; }
        case SWIZZLE_SRC_G: { return orm_sample.g; }
        case SWIZZLE_SRC_B: { return orm_sample.b; }
        case SWIZZLE_SRC_A: { return orm_sample.a; }
        case SWIZZLE_SRC_CONST_ZERO: { return 0.0; }
        case SWIZZLE_SRC_CONST_ONE: { return 1.0; }
        default: { return fallback; }
    }
}

/// Unpacks `(ao, roughness, metallic)` from any packed linear PBR texture layout using
/// `UniversalMaterialGpu::flags_and_swizzle.y`.
fn unpack_orm_swizzle(
    orm_sample: vec4<f32>,
    packed_swizzle: u32,
    fallback_ao: f32,
    fallback_rough: f32,
    fallback_metal: f32,
) -> vec3<f32> {
    let ao_code = packed_swizzle & 0xFu;
    let rough_code = (packed_swizzle >> 4u) & 0xFu;
    let metal_code = (packed_swizzle >> 8u) & 0xFu;

    let ao = clamp(unpack_orm_channel(orm_sample, ao_code, fallback_ao), 0.0, 1.0);
    let rough = clamp(unpack_orm_channel(orm_sample, rough_code, fallback_rough), 0.04, 1.0);
    let metal = clamp(unpack_orm_channel(orm_sample, metal_code, fallback_metal), 0.0, 1.0);
    return vec3<f32>(ao, rough, metal);
}

/// Decodes a UE5 DirectX `-Y` tangent-space normal from either 2-channel BC5 (unit Z reconstructed)
/// or 3/4-channel RGBA8/BC7 normal map, scaled by `strength`.
///
/// Convention lock (`E008`):
/// - `ark-ue-bridge::live_mesh::material_vt::decode_bc5_normals_rgba8` unpacks UE5 `TC_Normalmap`
///   BC5 directly to linear `RGBA8` (`R = nx`, `G = ny_dx`, `B = nz`) without inverting `G`.
/// - In UE5 DirectX tangent space (`T = +dP/du` right, `B = +dP/dv` down in top-left-origin UV):
///   `R > 0.5` (`nx > 0`) tilts along `+T` (`+U`), and `G < 0.5` (`ny < 0`) tilts along `-B` (`-V`, UP),
///   matching `Engine/Shaders/Private/Common.ush::UnpackNormalMap` + `LocalVertexFactory.ush`.
fn decode_tangent_normal(tex_sample: vec4<f32>, is_bc5: bool, strength: f32) -> vec3<f32> {
    let safe_strength = clamp(strength, 0.0, 4.0);
    let xy = (tex_sample.xy * 2.0 - vec2<f32>(1.0)) * safe_strength;
    var z: f32;
    if (is_bc5) {
        let len_sq = clamp(dot(xy, xy), 0.0, 0.9999);
        z = sqrt(max(1.0 - len_sq, 1e-4));
    } else {
        let raw_z = tex_sample.z * 2.0 - 1.0;
        let reconstructed_z = sqrt(max(1.0 - clamp(dot(xy, xy), 0.0, 0.9999), 1e-4));
        z = select(reconstructed_z, max(raw_z, 1e-4), raw_z > 0.05);
    }
    return normalize(vec3<f32>(xy, z));
}

/// Unreal Detail Normal (UDN) blend combining base and micro-detail tangent-space normals.
fn blend_detail_normal_udn(base_n: vec3<f32>, detail_n: vec3<f32>, weight: f32) -> vec3<f32> {
    let combined = vec3<f32>(base_n.xy + detail_n.xy * weight, max(base_n.z, 1e-4));
    return normalize(combined);
}

/// Computes a handedness-invariant MikkTSpace/UE5-compatible cotangent frame `(T = +grad u, B = +grad v, N)`
/// from screen-space derivatives when mesh vertices do not supply an explicit tangent attribute.
///
/// Multiplying by `sign(dot(dp1, cross(dp2, n_world)))` ensures `T` ALWAYS points along `+dP/du`
/// and `B` ALWAYS points along `+dP/dv` (down in top-left-origin UE5/DirectX textures) across
/// left-handed UE5 worlds, right-handed test cameras, mirrored/negative-scale instances, and
/// two-sided backface flips — and normalizing `T` and `B` independently preserves full normal relief
/// on non-uniformly stretched UVs.
fn compute_cotangent_frame_from_derivs(
    n_world: vec3<f32>,
    dp1: vec3<f32>,
    dp2: vec3<f32>,
    duv1: vec2<f32>,
    duv2: vec2<f32>,
) -> mat3x3<f32> {
    let dp2perp = cross(dp2, n_world);
    let dp1perp = cross(n_world, dp1);
    let det = dot(dp1, dp2perp);
    let det_sign = select(1.0, -1.0, det < 0.0);
    let t_raw = (dp2perp * duv1.x + dp1perp * duv2.x) * det_sign;
    let b_raw = (dp2perp * duv1.y + dp1perp * duv2.y) * det_sign;
    let t_len_sq = dot(t_raw, t_raw);
    let b_len_sq = dot(b_raw, b_raw);
    if (max(t_len_sq, b_len_sq) < 1e-12) {
        // Fallback orthonormal basis for degenerate UVs.
        let up = select(vec3<f32>(0.0, 0.0, 1.0), vec3<f32>(1.0, 0.0, 0.0), abs(n_world.z) > 0.95);
        let fallback_t = normalize(cross(up, n_world));
        let fallback_b = cross(n_world, fallback_t);
        return mat3x3<f32>(fallback_t, fallback_b, n_world);
    }
    var t_unit: vec3<f32>;
    var b_unit: vec3<f32>;
    if (t_len_sq >= 1e-12) {
        t_unit = t_raw * inverseSqrt(t_len_sq);
        if (b_len_sq >= 1e-12) {
            b_unit = b_raw * inverseSqrt(b_len_sq);
        } else {
            b_unit = cross(n_world, t_unit);
        }
    } else {
        b_unit = b_raw * inverseSqrt(b_len_sq);
        t_unit = cross(b_unit, n_world);
    }
    return mat3x3<f32>(t_unit, b_unit, n_world);
}

/// Transforms a tangent-space normal into world space using explicit vertex tangents when
/// valid (`length(tangent_world.xyz) > 0.5`), or automatically falls back to screen-space
/// cotangent frame reconstruction (`dpdx`/`dpdy` evaluated unconditionally for WGSL uniformity).
fn apply_tangent_normal(
    n_world_in: vec3<f32>,
    tangent_world: vec4<f32>,
    p_world: vec3<f32>,
    uv: vec2<f32>,
    ts_normal: vec3<f32>,
) -> vec3<f32> {
    let n_world = normalize(n_world_in);
    let dp1 = dpdx(p_world);
    let dp2 = dpdy(p_world);
    let duv1 = dpdx(uv);
    let duv2 = dpdy(uv);

    let tan_len_sq = dot(tangent_world.xyz, tangent_world.xyz);
    if (tan_len_sq > 0.25) {
        let t_raw = tangent_world.xyz * inverseSqrt(tan_len_sq);
        let t = normalize(t_raw - n_world * dot(n_world, t_raw));
        let sign_w = select(-1.0, 1.0, tangent_world.w >= 0.0);
        let b = cross(n_world, t) * sign_w;
        let tbn = mat3x3<f32>(t, b, n_world);
        return normalize(tbn * ts_normal);
    }
    let cotbn = compute_cotangent_frame_from_derivs(n_world, dp1, dp2, duv1, duv2);
    return normalize(cotbn * ts_normal);
}

/// Sharp normalized triplanar blend weights from world-space geometric normal.
fn triplanar_blend_weights(n_world: vec3<f32>, sharpness: f32) -> vec3<f32> {
    let an = max(abs(normalize(n_world)), vec3<f32>(1e-4));
    let powered = pow(an, vec3<f32>(sharpness));
    let sum = max(powered.x + powered.y + powered.z, 1e-5);
    return powered / sum;
}

/// World-aligned triplanar RGBA texture sample for cliffs, rocks, and mod megastructures.
/// Uses `-world_pos.z` for vertical cliff V coordinates so top-left-origin DirectX/UE5 textures
/// (`v = 0` top, `v = 1` bottom) map right-side-up on cliffs (`+V` = `-Z`).
fn sample_triplanar_rgba(
    tex: texture_2d<f32>,
    smp: sampler,
    world_pos: vec3<f32>,
    n_world: vec3<f32>,
    world_scale: f32,
) -> vec4<f32> {
    let w = triplanar_blend_weights(n_world, 4.0);
    let uv_x = vec2<f32>(world_pos.y, -world_pos.z) * world_scale;
    let uv_y = vec2<f32>(world_pos.x, -world_pos.z) * world_scale;
    let uv_z = world_pos.xy * world_scale;
    let sx = textureSample(tex, smp, uv_x);
    let sy = textureSample(tex, smp, uv_y);
    let sz = textureSample(tex, smp, uv_z);
    return sx * w.x + sy * w.y + sz * w.z;
}

/// World-aligned triplanar normal sampling with UDN world-space normal blending respecting
/// UE5 DirectX `-Y` normal convention (`+V` = `-Z` on vertical X/Y cliff faces, `+V` = `+Y` on Z).
fn sample_triplanar_normal_world(
    tex: texture_2d<f32>,
    smp: sampler,
    world_pos: vec3<f32>,
    n_world_in: vec3<f32>,
    world_scale: f32,
    is_bc5: bool,
    strength: f32,
) -> vec3<f32> {
    let n_world = normalize(n_world_in);
    let w = triplanar_blend_weights(n_world, 4.0);

    let uv_x = vec2<f32>(world_pos.y, -world_pos.z) * world_scale;
    let uv_y = vec2<f32>(world_pos.x, -world_pos.z) * world_scale;
    let uv_z = world_pos.xy * world_scale;

    let tx = decode_tangent_normal(textureSample(tex, smp, uv_x), is_bc5, strength);
    let ty = decode_tangent_normal(textureSample(tex, smp, uv_y), is_bc5, strength);
    let tz = decode_tangent_normal(textureSample(tex, smp, uv_z), is_bc5, strength);

    // UDN swizzle into world space: on X/Y cliffs dP/dv = -Z, so DirectX -Y normal (G < 0.5 => ny < 0
    // on top of a raised bump) applies `-tx.y` / `-ty.y` to tilt the world normal UP (+Z)!
    let nx = vec3<f32>(n_world.x, n_world.y + tx.x, n_world.z - tx.y);
    let ny = vec3<f32>(n_world.x + ty.x, n_world.y, n_world.z - ty.y);
    let nz = vec3<f32>(n_world.x + tz.x, n_world.y + tz.y, n_world.z);
    return normalize(nx * w.x + ny * w.y + nz * w.z);
}

/// Interleaved gradient noise for clean stochastic alpha fallback on sub-pixel foliage edges.
fn interleaved_gradient_noise(pixel_pos: vec2<f32>) -> f32 {
    let magic = vec3<f32>(0.06711056, 0.00583715, 52.9829189);
    return fract(magic.z * fract(dot(pixel_pos, magic.xy)));
}

/// Evaluates alpha-mask clipping and mip-sharpened alpha-to-coverage.
///
/// Returns `vec2<f32>(adjusted_alpha, should_discard_flag)` where `y > 0.5` indicates discard.
fn eval_alpha_mask(
    alpha: f32,
    clip_threshold: f32,
    flags: u32,
    pixel_pos: vec2<f32>,
) -> vec2<f32> {
    let fw = max(fwidth(alpha), 1e-4);
    if ((flags & MAT_FLAG_ALPHA_MASKED) == 0u) {
        return vec2<f32>(alpha, 0.0);
    }
    if ((flags & MAT_FLAG_ALPHA_TO_COVERAGE) != 0u) {
        let sharpened = clamp((alpha - clip_threshold) / fw + 0.5, 0.0, 1.0);
        let dither = interleaved_gradient_noise(pixel_pos);
        let discard_flag = select(0.0, 1.0, sharpened < (0.15 + 0.35 * dither));
        return vec2<f32>(sharpened, discard_flag);
    }
    let discard_flag = select(0.0, 1.0, alpha < clip_threshold);
    return vec2<f32>(alpha, discard_flag);
}

/// Vertex-stage World Position Offset (WPO) wind sway helper for foliage & fronds (`MAT_FLAG_WIND_WPO`).
///
/// `vertex_height_weight` should be `0.0` at the trunk/root and `1.0` at leaf/frond tips.
fn eval_wind_wpo(
    world_pos: vec3<f32>,
    vertex_height_weight: f32,
    wind_strength: f32,
    time_sec: f32,
    wind_dir_in: vec2<f32>,
) -> vec3<f32> {
    if (wind_strength <= 1e-4 || vertex_height_weight <= 1e-4) {
        return vec3<f32>(0.0);
    }
    let dir_len = max(length(wind_dir_in), 1e-4);
    let wind_dir = wind_dir_in / dir_len;
    let phase_primary = time_sec * 1.65 + dot(world_pos.xy, vec2<f32>(0.21, 0.17)) + world_pos.z * 0.09;
    let phase_flutter = time_sec * 4.30 + dot(world_pos, vec3<f32>(0.73, 0.61, 0.47));

    let gust = sin(phase_primary) * 0.65 + sin(phase_primary * 0.43 + 1.3) * 0.35;
    let flutter = sin(phase_flutter) * 0.18;
    let bend = clamp(vertex_height_weight, 0.0, 1.0);
    let weight = bend * bend * wind_strength;

    let horiz = wind_dir * (gust * weight) + vec2<f32>(-wind_dir.y, wind_dir.x) * (flutter * weight);
    let vert = -abs(gust) * weight * 0.12 + flutter * weight * 0.25;
    return vec3<f32>(horiz.x, horiz.y, vert);
}

/// Assembles a [`UniversalPbrSurface`] from pre-sampled channel textures and a `UniversalMaterialGpu`.
fn assemble_universal_surface(
    mat: UniversalMaterialGpu,
    albedo_sample: vec4<f32>,
    orm_sample: vec4<f32>,
    emissive_sample: vec4<f32>,
    sss_sample: vec4<f32>,
    alpha_mask_sample: vec4<f32>,
    world_normal: vec3<f32>,
    pixel_pos: vec2<f32>,
) -> UniversalPbrSurface {
    let flags = mat.flags_and_swizzle.x;
    let tint = mat.base_color_alpha_clip.xyz;
    let clip_val = mat.base_color_alpha_clip.w;

    var albedo = tint;
    var raw_alpha = 1.0;
    if ((flags & MAT_FLAG_HAS_ALBEDO_TEX) != 0u) {
        albedo = albedo_sample.rgb * tint;
        raw_alpha = albedo_sample.a;
    }
    if ((flags & MAT_FLAG_HAS_ALPHA_MASK_TEX) != 0u) {
        raw_alpha = alpha_mask_sample.r;
    }
    let alpha_res = eval_alpha_mask(raw_alpha, clip_val, flags, pixel_pos);

    var ao = mat.pbr_scalars.z;
    var roughness = mat.pbr_scalars.x;
    var metallic = mat.pbr_scalars.y;
    if ((flags & MAT_FLAG_HAS_ORM_TEX) != 0u) {
        let unpacked = unpack_orm_swizzle(
            orm_sample,
            mat.flags_and_swizzle.y,
            ao,
            roughness,
            metallic,
        );
        ao = unpacked.x;
        roughness = unpacked.y;
        metallic = unpacked.z;
    }

    var emissive = mat.emissive_color_intensity.xyz * mat.emissive_color_intensity.w;
    if ((flags & MAT_FLAG_HAS_EMISSIVE_TEX) != 0u) {
        emissive = emissive_sample.rgb * max(mat.emissive_color_intensity.xyz, vec3<f32>(1e-3))
            * mat.emissive_color_intensity.w;
    }

    var sss_color = mat.subsurface_color_strength.xyz;
    if ((flags & MAT_FLAG_HAS_SUBSURFACE_TEX) != 0u) {
        sss_color = sss_sample.rgb * max(sss_color, vec3<f32>(0.5));
    }

    var out: UniversalPbrSurface;
    out.albedo = max(albedo, vec3<f32>(0.0));
    out.alpha = alpha_res.x;
    out.normal = normalize(world_normal);
    out.roughness = clamp(roughness, 0.04, 1.0);
    out.metallic = clamp(metallic, 0.0, 1.0);
    out.ao = clamp(ao, 0.0, 1.0);
    out.emissive = max(emissive, vec3<f32>(0.0));
    out.subsurface_color = max(sss_color, vec3<f32>(0.0));
    out.subsurface_strength = mat.subsurface_color_strength.w;
    out.clear_coat = mat.coat_wetness_uv.x;
    out.clear_coat_roughness = clamp(mat.coat_wetness_uv.y, 0.04, 1.0);
    out.wetness_response = mat.coat_wetness_uv.z;
    out.should_discard = alpha_res.y > 0.5;
    return out;
}

fn ggx_distribution(n_dot_h: f32, roughness: f32) -> f32 {
    let a = roughness * roughness;
    let a2 = a * a;
    let denom = n_dot_h * n_dot_h * (a2 - 1.0) + 1.0;
    return a2 / max(UNIVERSAL_PI * denom * denom, 1e-6);
}

fn smith_geometry_ggx(n_dot_v: f32, n_dot_l: f32, roughness: f32) -> f32 {
    let r = roughness + 1.0;
    let k = (r * r) * 0.125;
    let gv = n_dot_v / max(n_dot_v * (1.0 - k) + k, 1e-5);
    let gl = n_dot_l / max(n_dot_l * (1.0 - k) + k, 1e-5);
    return gv * gl;
}

fn fresnel_schlick(cos_theta: f32, f0: vec3<f32>) -> vec3<f32> {
    let x = clamp(1.0 - cos_theta, 0.0, 1.0);
    let x2 = x * x;
    return f0 + (vec3<f32>(1.0) - f0) * (x2 * x2 * x);
}

/// Evaluates physically based GGX direct + ambient + two-sided foliage subsurface wrap +
/// clear-coat dual-lobe + dynamic wetness response + HDR emissive boost.
fn eval_universal_pbr_lighting(
    surf: UniversalPbrSurface,
    flags: u32,
    view_dir_in: vec3<f32>,
    light_dir_in: vec3<f32>,
    light_color: vec3<f32>,
    ambient_color: vec3<f32>,
    global_wetness: f32,
) -> vec3<f32> {
    if ((flags & MAT_FLAG_UNLIT) != 0u) {
        return surf.albedo + surf.emissive;
    }

    let v = normalize(view_dir_in);
    let l = normalize(light_dir_in);
    var n = normalize(surf.normal);
    if ((flags & (MAT_FLAG_TWO_SIDED | MAT_FLAG_TWO_SIDED_FOLIAGE)) != 0u && dot(n, v) < 0.0) {
        n = -n;
    }

    // Dynamic wetness darkens porous albedo and lowers surface roughness.
    let wet = select(0.0, clamp(global_wetness * surf.wetness_response, 0.0, 1.0), (flags & MAT_FLAG_WETNESS_RESPONSE) != 0u);
    let albedo = mix(surf.albedo, surf.albedo * 0.58, wet * (1.0 - surf.metallic));
    let roughness = clamp(mix(surf.roughness, 0.10, wet * 0.85), 0.04, 1.0);

    let h = normalize(v + l);
    let n_dot_v = max(dot(n, v), 1e-4);
    let n_dot_l = max(dot(n, l), 0.0);
    let n_dot_h = max(dot(n, h), 0.0);
    let v_dot_h = max(dot(v, h), 0.0);

    let f0 = mix(vec3<f32>(0.04), albedo, surf.metallic);
    let d_term = ggx_distribution(n_dot_h, roughness);
    let g_term = smith_geometry_ggx(n_dot_v, n_dot_l, roughness);
    let f_term = fresnel_schlick(v_dot_h, f0);

    let spec_num = d_term * g_term * f_term;
    let spec_den = max(4.0 * n_dot_v * n_dot_l, 1e-4);
    var specular = spec_num / spec_den;

    // Optional Clear-Coat dual-lobe specular (obsidian, wet chitin, varnished mod assets).
    if ((flags & MAT_FLAG_CLEAR_COAT) != 0u && surf.clear_coat > 1e-3) {
        let cc_d = ggx_distribution(n_dot_h, surf.clear_coat_roughness);
        let cc_g = smith_geometry_ggx(n_dot_v, n_dot_l, surf.clear_coat_roughness);
        let cc_f = fresnel_schlick(v_dot_h, vec3<f32>(0.04));
        specular = specular + (cc_d * cc_g * cc_f / spec_den) * surf.clear_coat;
    }

    let kd = (vec3<f32>(1.0) - f_term) * (1.0 - surf.metallic);
    let diffuse = kd * albedo / UNIVERSAL_PI;
    var radiance = (diffuse + specular) * light_color * n_dot_l;

    // Two-sided foliage backlit subsurface scattering + wrap lighting (UE5 TwoSidedBxDF energy conservation:
    // uses `SubsurfaceColor / PI` blended gently with `albedo` instead of double-squaring `subsurface_color * albedo`).
    if ((flags & (MAT_FLAG_TWO_SIDED_FOLIAGE | MAT_FLAG_HAS_SUBSURFACE)) != 0u
        && surf.subsurface_strength > 1e-3)
    {
        let wrap = 0.50;
        let wrap_ndl = max((dot(n, l) + wrap) / ((1.0 + wrap) * (1.0 + wrap)), 0.0);
        let back_dir = normalize(l + n * 0.35);
        let back_scatter = pow(clamp(dot(v, -back_dir), 0.0, 1.0), 3.0);
        let two_sided_trans = abs(dot(n, l)) * 0.25;
        let has_sss_col = dot(surf.subsurface_color, vec3<f32>(1.0)) > 1e-3;
        let sss_albedo = select(albedo, mix(albedo, surf.subsurface_color, 0.65), has_sss_col);
        let sss_energy = (back_scatter * 0.90 + wrap_ndl * 0.45 + two_sided_trans) * clamp(surf.subsurface_strength, 0.0, 2.0);
        radiance = radiance + (sss_albedo / UNIVERSAL_PI) * light_color * sss_energy;
    }

    let ambient = ambient_color * albedo * (1.0 - 0.5 * surf.metallic) * surf.ao;
    return ambient + radiance + surf.emissive;
}
