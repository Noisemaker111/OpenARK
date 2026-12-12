//! WGSL evaluation library wrapper, Rust↔WGSL layout contract metadata, CPU reference math,
//! and offline `naga` validation harness for `universal_pbr.wgsl`.

use std::mem::offset_of;

use crate::descriptor::{ChannelSource, OrmChannelSwizzle, UniversalMaterialGpu};

/// Embedded drop-in WGSL evaluation library matching [`UniversalMaterialGpu`] byte-for-byte.
pub const UNIVERSAL_PBR_WGSL: &str = include_str!("universal_pbr.wgsl");

/// Standalone WGSL test harness appended to [`UNIVERSAL_PBR_WGSL`] during offline validation
/// so `naga` compiles and validates every struct field, storage buffer layout, derivative op,
/// triplanar sampler, wind WPO vertex entry point, and PBR fragment entry point.
pub const WGSL_VALIDATION_HARNESS: &str = r#"
@group(0) @binding(0) var<storage, read> materials: array<UniversalMaterialGpu>;
@group(0) @binding(1) var linear_sampler: sampler;
@group(0) @binding(2) var albedo_tex: texture_2d<f32>;
@group(0) @binding(3) var normal_tex: texture_2d<f32>;
@group(0) @binding(4) var orm_tex: texture_2d<f32>;
@group(0) @binding(5) var emissive_tex: texture_2d<f32>;
@group(0) @binding(6) var sss_tex: texture_2d<f32>;
@group(0) @binding(7) var detail_normal_tex: texture_2d<f32>;
@group(0) @binding(8) var alpha_mask_tex: texture_2d<f32>;

struct VsIn {
    @location(0) world_pos: vec3<f32>,
    @location(1) world_normal: vec3<f32>,
    @location(2) world_tangent: vec4<f32>,
    @location(3) uv: vec2<f32>,
    @location(4) wind_weight: f32,
    @location(5) mat_slot: u32,
};

struct VsOut {
    @builtin(position) clip_pos: vec4<f32>,
    @location(0) world_pos: vec3<f32>,
    @location(1) world_normal: vec3<f32>,
    @location(2) world_tangent: vec4<f32>,
    @location(3) uv: vec2<f32>,
    @location(4) @interpolate(flat) mat_slot: u32,
};

@vertex
fn vs_universal_validate(v: VsIn) -> VsOut {
    let mat = materials[v.mat_slot];
    var pos = v.world_pos;
    if (mat_has_flag(mat, MAT_FLAG_WIND_WPO)) {
        pos = pos + eval_wind_wpo(pos, v.wind_weight, mat.detail_triplanar_wind.w, 1.5, vec2<f32>(1.0, 0.3));
    }
    var out: VsOut;
    out.clip_pos = vec4<f32>(pos, 1.0);
    out.world_pos = pos;
    out.world_normal = v.world_normal;
    out.world_tangent = v.world_tangent;
    out.uv = v.uv * mat.coat_wetness_uv.w;
    out.mat_slot = v.mat_slot;
    return out;
}

@fragment
fn fs_universal_validate(in_v: VsOut) -> @location(0) vec4<f32> {
    let mat = materials[in_v.mat_slot];
    let tri_scale = mat.detail_triplanar_wind.z;
    let is_triplanar = mat_has_flag(mat, MAT_FLAG_TRIPLANAR_WORLD_ALIGNED);
    let is_bc5 = mat_has_flag(mat, MAT_FLAG_NORMAL_IS_BC5);
    let is_detail_bc5 = mat_has_flag(mat, MAT_FLAG_DETAIL_NORMAL_IS_BC5);
    let n_strength = mat.pbr_scalars.w;

    // Sample unconditionally to preserve strict WGSL derivative/sampling uniformity.
    let alb_uv = textureSample(albedo_tex, linear_sampler, in_v.uv);
    let alb_tri = sample_triplanar_rgba(albedo_tex, linear_sampler, in_v.world_pos, in_v.world_normal, tri_scale);
    let alb_sample = select(alb_uv, alb_tri, is_triplanar);

    let orm_uv = textureSample(orm_tex, linear_sampler, in_v.uv);
    let orm_tri = sample_triplanar_rgba(orm_tex, linear_sampler, in_v.world_pos, in_v.world_normal, tri_scale);
    let orm_sample = select(orm_uv, orm_tri, is_triplanar);

    let em_sample = textureSample(emissive_tex, linear_sampler, in_v.uv);
    let sss_sample = textureSample(sss_tex, linear_sampler, in_v.uv);
    let alpha_sample = textureSample(alpha_mask_tex, linear_sampler, in_v.uv);

    let base_ts_n = decode_tangent_normal(textureSample(normal_tex, linear_sampler, in_v.uv), is_bc5, n_strength);
    let det_ts_n = decode_tangent_normal(
        textureSample(detail_normal_tex, linear_sampler, in_v.uv * mat.detail_triplanar_wind.x),
        is_detail_bc5,
        1.0,
    );
    let merged_ts_n = select(
        base_ts_n,
        blend_detail_normal_udn(base_ts_n, det_ts_n, mat.detail_triplanar_wind.y),
        mat_has_flag(mat, MAT_FLAG_DETAIL_NORMAL),
    );
    let uv_world_n = apply_tangent_normal(in_v.world_normal, in_v.world_tangent, in_v.world_pos, in_v.uv, merged_ts_n);
    let tri_world_n = sample_triplanar_normal_world(
        normal_tex,
        linear_sampler,
        in_v.world_pos,
        in_v.world_normal,
        tri_scale,
        is_bc5,
        n_strength,
    );
    let mapped_n = select(uv_world_n, tri_world_n, is_triplanar);
    let final_n = select(normalize(in_v.world_normal), mapped_n, mat_has_flag(mat, MAT_FLAG_HAS_NORMAL_TEX));

    let surf = assemble_universal_surface(
        mat,
        alb_sample,
        orm_sample,
        em_sample,
        sss_sample,
        alpha_sample,
        final_n,
        in_v.clip_pos.xy,
    );
    if (surf.should_discard) {
        discard;
    }
    let lit = eval_universal_pbr_lighting(
        surf,
        mat.flags_and_swizzle.x,
        normalize(vec3<f32>(0.0, 0.0, 1.0)),
        normalize(vec3<f32>(0.4, 0.6, 0.7)),
        vec3<f32>(2.4, 2.2, 2.0),
        vec3<f32>(0.18, 0.22, 0.28),
        0.35,
    );
    return vec4<f32>(lit, surf.alpha);
}
"#;

/// Combines [`UNIVERSAL_PBR_WGSL`] and [`WGSL_VALIDATION_HARNESS`] into a complete WGSL module.
pub fn combined_validation_wgsl() -> String {
    let mut s = String::with_capacity(UNIVERSAL_PBR_WGSL.len() + WGSL_VALIDATION_HARNESS.len() + 2);
    s.push_str(UNIVERSAL_PBR_WGSL);
    s.push('\n');
    s.push_str(WGSL_VALIDATION_HARNESS);
    s
}

/// Expected Rust field name & byte offset for Rust↔WGSL ABI parity verification.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FieldOffsetExpectation {
    pub name: &'static str,
    pub byte_offset: usize,
    pub byte_size: usize,
}

/// Exact Rust `#[repr(C)]` field layout of [`UniversalMaterialGpu`].
pub const RUST_UNIVERSAL_MATERIAL_LAYOUT: &[FieldOffsetExpectation] = &[
    FieldOffsetExpectation {
        name: "tex_primary",
        byte_offset: offset_of!(UniversalMaterialGpu, tex_primary),
        byte_size: 16,
    },
    FieldOffsetExpectation {
        name: "tex_secondary",
        byte_offset: offset_of!(UniversalMaterialGpu, tex_secondary),
        byte_size: 16,
    },
    FieldOffsetExpectation {
        name: "flags_and_swizzle",
        byte_offset: offset_of!(UniversalMaterialGpu, flags_and_swizzle),
        byte_size: 16,
    },
    FieldOffsetExpectation {
        name: "base_color_alpha_clip",
        byte_offset: offset_of!(UniversalMaterialGpu, base_color_alpha_clip),
        byte_size: 16,
    },
    FieldOffsetExpectation {
        name: "pbr_scalars",
        byte_offset: offset_of!(UniversalMaterialGpu, pbr_scalars),
        byte_size: 16,
    },
    FieldOffsetExpectation {
        name: "emissive_color_intensity",
        byte_offset: offset_of!(UniversalMaterialGpu, emissive_color_intensity),
        byte_size: 16,
    },
    FieldOffsetExpectation {
        name: "subsurface_color_strength",
        byte_offset: offset_of!(UniversalMaterialGpu, subsurface_color_strength),
        byte_size: 16,
    },
    FieldOffsetExpectation {
        name: "detail_triplanar_wind",
        byte_offset: offset_of!(UniversalMaterialGpu, detail_triplanar_wind),
        byte_size: 16,
    },
    FieldOffsetExpectation {
        name: "coat_wetness_uv",
        byte_offset: offset_of!(UniversalMaterialGpu, coat_wetness_uv),
        byte_size: 16,
    },
];

/// Pure-Rust reference mirror of WGSL `unpack_orm_swizzle` for offline parity verification.
pub fn cpu_unpack_orm_swizzle(
    sample: [f32; 4],
    swizzle: OrmChannelSwizzle,
    fallback_ao: f32,
    fallback_rough: f32,
    fallback_metal: f32,
) -> [f32; 3] {
    let pick = |src: ChannelSource, fb: f32| match src {
        ChannelSource::R => sample[0],
        ChannelSource::G => sample[1],
        ChannelSource::B => sample[2],
        ChannelSource::A => sample[3],
        ChannelSource::ConstZero => 0.0,
        ChannelSource::ConstOne => 1.0,
        ChannelSource::FallbackScalar => fb,
    };
    let (ao_src, rough_src, metal_src) = swizzle.channel_sources();
    [
        pick(ao_src, fallback_ao).clamp(0.0, 1.0),
        pick(rough_src, fallback_rough).clamp(0.04, 1.0),
        pick(metal_src, fallback_metal).clamp(0.0, 1.0),
    ]
}

/// Pure-Rust reference mirror of WGSL `decode_tangent_normal` (BC5 Z-reconstruction & RGBA8).
pub fn cpu_decode_tangent_normal(sample: [f32; 4], is_bc5: bool, strength: f32) -> [f32; 3] {
    let safe_strength = strength.clamp(0.0, 4.0);
    let x = (sample[0] * 2.0 - 1.0) * safe_strength;
    let y = (sample[1] * 2.0 - 1.0) * safe_strength;
    let z = if is_bc5 {
        let len_sq = (x * x + y * y).clamp(0.0, 0.9999);
        (1.0 - len_sq).max(1e-4).sqrt()
    } else {
        let raw_z = sample[2] * 2.0 - 1.0;
        let recon_z = (1.0 - (x * x + y * y).clamp(0.0, 0.9999)).max(1e-4).sqrt();
        if raw_z > 0.05 {
            raw_z
        } else {
            recon_z
        }
    };
    let inv = 1.0 / (x * x + y * y + z * z).sqrt().max(1e-6);
    [x * inv, y * inv, z * inv]
}

#[inline]
fn vec3_cross(a: [f32; 3], b: [f32; 3]) -> [f32; 3] {
    [
        a[1] * b[2] - a[2] * b[1],
        a[2] * b[0] - a[0] * b[2],
        a[0] * b[1] - a[1] * b[0],
    ]
}

#[inline]
fn vec3_dot(a: [f32; 3], b: [f32; 3]) -> f32 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

#[inline]
fn vec3_norm(v: [f32; 3]) -> [f32; 3] {
    let inv = 1.0 / vec3_dot(v, v).sqrt().max(1e-12);
    [v[0] * inv, v[1] * inv, v[2] * inv]
}

/// Pure-Rust reference mirror of WGSL `compute_cotangent_frame_from_derivs`,
/// returning `[T, B, N]` columns where `T = +grad u` and `B = +grad v` regardless of
/// world-space handedness (`det > 0` UE5 left-handed or `det < 0` right-handed / mirrored).
pub fn cpu_compute_cotangent_frame_from_derivs(
    n_world: [f32; 3],
    dp1: [f32; 3],
    dp2: [f32; 3],
    duv1: [f32; 2],
    duv2: [f32; 2],
) -> [[f32; 3]; 3] {
    let dp2perp = vec3_cross(dp2, n_world);
    let dp1perp = vec3_cross(n_world, dp1);
    let det = vec3_dot(dp1, dp2perp);
    let det_sign = if det < 0.0 { -1.0 } else { 1.0 };
    let t_raw = [
        (dp2perp[0] * duv1[0] + dp1perp[0] * duv2[0]) * det_sign,
        (dp2perp[1] * duv1[0] + dp1perp[1] * duv2[0]) * det_sign,
        (dp2perp[2] * duv1[0] + dp1perp[2] * duv2[0]) * det_sign,
    ];
    let b_raw = [
        (dp2perp[0] * duv1[1] + dp1perp[0] * duv2[1]) * det_sign,
        (dp2perp[1] * duv1[1] + dp1perp[1] * duv2[1]) * det_sign,
        (dp2perp[2] * duv1[1] + dp1perp[2] * duv2[1]) * det_sign,
    ];
    let t_len_sq = vec3_dot(t_raw, t_raw);
    let b_len_sq = vec3_dot(b_raw, b_raw);
    if t_len_sq.max(b_len_sq) < 1e-12 {
        let up = if n_world[2].abs() > 0.95 {
            [1.0, 0.0, 0.0]
        } else {
            [0.0, 0.0, 1.0]
        };
        let fallback_t = vec3_norm(vec3_cross(up, n_world));
        let fallback_b = vec3_cross(n_world, fallback_t);
        return [fallback_t, fallback_b, n_world];
    }
    let (t_unit, b_unit) = if t_len_sq >= 1e-12 {
        let tu = vec3_norm(t_raw);
        let bu = if b_len_sq >= 1e-12 {
            vec3_norm(b_raw)
        } else {
            vec3_cross(n_world, tu)
        };
        (tu, bu)
    } else {
        let bu = vec3_norm(b_raw);
        (vec3_cross(bu, n_world), bu)
    };
    [t_unit, b_unit, n_world]
}

/// Pure-Rust reference mirror of WGSL `apply_tangent_normal` for offline `E008` parity tests.
pub fn cpu_apply_tangent_normal(
    n_world_in: [f32; 3],
    tangent_world: [f32; 4],
    dp1: [f32; 3],
    dp2: [f32; 3],
    duv1: [f32; 2],
    duv2: [f32; 2],
    ts_normal: [f32; 3],
) -> [f32; 3] {
    let n_world = vec3_norm(n_world_in);
    let tbn = if tangent_world[0] * tangent_world[0]
        + tangent_world[1] * tangent_world[1]
        + tangent_world[2] * tangent_world[2]
        > 0.25
    {
        let t_raw = vec3_norm([tangent_world[0], tangent_world[1], tangent_world[2]]);
        let ndt = vec3_dot(n_world, t_raw);
        let t = vec3_norm([
            t_raw[0] - n_world[0] * ndt,
            t_raw[1] - n_world[1] * ndt,
            t_raw[2] - n_world[2] * ndt,
        ]);
        let sign_w = if tangent_world[3] >= 0.0 { 1.0 } else { -1.0 };
        let b_raw = vec3_cross(n_world, t);
        let b = [b_raw[0] * sign_w, b_raw[1] * sign_w, b_raw[2] * sign_w];
        [t, b, n_world]
    } else {
        cpu_compute_cotangent_frame_from_derivs(n_world, dp1, dp2, duv1, duv2)
    };
    vec3_norm([
        tbn[0][0] * ts_normal[0] + tbn[1][0] * ts_normal[1] + tbn[2][0] * ts_normal[2],
        tbn[0][1] * ts_normal[0] + tbn[1][1] * ts_normal[1] + tbn[2][1] * ts_normal[2],
        tbn[0][2] * ts_normal[0] + tbn[1][2] * ts_normal[1] + tbn[2][2] * ts_normal[2],
    ])
}

/// Pure-Rust reference mirror of WGSL `sample_triplanar_normal_world` given pre-sampled
/// X/Y/Z projection normal texels (`DirectX -Y` UE5 convention).
pub fn cpu_blend_triplanar_normal_world(
    n_world_in: [f32; 3],
    sample_x: [f32; 4],
    sample_y: [f32; 4],
    sample_z: [f32; 4],
    is_bc5: bool,
    strength: f32,
) -> [f32; 3] {
    let n_world = vec3_norm(n_world_in);
    let w = cpu_triplanar_blend_weights(n_world, 4.0);
    let tx = cpu_decode_tangent_normal(sample_x, is_bc5, strength);
    let ty = cpu_decode_tangent_normal(sample_y, is_bc5, strength);
    let tz = cpu_decode_tangent_normal(sample_z, is_bc5, strength);

    let nx = [n_world[0], n_world[1] + tx[0], n_world[2] - tx[1]];
    let ny = [n_world[0] + ty[0], n_world[1], n_world[2] - ty[1]];
    let nz = [n_world[0] + tz[0], n_world[1] + tz[1], n_world[2]];
    vec3_norm([
        nx[0] * w[0] + ny[0] * w[1] + nz[0] * w[2],
        nx[1] * w[0] + ny[1] * w[1] + nz[1] * w[2],
        nx[2] * w[0] + ny[2] * w[1] + nz[2] * w[2],
    ])
}

/// Pure-Rust reference mirror of WGSL `blend_detail_normal_udn`.
pub fn cpu_blend_detail_normal_udn(base_n: [f32; 3], detail_n: [f32; 3], weight: f32) -> [f32; 3] {
    let x = base_n[0] + detail_n[0] * weight;
    let y = base_n[1] + detail_n[1] * weight;
    let z = base_n[2].max(1e-4);
    let inv = 1.0 / (x * x + y * y + z * z).sqrt().max(1e-6);
    [x * inv, y * inv, z * inv]
}

/// Pure-Rust reference mirror of WGSL `triplanar_blend_weights`.
pub fn cpu_triplanar_blend_weights(n_world: [f32; 3], sharpness: f32) -> [f32; 3] {
    let len = (n_world[0] * n_world[0] + n_world[1] * n_world[1] + n_world[2] * n_world[2])
        .sqrt()
        .max(1e-6);
    let wx = (n_world[0].abs() / len).max(1e-4).powf(sharpness);
    let wy = (n_world[1].abs() / len).max(1e-4).powf(sharpness);
    let wz = (n_world[2].abs() / len).max(1e-4).powf(sharpness);
    let sum = (wx + wy + wz).max(1e-5);
    [wx / sum, wy / sum, wz / sum]
}

/// Pure-Rust reference mirror of WGSL `eval_wind_wpo`.
pub fn cpu_eval_wind_wpo(
    world_pos: [f32; 3],
    vertex_height_weight: f32,
    wind_strength: f32,
    time_sec: f32,
    wind_dir_in: [f32; 2],
) -> [f32; 3] {
    if wind_strength <= 1e-4 || vertex_height_weight <= 1e-4 {
        return [0.0, 0.0, 0.0];
    }
    let dir_len = (wind_dir_in[0] * wind_dir_in[0] + wind_dir_in[1] * wind_dir_in[1])
        .sqrt()
        .max(1e-4);
    let wind_dir = [wind_dir_in[0] / dir_len, wind_dir_in[1] / dir_len];
    let phase_primary = time_sec * 1.65 + (world_pos[0] * 0.21 + world_pos[1] * 0.17) + world_pos[2] * 0.09;
    let phase_flutter = time_sec * 4.30 + (world_pos[0] * 0.73 + world_pos[1] * 0.61 + world_pos[2] * 0.47);
    let gust = phase_primary.sin() * 0.65 + (phase_primary * 0.43 + 1.3).sin() * 0.35;
    let flutter = phase_flutter.sin() * 0.18;
    let bend = vertex_height_weight.clamp(0.0, 1.0);
    let weight = bend * bend * wind_strength;
    let hx = wind_dir[0] * (gust * weight) - wind_dir[1] * (flutter * weight);
    let hy = wind_dir[1] * (gust * weight) + wind_dir[0] * (flutter * weight);
    let hz = -gust.abs() * weight * 0.12 + flutter * weight * 0.25;
    [hx, hy, hz]
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::descriptor::MaterialFeatureFlags;

    #[test]
    fn wgsl_parses_and_validates_with_naga_all_flags() {
        let src = combined_validation_wgsl();
        let module = naga::front::wgsl::parse_str(&src)
            .unwrap_or_else(|e| panic!("WGSL parse error:\n{}", e.emit_to_string(&src)));

        let mut validator =
            naga::valid::Validator::new(naga::valid::ValidationFlags::all(), naga::valid::Capabilities::all());
        let info = validator
            .validate(&module)
            .unwrap_or_else(|e| panic!("WGSL validation error: {e:?}"));

        // Ensure both vertex & fragment validation entry points survived validation.
        assert_eq!(module.entry_points.len(), 2);
        assert_eq!(module.entry_points[0].name, "vs_universal_validate");
        assert_eq!(module.entry_points[1].name, "fs_universal_validate");
        let _vs_info = info.get_entry_point(0);
        let _fs_info = info.get_entry_point(1);
    }

    #[test]
    fn wgsl_universal_material_gpu_matches_rust_layout_byte_for_byte() {
        let src = combined_validation_wgsl();
        let module = naga::front::wgsl::parse_str(&src).expect("valid WGSL");

        let mat_ty = module
            .types
            .iter()
            .find_map(|(_, ty)| {
                if ty.name.as_deref() == Some("UniversalMaterialGpu") {
                    Some(ty)
                } else {
                    None
                }
            })
            .expect("UniversalMaterialGpu struct must exist in WGSL");

        let naga::TypeInner::Struct { members, span } = &mat_ty.inner else {
            panic!("UniversalMaterialGpu must be a WGSL struct");
        };

        assert_eq!(
            *span as usize,
            UniversalMaterialGpu::SIZE_BYTES,
            "WGSL struct span must match Rust size_of::<UniversalMaterialGpu>()"
        );
        assert_eq!(
            members.len(),
            RUST_UNIVERSAL_MATERIAL_LAYOUT.len(),
            "WGSL struct member count must match Rust"
        );

        for (wgsl_member, rust_field) in members.iter().zip(RUST_UNIVERSAL_MATERIAL_LAYOUT.iter()) {
            assert_eq!(
                wgsl_member.name.as_deref(),
                Some(rust_field.name),
                "Field name mismatch"
            );
            assert_eq!(
                wgsl_member.offset as usize, rust_field.byte_offset,
                "Byte offset mismatch for field `{}`",
                rust_field.name
            );
        }
    }

    #[test]
    fn wgsl_feature_flag_constants_match_rust_bits() {
        let expected: &[(&str, MaterialFeatureFlags)] = &[
            ("MAT_FLAG_HAS_ALBEDO_TEX", MaterialFeatureFlags::HAS_ALBEDO_TEX),
            ("MAT_FLAG_HAS_NORMAL_TEX", MaterialFeatureFlags::HAS_NORMAL_TEX),
            ("MAT_FLAG_HAS_ORM_TEX", MaterialFeatureFlags::HAS_ORM_TEX),
            ("MAT_FLAG_HAS_EMISSIVE_TEX", MaterialFeatureFlags::HAS_EMISSIVE_TEX),
            ("MAT_FLAG_HAS_SUBSURFACE", MaterialFeatureFlags::HAS_SUBSURFACE),
            ("MAT_FLAG_TWO_SIDED_FOLIAGE", MaterialFeatureFlags::TWO_SIDED_FOLIAGE),
            ("MAT_FLAG_ALPHA_MASKED", MaterialFeatureFlags::ALPHA_MASKED),
            (
                "MAT_FLAG_TRIPLANAR_WORLD_ALIGNED",
                MaterialFeatureFlags::TRIPLANAR_WORLD_ALIGNED,
            ),
            ("MAT_FLAG_WIND_WPO", MaterialFeatureFlags::WIND_WPO),
            ("MAT_FLAG_DETAIL_NORMAL", MaterialFeatureFlags::DETAIL_NORMAL),
            ("MAT_FLAG_CLEAR_COAT", MaterialFeatureFlags::CLEAR_COAT),
            ("MAT_FLAG_UNLIT", MaterialFeatureFlags::UNLIT),
            ("MAT_FLAG_WETNESS_RESPONSE", MaterialFeatureFlags::WETNESS_RESPONSE),
            ("MAT_FLAG_HAS_SUBSURFACE_TEX", MaterialFeatureFlags::HAS_SUBSURFACE_TEX),
            ("MAT_FLAG_HAS_ALPHA_MASK_TEX", MaterialFeatureFlags::HAS_ALPHA_MASK_TEX),
            ("MAT_FLAG_TWO_SIDED", MaterialFeatureFlags::TWO_SIDED),
            ("MAT_FLAG_NORMAL_IS_BC5", MaterialFeatureFlags::NORMAL_IS_BC5),
            ("MAT_FLAG_ALPHA_TO_COVERAGE", MaterialFeatureFlags::ALPHA_TO_COVERAGE),
            ("MAT_FLAG_TRANSLUCENT", MaterialFeatureFlags::TRANSLUCENT),
            (
                "MAT_FLAG_DETAIL_NORMAL_IS_BC5",
                MaterialFeatureFlags::DETAIL_NORMAL_IS_BC5,
            ),
        ];

        for (wgsl_name, rust_flag) in expected {
            let bit_index = rust_flag.bits().trailing_zeros();
            let needle = format!("const {wgsl_name}: u32 = 1u << {bit_index}u;");
            assert!(
                UNIVERSAL_PBR_WGSL.contains(&needle),
                "WGSL missing exact flag declaration `{needle}`"
            );
        }
    }

    #[test]
    fn cpu_reference_math_matches_pbr_invariants() {
        // Swizzle unpacking across all 8 layouts.
        let tex = [0.2, 0.5, 0.8, 1.0];
        assert_eq!(
            cpu_unpack_orm_swizzle(tex, OrmChannelSwizzle::Orm, 1.0, 0.9, 0.0),
            [0.2, 0.5, 0.8]
        );
        assert_eq!(
            cpu_unpack_orm_swizzle(tex, OrmChannelSwizzle::Ord, 1.0, 0.9, 0.7),
            [0.2, 0.5, 0.0]
        );
        assert_eq!(
            cpu_unpack_orm_swizzle(tex, OrmChannelSwizzle::Mrao, 1.0, 0.9, 0.0),
            [0.8, 0.5, 0.2]
        );
        assert_eq!(
            cpu_unpack_orm_swizzle(tex, OrmChannelSwizzle::Rmo, 1.0, 0.9, 0.0),
            [0.8, 0.2, 0.5]
        );
        assert_eq!(
            cpu_unpack_orm_swizzle(tex, OrmChannelSwizzle::Srm, 0.3, 0.9, 0.0),
            [1.0, 0.5, 0.8]
        );
        assert_eq!(
            cpu_unpack_orm_swizzle(tex, OrmChannelSwizzle::SingleChannelRoughness, 0.4, 0.9, 0.3),
            [1.0, 0.2, 0.3]
        );

        // BC5 normal reconstruction produces unit-length tangent normals.
        let flat_bc5 = cpu_decode_tangent_normal([0.5, 0.5, 0.0, 1.0], true, 1.0);
        assert!((flat_bc5[0]).abs() < 1e-5 && (flat_bc5[1]).abs() < 1e-5 && (flat_bc5[2] - 1.0).abs() < 1e-5);

        let tilted_bc5 = cpu_decode_tangent_normal([0.75, 0.25, 0.0, 1.0], true, 1.0);
        let len = (tilted_bc5[0].powi(2) + tilted_bc5[1].powi(2) + tilted_bc5[2].powi(2)).sqrt();
        assert!((len - 1.0).abs() < 1e-5);
        assert!(tilted_bc5[2] > 0.5);

        // UDN detail normal blend stays unit length.
        let blended = cpu_blend_detail_normal_udn(tilted_bc5, [0.2, -0.1, 0.974], 0.5);
        let blen = (blended[0].powi(2) + blended[1].powi(2) + blended[2].powi(2)).sqrt();
        assert!((blen - 1.0).abs() < 1e-5);

        // Triplanar weights sum to 1.0.
        let w = cpu_triplanar_blend_weights([0.3, 0.7, 0.6], 4.0);
        assert!((w[0] + w[1] + w[2] - 1.0).abs() < 1e-5);

        // Wind WPO is strictly anchored at root (weight = 0) and finite/non-zero at frond tip.
        assert_eq!(
            cpu_eval_wind_wpo([10.0, 20.0, 5.0], 0.0, 0.3, 2.0, [1.0, 0.0]),
            [0.0, 0.0, 0.0]
        );
        let tip = cpu_eval_wind_wpo([10.0, 20.0, 5.0], 1.0, 0.3, 2.0, [1.0, 0.2]);
        assert!(tip.iter().all(|v| v.is_finite()));
        assert!(tip[0].abs() + tip[1].abs() + tip[2].abs() > 1e-4);
    }

    #[test]
    fn wgsl_swizzle_source_constants_match_rust_channel_source() {
        let expected: &[(&str, ChannelSource)] = &[
            ("SWIZZLE_SRC_R", ChannelSource::R),
            ("SWIZZLE_SRC_G", ChannelSource::G),
            ("SWIZZLE_SRC_B", ChannelSource::B),
            ("SWIZZLE_SRC_A", ChannelSource::A),
            ("SWIZZLE_SRC_CONST_ZERO", ChannelSource::ConstZero),
            ("SWIZZLE_SRC_CONST_ONE", ChannelSource::ConstOne),
            ("SWIZZLE_SRC_FALLBACK", ChannelSource::FallbackScalar),
        ];
        for (wgsl_name, src) in expected {
            let needle = format!("const {wgsl_name}: u32 = {}u;", *src as u32);
            assert!(
                UNIVERSAL_PBR_WGSL.contains(&needle),
                "WGSL missing exact swizzle declaration `{needle}`"
            );
        }
    }

    #[test]
    fn e008_directx_minus_y_normal_and_tbn_handedness_never_invert_lighting() {
        // DirectX / UE5 BC5 normal map texels (raw R=nx, G=ny_dx from material_vt.rs):
        // - Top slope of a raised rock/pebble: G < 0.5 (dark green, ny_dx < 0) -> MUST tilt +Z (UP toward sun!)
        // - Bottom slope of a raised rock/pebble: G > 0.5 (bright green, ny_dx > 0) -> MUST tilt -Z (DOWN into shadow!)
        // - Right slope of a raised rock/pebble: R > 0.5 (nx > 0) -> MUST tilt along +U (screen RIGHT!)
        let dx_bump_top = cpu_decode_tangent_normal([0.5, 0.125, 0.0, 1.0], true, 1.0);
        let dx_bump_bottom = cpu_decode_tangent_normal([0.5, 0.875, 0.0, 1.0], true, 1.0);
        let dx_bump_right = cpu_decode_tangent_normal([0.875, 0.5, 0.0, 1.0], true, 1.0);

        // 1. Live UE5 Left-Handed Z-Up world (Forward=+X, Right=+Y, Up=+Z, Vulkan dpdy=-Z, UE5 top-down UV):
        // Wall facing camera at N=(-1,0,0), screen-right dp1=(0,1,0), screen-down dp2=(0,0,-1).
        let ue_n = [-1.0, 0.0, 0.0];
        let ue_dp1 = [0.0, 1.0, 0.0];
        let ue_dp2 = [0.0, 0.0, -1.0];
        let duv1 = [1.0, 0.0];
        let duv2 = [0.0, 1.0];

        let wn_top = cpu_apply_tangent_normal(ue_n, [0.0; 4], ue_dp1, ue_dp2, duv1, duv2, dx_bump_top);
        let wn_bot = cpu_apply_tangent_normal(ue_n, [0.0; 4], ue_dp1, ue_dp2, duv1, duv2, dx_bump_bottom);
        let wn_right = cpu_apply_tangent_normal(ue_n, [0.0; 4], ue_dp1, ue_dp2, duv1, duv2, dx_bump_right);
        assert!(
            wn_top[2] > 0.65,
            "UE5 DirectX bump TOP must tilt +Z (UP toward sun), got {wn_top:?}"
        );
        assert!(
            wn_bot[2] < -0.65,
            "UE5 DirectX bump BOTTOM must tilt -Z (DOWN), got {wn_bot:?}"
        );
        assert!(
            wn_right[1] > 0.65,
            "UE5 DirectX bump RIGHT must tilt +Y (screen right), got {wn_right:?}"
        );

        // Explicit UE5 vertex tangent (TangentX=+Y, TangentZ.w=+1) must match cotangent frame identically!
        let wn_explicit_top =
            cpu_apply_tangent_normal(ue_n, [0.0, 1.0, 0.0, 1.0], ue_dp1, ue_dp2, duv1, duv2, dx_bump_top);
        for c in 0..3 {
            assert!(
                (wn_explicit_top[c] - wn_top[c]).abs() < 1e-4,
                "Explicit UE5 vertex tangent diverged from cotangent frame on axis {c}: {wn_explicit_top:?} vs {wn_top:?}"
            );
        }

        // 2. Right-Handed Z-Up world (Forward=+Y, Right=+X, Up=+Z, Vulkan dpdy=-Z, det < 0):
        // det_sign must preserve identical physical bump orientation without flipping T or B!
        let rh_n = [0.0, -1.0, 0.0];
        let rh_dp1 = [1.0, 0.0, 0.0];
        let rh_dp2 = [0.0, 0.0, -1.0];
        let rh_top = cpu_apply_tangent_normal(rh_n, [0.0; 4], rh_dp1, rh_dp2, duv1, duv2, dx_bump_top);
        let rh_right = cpu_apply_tangent_normal(rh_n, [0.0; 4], rh_dp1, rh_dp2, duv1, duv2, dx_bump_right);
        assert!(
            rh_top[2] > 0.65,
            "RH det<0 DirectX bump TOP must STILL tilt +Z (UP), got {rh_top:?}"
        );
        assert!(
            rh_right[0] > 0.65,
            "RH det<0 DirectX bump RIGHT must STILL tilt +X (right), got {rh_right:?}"
        );

        // 3. Non-uniformly stretched UVs (10:1 aspect ratio) must preserve full unit-length T and B!
        let stretched = cpu_compute_cotangent_frame_from_derivs(ue_n, ue_dp1, ue_dp2, [10.0, 0.0], [0.0, 1.0]);
        let t_len = vec3_dot(stretched[0], stretched[0]).sqrt();
        let b_len = vec3_dot(stretched[1], stretched[1]).sqrt();
        assert!(
            (t_len - 1.0).abs() < 1e-5,
            "T must be unit length on 10:1 stretched UVs, got {t_len}"
        );
        assert!(
            (b_len - 1.0).abs() < 1e-5,
            "B must be unit length on 10:1 stretched UVs, got {b_len}"
        );

        // 4. Triplanar cliffs on ALL 4 vertical faces (+X, -X, +Y, -Y) must tilt DirectX bump TOP upward (+Z)!
        let top_sample = [0.5, 0.125, 0.0, 1.0];
        for cliff_n in [[-1.0, 0.0, 0.0], [1.0, 0.0, 0.0], [0.0, -1.0, 0.0], [0.0, 1.0, 0.0]] {
            let tri_n = cpu_blend_triplanar_normal_world(cliff_n, top_sample, top_sample, top_sample, true, 1.0);
            assert!(
                tri_n[2] > 0.5,
                "Triplanar cliff {cliff_n:?} DirectX bump TOP must tilt +Z (UP), got {tri_n:?}"
            );
        }

        // 5. Negative normal strength is clamped safely to 0 (flat normal, never inverted!).
        let clamped_neg = cpu_decode_tangent_normal([0.9, 0.1, 0.0, 1.0], true, -2.0);
        assert!(clamped_neg[0].abs() < 1e-5 && clamped_neg[1].abs() < 1e-5 && (clamped_neg[2] - 1.0).abs() < 1e-5);
    }
}
