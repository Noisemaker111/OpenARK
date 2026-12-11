//! Zero-dependency binary scene snapshot recorder & loader for instant `<1 s` offline RTX 3070
//! visual & performance iteration without relaunching `ArkAscended.exe`.
//!
//! Supports:
//! - **v1 (`ARKVKSP1`)**: base meshes, skeletal meshes, VT/non-VT textures, and `LiveFramePacket`.
//! - **v2 (`ARKVKSP2`)**: backward-compatible superset adding rich PBR material descriptors
//!   (albedo/normal/ORM/emissive maps + tint), decoded Nanite meshes, Landscape weightmap splat
//!   masks, beach/foliage clutter instance batches, and native Slate HUD overlay buffers.

use std::{
    fs::File,
    io::{BufReader, BufWriter, Read, Write},
    path::Path,
};

use bytemuck::{cast_slice, Pod, Zeroable};

use crate::live::{
    LiveBoneMatrix, LiveFramePacket, LiveFrameParams, LiveInstance, LiveLandscapeDraw, LiveLight,
    LiveMaterialBinding, LiveMeshDraw, LiveSkinnedDraw, LiveSkinnedInstance, LiveSkinnedVertex,
    LiveTextureFormat, LiveVertex, UniversalMaterialGpu,
};

const MAGIC_V1: &[u8; 8] = b"ARKVKSP1";
const MAGIC_V2: &[u8; 8] = b"ARKVKSP2";
/// Extension trailer tag after Section 5 (`slate_overlay`) for live `UniversalMaterialGpu` table,
/// per-material texture bindings, and `LiveFrameParams` (EOF-safe for earlier 5-section v2 files).
const V2_LIVE_EXT_TAG: u8 = 0xA2;
/// Extension trailer tag after Section 8 (`frame_params`) storing exact per-vertex `[f32; 4]`
/// tangents for `base.meshes`, `base.skinned_meshes`, and `nanite_meshes` (EOF-safe for legacy
/// `ARKVKSP1` and 5-/8-section `ARKVKSP2` files whose tangents are synthesized from UVs on load).
const V2_TANGENT_EXT_TAG: u8 = 0xA3;

/// Legacy 32-byte on-disk static/landscape vertex layout (without `tangent: [f32; 4]`).
#[repr(C)]
#[derive(Clone, Copy, Debug, Pod, Zeroable)]
struct LegacyLiveVertex {
    pos: [f32; 3],
    normal: [f32; 3],
    uv: [f32; 2],
}

/// Legacy 64-byte on-disk skinned vertex layout (without `tangent: [f32; 4]`).
#[repr(C)]
#[derive(Clone, Copy, Debug, Pod, Zeroable)]
struct LegacyLiveSkinnedVertex {
    pos: [f32; 3],
    normal: [f32; 3],
    uv: [f32; 2],
    joints: [u32; 4],
    weights: [f32; 4],
}

#[inline]
fn orthonormal_tangent(normal: [f32; 3]) -> [f32; 4] {
    let n_len_sq = normal[0] * normal[0] + normal[1] * normal[1] + normal[2] * normal[2];
    let n = if n_len_sq > 1e-12 && n_len_sq.is_finite() {
        let inv = n_len_sq.sqrt().recip();
        [normal[0] * inv, normal[1] * inv, normal[2] * inv]
    } else {
        [0.0, 0.0, 1.0]
    };
    let up = if n[2].abs() < 0.999 {
        [0.0f32, 0.0, 1.0]
    } else {
        [1.0f32, 0.0, 0.0]
    };
    let tx = up[1] * n[2] - up[2] * n[1];
    let ty = up[2] * n[0] - up[0] * n[2];
    let tz = up[0] * n[1] - up[1] * n[0];
    let len_sq = tx * tx + ty * ty + tz * tz;
    if len_sq > 1e-12 && len_sq.is_finite() {
        let inv = len_sq.sqrt().recip();
        [tx * inv, ty * inv, tz * inv, 1.0]
    } else {
        [1.0, 0.0, 0.0, 1.0]
    }
}

/// Deterministic area-weighted MikkTSpace-style triangle-UV tangent synthesizer used to upgrade
/// legacy `ARKVKSP1` / `ARKVKSP2` snapshots lacking stored per-vertex tangents.
#[must_use]
pub fn synthesize_mesh_tangents(
    positions: &[[f32; 3]],
    normals: &[[f32; 3]],
    uvs: &[[f32; 2]],
    indices: &[u32],
) -> Vec<[f32; 4]> {
    let n_verts = positions.len();
    let mut tan1 = vec![[0.0f32; 3]; n_verts];
    let mut tan2 = vec![[0.0f32; 3]; n_verts];

    for tri in indices.chunks_exact(3) {
        let (i0, i1, i2) = (tri[0] as usize, tri[1] as usize, tri[2] as usize);
        if i0 >= n_verts || i1 >= n_verts || i2 >= n_verts {
            continue;
        }
        let (Some(&uv0), Some(&uv1), Some(&uv2)) = (uvs.get(i0), uvs.get(i1), uvs.get(i2)) else {
            continue;
        };
        let p0 = positions[i0];
        let p1 = positions[i1];
        let p2 = positions[i2];
        let e1 = [p1[0] - p0[0], p1[1] - p0[1], p1[2] - p0[2]];
        let e2 = [p2[0] - p0[0], p2[1] - p0[1], p2[2] - p0[2]];
        let cx = e1[1] * e2[2] - e1[2] * e2[1];
        let cy = e1[2] * e2[0] - e1[0] * e2[2];
        let cz = e1[0] * e2[1] - e1[1] * e2[0];
        let area_weight = (cx * cx + cy * cy + cz * cz).sqrt();
        if !area_weight.is_finite() || area_weight <= 1e-12 {
            continue;
        }
        let du1 = uv1[0] - uv0[0];
        let dv1 = uv1[1] - uv0[1];
        let du2 = uv2[0] - uv0[0];
        let dv2 = uv2[1] - uv0[1];
        let det = du1 * dv2 - du2 * dv1;
        if !det.is_finite() || det.abs() <= 1e-12 {
            continue;
        }
        let inv_det = det.recip();
        let t_raw = [
            (e1[0] * dv2 - e2[0] * dv1) * inv_det,
            (e1[1] * dv2 - e2[1] * dv1) * inv_det,
            (e1[2] * dv2 - e2[2] * dv1) * inv_det,
        ];
        let b_raw = [
            (e2[0] * du1 - e1[0] * du2) * inv_det,
            (e2[1] * du1 - e1[1] * du2) * inv_det,
            (e2[2] * du1 - e1[2] * du2) * inv_det,
        ];
        let t_len_sq = t_raw[0] * t_raw[0] + t_raw[1] * t_raw[1] + t_raw[2] * t_raw[2];
        let b_len_sq = b_raw[0] * b_raw[0] + b_raw[1] * b_raw[1] + b_raw[2] * b_raw[2];
        if !t_len_sq.is_finite() || !b_len_sq.is_finite() || t_len_sq <= 1e-12 {
            continue;
        }
        let t_scale = area_weight * t_len_sq.sqrt().recip();
        let t_w = [t_raw[0] * t_scale, t_raw[1] * t_scale, t_raw[2] * t_scale];
        let b_w = if b_len_sq > 1e-12 {
            let b_scale = area_weight * b_len_sq.sqrt().recip();
            [b_raw[0] * b_scale, b_raw[1] * b_scale, b_raw[2] * b_scale]
        } else {
            [0.0; 3]
        };
        for idx in [i0, i1, i2] {
            tan1[idx][0] += t_w[0];
            tan1[idx][1] += t_w[1];
            tan1[idx][2] += t_w[2];
            tan2[idx][0] += b_w[0];
            tan2[idx][1] += b_w[1];
            tan2[idx][2] += b_w[2];
        }
    }

    let mut out = Vec::with_capacity(n_verts);
    for i in 0..n_verts {
        let n_in = normals.get(i).copied().unwrap_or([0.0, 0.0, 1.0]);
        let n_len_sq = n_in[0] * n_in[0] + n_in[1] * n_in[1] + n_in[2] * n_in[2];
        let n = if n_len_sq > 1e-12 && n_len_sq.is_finite() {
            let inv = n_len_sq.sqrt().recip();
            [n_in[0] * inv, n_in[1] * inv, n_in[2] * inv]
        } else {
            [0.0, 0.0, 1.0]
        };
        let t = tan1[i];
        let ndt = n[0] * t[0] + n[1] * t[1] + n[2] * t[2];
        let ox = t[0] - n[0] * ndt;
        let oy = t[1] - n[1] * ndt;
        let oz = t[2] - n[2] * ndt;
        let o_len_sq = ox * ox + oy * oy + oz * oz;
        if o_len_sq > 1e-12 && o_len_sq.is_finite() {
            let inv = o_len_sq.sqrt().recip();
            let tx = ox * inv;
            let ty = oy * inv;
            let tz = oz * inv;
            let cx = n[1] * tz - n[2] * ty;
            let cy = n[2] * tx - n[0] * tz;
            let cz = n[0] * ty - n[1] * tx;
            let b = tan2[i];
            let handed = cx * b[0] + cy * b[1] + cz * b[2];
            let sign_w = if handed.is_finite() && handed < 0.0 {
                -1.0
            } else {
                1.0
            };
            out.push([tx, ty, tz, sign_w]);
        } else {
            out.push(orthonormal_tangent(n));
        }
    }
    out
}

fn upgrade_legacy_vertices(legacy: Vec<LegacyLiveVertex>, indices: &[u32]) -> Vec<LiveVertex> {
    let positions: Vec<[f32; 3]> = legacy.iter().map(|v| v.pos).collect();
    let normals: Vec<[f32; 3]> = legacy.iter().map(|v| v.normal).collect();
    let uvs: Vec<[f32; 2]> = legacy.iter().map(|v| v.uv).collect();
    let tangents = synthesize_mesh_tangents(&positions, &normals, &uvs, indices);
    legacy
        .into_iter()
        .zip(tangents)
        .map(|(v, tangent)| LiveVertex {
            pos: v.pos,
            normal: v.normal,
            uv: v.uv,
            tangent,
        })
        .collect()
}

fn upgrade_legacy_skinned_vertices(
    legacy: Vec<LegacyLiveSkinnedVertex>,
    indices: &[u32],
) -> Vec<LiveSkinnedVertex> {
    let positions: Vec<[f32; 3]> = legacy.iter().map(|v| v.pos).collect();
    let normals: Vec<[f32; 3]> = legacy.iter().map(|v| v.normal).collect();
    let uvs: Vec<[f32; 2]> = legacy.iter().map(|v| v.uv).collect();
    let tangents = synthesize_mesh_tangents(&positions, &normals, &uvs, indices);
    legacy
        .into_iter()
        .zip(tangents)
        .map(|(v, tangent)| LiveSkinnedVertex {
            pos: v.pos,
            normal: v.normal,
            uv: v.uv,
            tangent,
            joints: v.joints,
            weights: v.weights,
        })
        .collect()
}

#[derive(Debug, Clone)]
pub struct SavedMesh {
    pub key: u64,
    pub vertices: Vec<LiveVertex>,
    pub indices: Vec<u32>,
}

#[derive(Debug, Clone)]
pub struct SavedSkinnedMesh {
    pub key: u64,
    pub vertices: Vec<LiveSkinnedVertex>,
    pub indices: Vec<u32>,
}

#[derive(Debug, Clone)]
pub struct SavedTexture {
    pub key: u64,
    pub width: u32,
    pub height: u32,
    pub format: LiveTextureFormat,
    pub bytes: Vec<u8>,
}

/// Self-contained GPU scene capture (v1 core payload): all cached meshes, skinned meshes,
/// real VT/non-VT textures, and one complete `LiveFramePacket` from live `TheIsland_WP`.
pub struct SceneSnapshot {
    pub width: u32,
    pub height: u32,
    pub meshes: Vec<SavedMesh>,
    pub skinned_meshes: Vec<SavedSkinnedMesh>,
    pub textures: Vec<SavedTexture>,
    pub packet: LiveFramePacket,
}

/// Rich v2 PBR material descriptor carrying multi-channel maps (normal/ORM/emissive) + tints.
#[derive(Debug, Clone, PartialEq)]
pub struct SavedPbrMaterial {
    pub material_key: u64,
    pub name: String,
    pub albedo_tex_key: u64,
    pub normal_tex_key: u64,
    /// Packed Occlusion (R) / Roughness (G) / Metallic (B) map texture key (`0` if absent).
    pub orm_tex_key: u64,
    pub emissive_tex_key: u64,
    pub base_tint: [f32; 4],
    pub emissive_tint: [f32; 4],
    /// `[roughness_factor, metallic_factor, specular, ao_strength]`.
    pub pbr_scalars: [f32; 4],
    pub alpha_cutoff: f32,
    /// Bitflags: bit0=two_sided, bit1=alpha_masked, bit2=foliage_sss, bit3=water, bit4=emissive.
    pub flags: u32,
}

/// Decoded Nanite cluster mesh captured for `<1 s` offline Vulkan replay.
#[derive(Debug, Clone)]
pub struct SavedNaniteMesh {
    pub key: u64,
    pub cluster_count: u32,
    pub lod_error_px: f32,
    pub vertices: Vec<LiveVertex>,
    pub indices: Vec<u32>,
    pub material_keys: Vec<u64>,
}

/// Per-tile `ALandscape` multi-layer weightmap splat mask + referenced terrain layer textures.
#[derive(Debug, Clone, PartialEq)]
pub struct SavedLandscapeWeightmap {
    pub tile_mesh_key: u64,
    pub width: u32,
    pub height: u32,
    pub layer_count: u32,
    pub layer_names: Vec<String>,
    pub layer_albedo_keys: Vec<u64>,
    pub layer_normal_keys: Vec<u64>,
    /// Packed splat weights (4 channels per texel as RGBA8, or `layer_count * width * height`).
    pub splat_weights: Vec<u8>,
}

/// Ground/beach/foliage clutter instance batch (pebbles, driftwood, grass tufts, shrubs).
#[derive(Debug, Clone)]
pub struct SavedClutterBatch {
    pub mesh_key: u64,
    pub material_key: u64,
    pub texture_key: u64,
    pub instances: Vec<LiveInstance>,
    pub alpha_masked: bool,
    pub two_sided: bool,
    pub cast_shadow: bool,
}

/// Captured native UE5 Slate HUD overlay buffer for offline Pass 6 composite verification.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SavedSlateOverlay {
    pub width: u32,
    pub height: u32,
    /// Matches `fs_post_composite` blend modes: 0=straight, 1=premul, 2=adaptive, 3=transmittance.
    pub blend_mode: u32,
    pub rgba8: Vec<u8>,
}

/// Per-material GPU texture & `UniversalMaterialGpu` storage-buffer binding descriptor captured
/// for byte-exact `ARKVKSP2` offline replay.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SavedMaterialBinding {
    pub key: u64,
    pub binding: LiveMaterialBinding,
}

/// Multi-pillar v2 snapshot (`ARKVKSP2`) extending `SceneSnapshot` with PBR materials,
/// decoded Nanite meshes, Landscape weightmap splats, clutter instances, Slate HUD overlays,
/// live `UniversalMaterialGpu` table, per-material texture bindings, and active `LiveFrameParams`.
/// Backward-compatible: `load_from_file` reads both `ARKVKSP1` (empty v2 sections) and `ARKVKSP2`.
pub struct SceneSnapshotV2 {
    pub version: u32,
    pub base: SceneSnapshot,
    pub materials: Vec<SavedPbrMaterial>,
    pub nanite_meshes: Vec<SavedNaniteMesh>,
    pub landscape_weightmaps: Vec<SavedLandscapeWeightmap>,
    pub clutter_batches: Vec<SavedClutterBatch>,
    pub slate_overlay: Option<SavedSlateOverlay>,
    pub universal_materials: Vec<UniversalMaterialGpu>,
    pub material_table_hash: u64,
    pub material_bindings: Vec<SavedMaterialBinding>,
    pub frame_params: Option<LiveFrameParams>,
}

/// Decodes one 144-byte little-endian `UniversalMaterialGpu` descriptor preserving exact bit patterns.
#[must_use]
pub fn universal_material_from_le_bytes(
    bytes: &[u8; UniversalMaterialGpu::SIZE_BYTES],
) -> UniversalMaterialGpu {
    let word = |idx: usize| -> u32 {
        let off = idx * 4;
        u32::from_le_bytes([bytes[off], bytes[off + 1], bytes[off + 2], bytes[off + 3]])
    };
    let fword = |idx: usize| -> f32 { f32::from_bits(word(idx)) };
    UniversalMaterialGpu {
        tex_primary: [word(0), word(1), word(2), word(3)],
        tex_secondary: [word(4), word(5), word(6), word(7)],
        flags_and_swizzle: [word(8), word(9), word(10), word(11)],
        base_color_alpha_clip: [fword(12), fword(13), fword(14), fword(15)],
        pbr_scalars: [fword(16), fword(17), fword(18), fword(19)],
        emissive_color_intensity: [fword(20), fword(21), fword(22), fword(23)],
        subsurface_color_strength: [fword(24), fword(25), fword(26), fword(27)],
        detail_triplanar_wind: [fword(28), fword(29), fword(30), fword(31)],
        coat_wetness_uv: [fword(32), fword(33), fword(34), fword(35)],
    }
}

/// Encodes one 144-byte little-endian `UniversalMaterialGpu` preserving exact raw bit patterns.
#[must_use]
pub fn universal_material_to_exact_le_bytes(
    m: &UniversalMaterialGpu,
) -> [u8; UniversalMaterialGpu::SIZE_BYTES] {
    let mut out = [0u8; UniversalMaterialGpu::SIZE_BYTES];
    let mut put = |idx: usize, bits: u32| {
        let off = idx * 4;
        out[off..off + 4].copy_from_slice(&bits.to_le_bytes());
    };
    for i in 0..4 {
        put(i, m.tex_primary[i]);
        put(4 + i, m.tex_secondary[i]);
        put(8 + i, m.flags_and_swizzle[i]);
        put(12 + i, m.base_color_alpha_clip[i].to_bits());
        put(16 + i, m.pbr_scalars[i].to_bits());
        put(20 + i, m.emissive_color_intensity[i].to_bits());
        put(24 + i, m.subsurface_color_strength[i].to_bits());
        put(28 + i, m.detail_triplanar_wind[i].to_bits());
        put(32 + i, m.coat_wetness_uv[i].to_bits());
    }
    out
}

fn format_to_u8(f: LiveTextureFormat) -> u8 {
    match f {
        LiveTextureFormat::Bgra8Srgb => 0,
        LiveTextureFormat::Rgba8Srgb => 1,
        LiveTextureFormat::Bc1Srgb => 2,
        LiveTextureFormat::Bc2Srgb => 3,
        LiveTextureFormat::Bc3Srgb => 4,
        LiveTextureFormat::Bc7Srgb => 5,
        LiveTextureFormat::R8Unorm => 6,
        LiveTextureFormat::Rgba8Unorm => 7,
        LiveTextureFormat::Bc1Unorm => 8,
        LiveTextureFormat::Bc3Unorm => 9,
        LiveTextureFormat::Bc4Unorm => 10,
        LiveTextureFormat::Bc5Unorm => 11,
        LiveTextureFormat::Bc7Unorm => 12,
    }
}

fn u8_to_format(v: u8) -> Result<LiveTextureFormat, String> {
    match v {
        0 => Ok(LiveTextureFormat::Bgra8Srgb),
        1 => Ok(LiveTextureFormat::Rgba8Srgb),
        2 => Ok(LiveTextureFormat::Bc1Srgb),
        3 => Ok(LiveTextureFormat::Bc2Srgb),
        4 => Ok(LiveTextureFormat::Bc3Srgb),
        5 => Ok(LiveTextureFormat::Bc7Srgb),
        6 => Ok(LiveTextureFormat::R8Unorm),
        7 => Ok(LiveTextureFormat::Rgba8Unorm),
        8 => Ok(LiveTextureFormat::Bc1Unorm),
        9 => Ok(LiveTextureFormat::Bc3Unorm),
        10 => Ok(LiveTextureFormat::Bc4Unorm),
        11 => Ok(LiveTextureFormat::Bc5Unorm),
        12 => Ok(LiveTextureFormat::Bc7Unorm),
        other => Err(format!("unknown snapshot texture format tag {other}")),
    }
}

fn write_u32(w: &mut impl Write, v: u32) -> std::io::Result<()> {
    w.write_all(&v.to_le_bytes())
}

fn write_u64(w: &mut impl Write, v: u64) -> std::io::Result<()> {
    w.write_all(&v.to_le_bytes())
}

fn write_f32(w: &mut impl Write, v: f32) -> std::io::Result<()> {
    w.write_all(&v.to_bits().to_le_bytes())
}

fn write_f32x3(w: &mut impl Write, v: [f32; 3]) -> std::io::Result<()> {
    write_f32(w, v[0])?;
    write_f32(w, v[1])?;
    write_f32(w, v[2])
}

fn write_string(w: &mut impl Write, s: &str) -> std::io::Result<()> {
    let bytes = s.as_bytes();
    write_u32(w, bytes.len() as u32)?;
    w.write_all(bytes)
}

fn write_bytes(w: &mut impl Write, b: &[u8]) -> std::io::Result<()> {
    write_u32(w, b.len() as u32)?;
    w.write_all(b)
}

fn write_pod_vec<T: Pod>(w: &mut impl Write, v: &[T]) -> std::io::Result<()> {
    write_u32(w, v.len() as u32)?;
    w.write_all(cast_slice(v))
}

fn read_u32(r: &mut impl Read) -> std::io::Result<u32> {
    let mut b = [0u8; 4];
    r.read_exact(&mut b)?;
    Ok(u32::from_le_bytes(b))
}

fn read_u64(r: &mut impl Read) -> std::io::Result<u64> {
    let mut b = [0u8; 8];
    r.read_exact(&mut b)?;
    Ok(u64::from_le_bytes(b))
}

fn read_f32(r: &mut impl Read) -> std::io::Result<f32> {
    let mut b = [0u8; 4];
    r.read_exact(&mut b)?;
    Ok(f32::from_bits(u32::from_le_bytes(b)))
}

fn read_f32x3(r: &mut impl Read) -> std::io::Result<[f32; 3]> {
    Ok([read_f32(r)?, read_f32(r)?, read_f32(r)?])
}

fn read_u8(r: &mut impl Read) -> std::io::Result<u8> {
    let mut b = [0u8; 1];
    r.read_exact(&mut b)?;
    Ok(b[0])
}

fn read_bytes(r: &mut impl Read) -> std::io::Result<Vec<u8>> {
    let len = read_u32(r)? as usize;
    let mut out = vec![0u8; len];
    r.read_exact(&mut out)?;
    Ok(out)
}

fn read_string(r: &mut impl Read) -> std::io::Result<String> {
    let bytes = read_bytes(r)?;
    String::from_utf8(bytes).map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))
}

fn read_pod_vec<T: Pod + Zeroable>(r: &mut impl Read) -> std::io::Result<Vec<T>> {
    let len = read_u32(r)? as usize;
    let mut out = vec![T::zeroed(); len];
    let byte_len = len * std::mem::size_of::<T>();
    let bytes = unsafe { std::slice::from_raw_parts_mut(out.as_mut_ptr() as *mut u8, byte_len) };
    r.read_exact(bytes)?;
    Ok(out)
}

fn write_base_payload(snap: &SceneSnapshot, w: &mut impl Write) -> std::io::Result<()> {
    write_u32(w, snap.width)?;
    write_u32(w, snap.height)?;

    write_u32(w, snap.meshes.len() as u32)?;
    for m in &snap.meshes {
        write_u64(w, m.key)?;
        let legacy: Vec<LegacyLiveVertex> = m
            .vertices
            .iter()
            .map(|v| LegacyLiveVertex {
                pos: v.pos,
                normal: v.normal,
                uv: v.uv,
            })
            .collect();
        write_pod_vec(w, &legacy)?;
        write_pod_vec(w, &m.indices)?;
    }

    write_u32(w, snap.skinned_meshes.len() as u32)?;
    for m in &snap.skinned_meshes {
        write_u64(w, m.key)?;
        let legacy: Vec<LegacyLiveSkinnedVertex> = m
            .vertices
            .iter()
            .map(|v| LegacyLiveSkinnedVertex {
                pos: v.pos,
                normal: v.normal,
                uv: v.uv,
                joints: v.joints,
                weights: v.weights,
            })
            .collect();
        write_pod_vec(w, &legacy)?;
        write_pod_vec(w, &m.indices)?;
    }

    write_u32(w, snap.textures.len() as u32)?;
    for t in &snap.textures {
        write_u64(w, t.key)?;
        write_u32(w, t.width)?;
        write_u32(w, t.height)?;
        w.write_all(&[format_to_u8(t.format)])?;
        write_bytes(w, &t.bytes)?;
    }

    let p = &snap.packet;
    w.write_all(cast_slice(&p.view_projection))?;
    w.write_all(cast_slice(&p.inv_view_projection))?;
    write_f32(w, p.camera_world_z)?;
    write_f32(w, p.water_level_rel_z)?;
    w.write_all(&[u8::from(p.water_enabled)])?;
    write_f32(w, p.time_seconds)?;
    w.write_all(cast_slice(&p.sun_direction))?;
    w.write_all(cast_slice(&p.sun_color))?;
    write_f32(w, p.sun_intensity)?;

    write_pod_vec(w, &p.instances)?;
    write_pod_vec(w, &p.skinned_instances)?;
    write_pod_vec(w, &p.bone_matrices)?;
    write_pod_vec(w, &p.lights)?;

    write_u32(w, p.draws.len() as u32)?;
    for d in &p.draws {
        write_u64(w, d.mesh_key)?;
        write_u64(w, d.texture_key)?;
        write_u32(w, d.indices.start)?;
        write_u32(w, d.indices.end)?;
        write_u32(w, d.instances.start)?;
        write_u32(w, d.instances.end)?;
        let flags = u8::from(d.alpha_masked)
            | (u8::from(d.two_sided) << 1)
            | (u8::from(d.cast_shadow) << 2)
            | (u8::from(d.shadow_only) << 3)
            | (u8::from(d.near_shadow) << 4);
        w.write_all(&[flags])?;
    }

    write_u32(w, p.skinned_draws.len() as u32)?;
    for d in &p.skinned_draws {
        write_u64(w, d.mesh_key)?;
        write_u64(w, d.texture_key)?;
        write_u32(w, d.indices.start)?;
        write_u32(w, d.indices.end)?;
        write_u32(w, d.instances.start)?;
        write_u32(w, d.instances.end)?;
        let flags = u8::from(d.alpha_masked)
            | (u8::from(d.two_sided) << 1)
            | (u8::from(d.cast_shadow) << 2)
            | (u8::from(d.shadow_only) << 3);
        w.write_all(&[flags])?;
    }

    write_u32(w, p.landscape_draws.len() as u32)?;
    for d in &p.landscape_draws {
        write_u64(w, d.mesh_key)?;
        write_u32(w, d.instances.start)?;
        write_u32(w, d.instances.end)?;
    }
    Ok(())
}

fn read_base_payload(r: &mut impl Read, path: &Path) -> Result<SceneSnapshot, String> {
    let io = |e: std::io::Error| format!("read {}: {e}", path.display());

    let width = read_u32(r).map_err(io)?;
    let height = read_u32(r).map_err(io)?;

    let mesh_count = read_u32(r).map_err(io)? as usize;
    let mut meshes = Vec::with_capacity(mesh_count);
    for _ in 0..mesh_count {
        let key = read_u64(r).map_err(io)?;
        let legacy_vertices = read_pod_vec::<LegacyLiveVertex>(r).map_err(io)?;
        let indices = read_pod_vec::<u32>(r).map_err(io)?;
        let vertices = upgrade_legacy_vertices(legacy_vertices, &indices);
        meshes.push(SavedMesh {
            key,
            vertices,
            indices,
        });
    }

    let skel_count = read_u32(r).map_err(io)? as usize;
    let mut skinned_meshes = Vec::with_capacity(skel_count);
    for _ in 0..skel_count {
        let key = read_u64(r).map_err(io)?;
        let legacy_vertices = read_pod_vec::<LegacyLiveSkinnedVertex>(r).map_err(io)?;
        let indices = read_pod_vec::<u32>(r).map_err(io)?;
        let vertices = upgrade_legacy_skinned_vertices(legacy_vertices, &indices);
        skinned_meshes.push(SavedSkinnedMesh {
            key,
            vertices,
            indices,
        });
    }

    let tex_count = read_u32(r).map_err(io)? as usize;
    let mut textures = Vec::with_capacity(tex_count);
    for _ in 0..tex_count {
        let key = read_u64(r).map_err(io)?;
        let tw = read_u32(r).map_err(io)?;
        let th = read_u32(r).map_err(io)?;
        let format = u8_to_format(read_u8(r).map_err(io)?)?;
        let bytes = read_bytes(r).map_err(io)?;
        textures.push(SavedTexture {
            key,
            width: tw,
            height: th,
            format,
            bytes,
        });
    }

    let mut vp = [[0.0f32; 4]; 4];
    let mut ivp = [[0.0f32; 4]; 4];
    r.read_exact(bytemuck::cast_slice_mut(&mut vp)).map_err(io)?;
    r.read_exact(bytemuck::cast_slice_mut(&mut ivp))
        .map_err(io)?;
    let camera_world_z = read_f32(r).map_err(io)?;
    let water_level_rel_z = read_f32(r).map_err(io)?;
    let water_enabled = read_u8(r).map_err(io)? != 0;
    let time_seconds = read_f32(r).map_err(io)?;
    let mut sun_direction = [0.0f32; 3];
    let mut sun_color = [0.0f32; 3];
    r.read_exact(bytemuck::cast_slice_mut(&mut sun_direction))
        .map_err(io)?;
    r.read_exact(bytemuck::cast_slice_mut(&mut sun_color))
        .map_err(io)?;
    let sun_intensity = read_f32(r).map_err(io)?;

    let instances = read_pod_vec::<LiveInstance>(r).map_err(io)?;
    let skinned_instances = read_pod_vec::<LiveSkinnedInstance>(r).map_err(io)?;
    let bone_matrices = read_pod_vec::<LiveBoneMatrix>(r).map_err(io)?;
    let lights = read_pod_vec::<LiveLight>(r).map_err(io)?;

    let draw_count = read_u32(r).map_err(io)? as usize;
    let mut draws = Vec::with_capacity(draw_count);
    for _ in 0..draw_count {
        let mesh_key = read_u64(r).map_err(io)?;
        let texture_key = read_u64(r).map_err(io)?;
        let is = read_u32(r).map_err(io)?;
        let ie = read_u32(r).map_err(io)?;
        let ins = read_u32(r).map_err(io)?;
        let ine = read_u32(r).map_err(io)?;
        let flags = read_u8(r).map_err(io)?;
        draws.push(LiveMeshDraw {
            mesh_key,
            texture_key,
            indices: is..ie,
            instances: ins..ine,
            alpha_masked: (flags & 1) != 0,
            two_sided: (flags & 2) != 0,
            cast_shadow: (flags & 4) != 0,
            near_shadow: (flags & 16) != 0,
            shadow_only: (flags & 8) != 0,
        });
    }

    let sdraw_count = read_u32(r).map_err(io)? as usize;
    let mut skinned_draws = Vec::with_capacity(sdraw_count);
    for _ in 0..sdraw_count {
        let mesh_key = read_u64(r).map_err(io)?;
        let texture_key = read_u64(r).map_err(io)?;
        let is = read_u32(r).map_err(io)?;
        let ie = read_u32(r).map_err(io)?;
        let ins = read_u32(r).map_err(io)?;
        let ine = read_u32(r).map_err(io)?;
        let flags = read_u8(r).map_err(io)?;
        skinned_draws.push(LiveSkinnedDraw {
            mesh_key,
            texture_key,
            indices: is..ie,
            instances: ins..ine,
            alpha_masked: (flags & 1) != 0,
            two_sided: (flags & 2) != 0,
            cast_shadow: (flags & 4) != 0,
            shadow_only: (flags & 8) != 0,
        });
    }

    let ldraw_count = read_u32(r).map_err(io)? as usize;
    let mut landscape_draws = Vec::with_capacity(ldraw_count);
    for _ in 0..ldraw_count {
        let mesh_key = read_u64(r).map_err(io)?;
        let ins = read_u32(r).map_err(io)?;
        let ine = read_u32(r).map_err(io)?;
        landscape_draws.push(LiveLandscapeDraw {
            mesh_key,
            instances: ins..ine,
        });
    }

    Ok(SceneSnapshot {
        width,
        height,
        meshes,
        skinned_meshes,
        textures,
        packet: LiveFramePacket {
            view_projection: vp,
            inv_view_projection: ivp,
            camera_world_z,
            water_level_rel_z,
            water_enabled,
            time_seconds,
            sun_direction,
            sun_color,
            sun_intensity,
            instances,
            skinned_instances,
            bone_matrices,
            lights,
            draws,
            skinned_draws,
            landscape_draws,
        },
    })
}

impl SceneSnapshot {
    pub fn save_to_file(&self, path: &Path) -> Result<(), String> {
        if let Some(parent) = path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let file = File::create(path).map_err(|e| format!("create {}: {e}", path.display()))?;
        let mut w = BufWriter::with_capacity(1 << 20, file);
        let io = |e: std::io::Error| format!("write {}: {e}", path.display());

        w.write_all(MAGIC_V1).map_err(io)?;
        write_base_payload(self, &mut w).map_err(io)?;
        w.flush().map_err(io)?;
        Ok(())
    }

    /// Reads both `ARKVKSP1` and `ARKVKSP2` files (returning the base v1 `SceneSnapshot`).
    pub fn load_from_file(path: &Path) -> Result<Self, String> {
        let file = File::open(path).map_err(|e| format!("open {}: {e}", path.display()))?;
        let mut r = BufReader::with_capacity(1 << 20, file);
        let io = |e: std::io::Error| format!("read {}: {e}", path.display());

        let mut magic = [0u8; 8];
        r.read_exact(&mut magic).map_err(io)?;
        if &magic != MAGIC_V1 && &magic != MAGIC_V2 {
            return Err(format!("bad snapshot magic in {}", path.display()));
        }
        read_base_payload(&mut r, path)
    }
}

impl SceneSnapshotV2 {
    pub fn from_v1(base: SceneSnapshot) -> Self {
        Self {
            version: 2,
            base,
            materials: Vec::new(),
            nanite_meshes: Vec::new(),
            landscape_weightmaps: Vec::new(),
            clutter_batches: Vec::new(),
            slate_overlay: None,
            universal_materials: Vec::new(),
            material_table_hash: 0,
            material_bindings: Vec::new(),
            frame_params: None,
        }
    }

    pub fn save_to_file(&self, path: &Path) -> Result<(), String> {
        if let Some(parent) = path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let file = File::create(path).map_err(|e| format!("create {}: {e}", path.display()))?;
        let mut w = BufWriter::with_capacity(1 << 20, file);
        let io = |e: std::io::Error| format!("write {}: {e}", path.display());

        w.write_all(MAGIC_V2).map_err(io)?;
        write_base_payload(&self.base, &mut w).map_err(io)?;

        // Section 1: Rich PBR material descriptors
        write_u32(&mut w, self.materials.len() as u32).map_err(io)?;
        for m in &self.materials {
            write_u64(&mut w, m.material_key).map_err(io)?;
            write_string(&mut w, &m.name).map_err(io)?;
            write_u64(&mut w, m.albedo_tex_key).map_err(io)?;
            write_u64(&mut w, m.normal_tex_key).map_err(io)?;
            write_u64(&mut w, m.orm_tex_key).map_err(io)?;
            write_u64(&mut w, m.emissive_tex_key).map_err(io)?;
            w.write_all(cast_slice(&m.base_tint)).map_err(io)?;
            w.write_all(cast_slice(&m.emissive_tint)).map_err(io)?;
            w.write_all(cast_slice(&m.pbr_scalars)).map_err(io)?;
            write_f32(&mut w, m.alpha_cutoff).map_err(io)?;
            write_u32(&mut w, m.flags).map_err(io)?;
        }

        // Section 2: Decoded Nanite cluster meshes
        write_u32(&mut w, self.nanite_meshes.len() as u32).map_err(io)?;
        for nm in &self.nanite_meshes {
            write_u64(&mut w, nm.key).map_err(io)?;
            write_u32(&mut w, nm.cluster_count).map_err(io)?;
            write_f32(&mut w, nm.lod_error_px).map_err(io)?;
            let legacy: Vec<LegacyLiveVertex> = nm
                .vertices
                .iter()
                .map(|v| LegacyLiveVertex {
                    pos: v.pos,
                    normal: v.normal,
                    uv: v.uv,
                })
                .collect();
            write_pod_vec(&mut w, &legacy).map_err(io)?;
            write_pod_vec(&mut w, &nm.indices).map_err(io)?;
            write_pod_vec(&mut w, &nm.material_keys).map_err(io)?;
        }

        // Section 3: Landscape multi-layer weightmap splat masks
        write_u32(&mut w, self.landscape_weightmaps.len() as u32).map_err(io)?;
        for lw in &self.landscape_weightmaps {
            write_u64(&mut w, lw.tile_mesh_key).map_err(io)?;
            write_u32(&mut w, lw.width).map_err(io)?;
            write_u32(&mut w, lw.height).map_err(io)?;
            write_u32(&mut w, lw.layer_count).map_err(io)?;
            write_u32(&mut w, lw.layer_names.len() as u32).map_err(io)?;
            for name in &lw.layer_names {
                write_string(&mut w, name).map_err(io)?;
            }
            write_pod_vec(&mut w, &lw.layer_albedo_keys).map_err(io)?;
            write_pod_vec(&mut w, &lw.layer_normal_keys).map_err(io)?;
            write_bytes(&mut w, &lw.splat_weights).map_err(io)?;
        }

        // Section 4: Clutter instance batches
        write_u32(&mut w, self.clutter_batches.len() as u32).map_err(io)?;
        for cb in &self.clutter_batches {
            write_u64(&mut w, cb.mesh_key).map_err(io)?;
            write_u64(&mut w, cb.material_key).map_err(io)?;
            write_u64(&mut w, cb.texture_key).map_err(io)?;
            write_pod_vec(&mut w, &cb.instances).map_err(io)?;
            let flags = u8::from(cb.alpha_masked)
                | (u8::from(cb.two_sided) << 1)
                | (u8::from(cb.cast_shadow) << 2);
            w.write_all(&[flags]).map_err(io)?;
        }

        // Section 5: Optional Slate HUD overlay buffer
        match &self.slate_overlay {
            Some(slate) => {
                w.write_all(&[1u8]).map_err(io)?;
                write_u32(&mut w, slate.width).map_err(io)?;
                write_u32(&mut w, slate.height).map_err(io)?;
                write_u32(&mut w, slate.blend_mode).map_err(io)?;
                write_bytes(&mut w, &slate.rgba8).map_err(io)?;
            }
            None => {
                w.write_all(&[0u8]).map_err(io)?;
            }
        }

        // Trailing v2 live PBR/environment sections (EOF-safe for earlier 5-section v2 files):
        w.write_all(&[V2_LIVE_EXT_TAG]).map_err(io)?;

        // Section 6: UniversalMaterialGpu storage-buffer table
        write_u64(&mut w, self.material_table_hash).map_err(io)?;
        write_u32(&mut w, self.universal_materials.len() as u32).map_err(io)?;
        for um in &self.universal_materials {
            w.write_all(&universal_material_to_exact_le_bytes(um))
                .map_err(io)?;
        }

        // Section 7: Per-material texture & slot bindings
        write_u32(&mut w, self.material_bindings.len() as u32).map_err(io)?;
        for mb in &self.material_bindings {
            write_u64(&mut w, mb.key).map_err(io)?;
            write_u32(&mut w, mb.binding.material_slot).map_err(io)?;
            write_u32(&mut w, mb.binding.feature_flags).map_err(io)?;
            write_u64(&mut w, mb.binding.albedo_tex_key).map_err(io)?;
            write_u64(&mut w, mb.binding.normal_tex_key).map_err(io)?;
            write_u64(&mut w, mb.binding.orm_tex_key).map_err(io)?;
            write_u64(&mut w, mb.binding.emissive_tex_key).map_err(io)?;
        }

        // Section 8: Active UE5 LiveFrameParams
        match &self.frame_params {
            Some(fp) => {
                w.write_all(&[1u8]).map_err(io)?;
                write_f32(&mut w, fp.sun_intensity).map_err(io)?;
                write_f32x3(&mut w, fp.sun_color_rgb).map_err(io)?;
                write_f32(&mut w, fp.sky_intensity).map_err(io)?;
                write_f32x3(&mut w, fp.sky_zenith_rgb).map_err(io)?;
                write_f32x3(&mut w, fp.sky_horizon_rgb).map_err(io)?;
                write_f32x3(&mut w, fp.lower_hemisphere_rgb).map_err(io)?;
                write_f32(&mut w, fp.fog_density).map_err(io)?;
                write_f32(&mut w, fp.fog_height_falloff).map_err(io)?;
                write_f32x3(&mut w, fp.fog_inscattering_rgb).map_err(io)?;
                write_f32(&mut w, fp.fog_start_distance).map_err(io)?;
                write_f32(&mut w, fp.cloud_bottom_km).map_err(io)?;
                write_f32(&mut w, fp.cloud_height_km).map_err(io)?;
                write_f32(&mut w, fp.exposure_ev100).map_err(io)?;
                write_f32(&mut w, fp.bloom_intensity).map_err(io)?;
                write_f32(&mut w, fp.ao_intensity).map_err(io)?;
            }
            None => {
                w.write_all(&[0u8]).map_err(io)?;
            }
        }

        // Section 9: Exact per-vertex [f32; 4] tangents (EOF-safe for earlier 5-/8-section v2 files)
        w.write_all(&[V2_TANGENT_EXT_TAG]).map_err(io)?;
        write_u32(&mut w, self.base.meshes.len() as u32).map_err(io)?;
        for m in &self.base.meshes {
            let tans: Vec<[f32; 4]> = m.vertices.iter().map(|v| v.tangent).collect();
            write_pod_vec(&mut w, &tans).map_err(io)?;
        }
        write_u32(&mut w, self.base.skinned_meshes.len() as u32).map_err(io)?;
        for m in &self.base.skinned_meshes {
            let tans: Vec<[f32; 4]> = m.vertices.iter().map(|v| v.tangent).collect();
            write_pod_vec(&mut w, &tans).map_err(io)?;
        }
        write_u32(&mut w, self.nanite_meshes.len() as u32).map_err(io)?;
        for nm in &self.nanite_meshes {
            let tans: Vec<[f32; 4]> = nm.vertices.iter().map(|v| v.tangent).collect();
            write_pod_vec(&mut w, &tans).map_err(io)?;
        }

        w.flush().map_err(io)?;
        Ok(())
    }

    /// Reads both `ARKVKSP1` (returning `version = 1` and empty v2 sections) and `ARKVKSP2`.
    pub fn load_from_file(path: &Path) -> Result<Self, String> {
        let file = File::open(path).map_err(|e| format!("open {}: {e}", path.display()))?;
        let mut r = BufReader::with_capacity(1 << 20, file);
        let io = |e: std::io::Error| format!("read {}: {e}", path.display());

        let mut magic = [0u8; 8];
        r.read_exact(&mut magic).map_err(io)?;
        let version = if &magic == MAGIC_V1 {
            1
        } else if &magic == MAGIC_V2 {
            2
        } else {
            return Err(format!("bad snapshot magic in {}", path.display()));
        };

        let mut base = read_base_payload(&mut r, path)?;
        if version == 1 {
            return Ok(Self {
                version: 1,
                base,
                materials: Vec::new(),
                nanite_meshes: Vec::new(),
                landscape_weightmaps: Vec::new(),
                clutter_batches: Vec::new(),
                slate_overlay: None,
                universal_materials: Vec::new(),
                material_table_hash: 0,
                material_bindings: Vec::new(),
                frame_params: None,
            });
        }

        // Section 1: PBR materials
        let mat_count = read_u32(&mut r).map_err(io)? as usize;
        let mut materials = Vec::with_capacity(mat_count);
        for _ in 0..mat_count {
            let material_key = read_u64(&mut r).map_err(io)?;
            let name = read_string(&mut r).map_err(io)?;
            let albedo_tex_key = read_u64(&mut r).map_err(io)?;
            let normal_tex_key = read_u64(&mut r).map_err(io)?;
            let orm_tex_key = read_u64(&mut r).map_err(io)?;
            let emissive_tex_key = read_u64(&mut r).map_err(io)?;
            let mut base_tint = [0.0f32; 4];
            let mut emissive_tint = [0.0f32; 4];
            let mut pbr_scalars = [0.0f32; 4];
            r.read_exact(bytemuck::cast_slice_mut(&mut base_tint))
                .map_err(io)?;
            r.read_exact(bytemuck::cast_slice_mut(&mut emissive_tint))
                .map_err(io)?;
            r.read_exact(bytemuck::cast_slice_mut(&mut pbr_scalars))
                .map_err(io)?;
            let alpha_cutoff = read_f32(&mut r).map_err(io)?;
            let flags = read_u32(&mut r).map_err(io)?;
            materials.push(SavedPbrMaterial {
                material_key,
                name,
                albedo_tex_key,
                normal_tex_key,
                orm_tex_key,
                emissive_tex_key,
                base_tint,
                emissive_tint,
                pbr_scalars,
                alpha_cutoff,
                flags,
            });
        }

        // Section 2: Decoded Nanite meshes
        let nanite_count = read_u32(&mut r).map_err(io)? as usize;
        let mut nanite_meshes = Vec::with_capacity(nanite_count);
        for _ in 0..nanite_count {
            let key = read_u64(&mut r).map_err(io)?;
            let cluster_count = read_u32(&mut r).map_err(io)?;
            let lod_error_px = read_f32(&mut r).map_err(io)?;
            let legacy_vertices = read_pod_vec::<LegacyLiveVertex>(&mut r).map_err(io)?;
            let indices = read_pod_vec::<u32>(&mut r).map_err(io)?;
            let material_keys = read_pod_vec::<u64>(&mut r).map_err(io)?;
            let vertices = upgrade_legacy_vertices(legacy_vertices, &indices);
            nanite_meshes.push(SavedNaniteMesh {
                key,
                cluster_count,
                lod_error_px,
                vertices,
                indices,
                material_keys,
            });
        }

        // Section 3: Landscape weightmaps
        let lw_count = read_u32(&mut r).map_err(io)? as usize;
        let mut landscape_weightmaps = Vec::with_capacity(lw_count);
        for _ in 0..lw_count {
            let tile_mesh_key = read_u64(&mut r).map_err(io)?;
            let width = read_u32(&mut r).map_err(io)?;
            let height = read_u32(&mut r).map_err(io)?;
            let layer_count = read_u32(&mut r).map_err(io)?;
            let name_count = read_u32(&mut r).map_err(io)? as usize;
            let mut layer_names = Vec::with_capacity(name_count);
            for _ in 0..name_count {
                layer_names.push(read_string(&mut r).map_err(io)?);
            }
            let layer_albedo_keys = read_pod_vec::<u64>(&mut r).map_err(io)?;
            let layer_normal_keys = read_pod_vec::<u64>(&mut r).map_err(io)?;
            let splat_weights = read_bytes(&mut r).map_err(io)?;
            landscape_weightmaps.push(SavedLandscapeWeightmap {
                tile_mesh_key,
                width,
                height,
                layer_count,
                layer_names,
                layer_albedo_keys,
                layer_normal_keys,
                splat_weights,
            });
        }

        // Section 4: Clutter batches
        let cb_count = read_u32(&mut r).map_err(io)? as usize;
        let mut clutter_batches = Vec::with_capacity(cb_count);
        for _ in 0..cb_count {
            let mesh_key = read_u64(&mut r).map_err(io)?;
            let material_key = read_u64(&mut r).map_err(io)?;
            let texture_key = read_u64(&mut r).map_err(io)?;
            let instances = read_pod_vec::<LiveInstance>(&mut r).map_err(io)?;
            let flags = read_u8(&mut r).map_err(io)?;
            clutter_batches.push(SavedClutterBatch {
                mesh_key,
                material_key,
                texture_key,
                instances,
                alpha_masked: (flags & 1) != 0,
                two_sided: (flags & 2) != 0,
                cast_shadow: (flags & 4) != 0,
            });
        }

        // Section 5: Optional Slate HUD overlay
        let has_slate = read_u8(&mut r).map_err(io)? != 0;
        let slate_overlay = if has_slate {
            let width = read_u32(&mut r).map_err(io)?;
            let height = read_u32(&mut r).map_err(io)?;
            let blend_mode = read_u32(&mut r).map_err(io)?;
            let rgba8 = read_bytes(&mut r).map_err(io)?;
            Some(SavedSlateOverlay {
                width,
                height,
                blend_mode,
                rgba8,
            })
        } else {
            None
        };

        // Optional trailing Sections 6–8 (EOF-safe for earlier 5-section ARKVKSP2 files)
        let (universal_materials, material_table_hash, material_bindings, frame_params) =
            match read_u8(&mut r) {
                Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof => {
                    (Vec::new(), 0, Vec::new(), None)
                }
                Err(e) => return Err(io(e)),
                Ok(V2_LIVE_EXT_TAG) => {
                    // Section 6: UniversalMaterialGpu table
                    let table_hash = read_u64(&mut r).map_err(io)?;
                    let um_count = read_u32(&mut r).map_err(io)? as usize;
                    let mut u_mats = Vec::with_capacity(um_count);
                    let mut raw = [0u8; UniversalMaterialGpu::SIZE_BYTES];
                    for _ in 0..um_count {
                        r.read_exact(&mut raw).map_err(io)?;
                        u_mats.push(universal_material_from_le_bytes(&raw));
                    }

                    // Section 7: Per-material texture & slot bindings
                    let mb_count = read_u32(&mut r).map_err(io)? as usize;
                    let mut m_binds = Vec::with_capacity(mb_count);
                    for _ in 0..mb_count {
                        let key = read_u64(&mut r).map_err(io)?;
                        let material_slot = read_u32(&mut r).map_err(io)?;
                        let feature_flags = read_u32(&mut r).map_err(io)?;
                        let albedo_tex_key = read_u64(&mut r).map_err(io)?;
                        let normal_tex_key = read_u64(&mut r).map_err(io)?;
                        let orm_tex_key = read_u64(&mut r).map_err(io)?;
                        let emissive_tex_key = read_u64(&mut r).map_err(io)?;
                        m_binds.push(SavedMaterialBinding {
                            key,
                            binding: LiveMaterialBinding {
                                material_slot,
                                feature_flags,
                                albedo_tex_key,
                                normal_tex_key,
                                orm_tex_key,
                                emissive_tex_key,
                            },
                        });
                    }

                    // Section 8: Active LiveFrameParams
                    let has_fp = read_u8(&mut r).map_err(io)? != 0;
                    let fp = if has_fp {
                        Some(LiveFrameParams {
                            sun_intensity: read_f32(&mut r).map_err(io)?,
                            sun_color_rgb: read_f32x3(&mut r).map_err(io)?,
                            sky_intensity: read_f32(&mut r).map_err(io)?,
                            sky_zenith_rgb: read_f32x3(&mut r).map_err(io)?,
                            sky_horizon_rgb: read_f32x3(&mut r).map_err(io)?,
                            lower_hemisphere_rgb: read_f32x3(&mut r).map_err(io)?,
                            fog_density: read_f32(&mut r).map_err(io)?,
                            fog_height_falloff: read_f32(&mut r).map_err(io)?,
                            fog_inscattering_rgb: read_f32x3(&mut r).map_err(io)?,
                            fog_start_distance: read_f32(&mut r).map_err(io)?,
                            cloud_bottom_km: read_f32(&mut r).map_err(io)?,
                            cloud_height_km: read_f32(&mut r).map_err(io)?,
                            exposure_ev100: read_f32(&mut r).map_err(io)?,
                            bloom_intensity: read_f32(&mut r).map_err(io)?,
                            ao_intensity: read_f32(&mut r).map_err(io)?,
                        })
                    } else {
                        None
                    };
                    (u_mats, table_hash, m_binds, fp)
                }
                Ok(other) => {
                    return Err(format!(
                        "unknown ARKVKSP2 extension tag 0x{other:02x} in {}",
                        path.display()
                    ));
                }
            };

        // Optional trailing Section 9: exact recorded per-vertex tangents (EOF-safe for earlier
        // 5-section and 8-section ARKVKSP2 files, which retain UV-synthesized tangents).
        match read_u8(&mut r) {
            Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof => {}
            Err(e) => return Err(io(e)),
            Ok(V2_TANGENT_EXT_TAG) => {
                let mesh_tan_count = read_u32(&mut r).map_err(io)? as usize;
                for i in 0..mesh_tan_count {
                    let tans = read_pod_vec::<[f32; 4]>(&mut r).map_err(io)?;
                    if let Some(m) = base.meshes.get_mut(i) {
                        if tans.len() == m.vertices.len() {
                            for (v, t) in m.vertices.iter_mut().zip(tans) {
                                v.tangent = t;
                            }
                        }
                    }
                }
                let skel_tan_count = read_u32(&mut r).map_err(io)? as usize;
                for i in 0..skel_tan_count {
                    let tans = read_pod_vec::<[f32; 4]>(&mut r).map_err(io)?;
                    if let Some(m) = base.skinned_meshes.get_mut(i) {
                        if tans.len() == m.vertices.len() {
                            for (v, t) in m.vertices.iter_mut().zip(tans) {
                                v.tangent = t;
                            }
                        }
                    }
                }
                let nanite_tan_count = read_u32(&mut r).map_err(io)? as usize;
                for i in 0..nanite_tan_count {
                    let tans = read_pod_vec::<[f32; 4]>(&mut r).map_err(io)?;
                    if let Some(nm) = nanite_meshes.get_mut(i) {
                        if tans.len() == nm.vertices.len() {
                            for (v, t) in nm.vertices.iter_mut().zip(tans) {
                                v.tangent = t;
                            }
                        }
                    }
                }
            }
            Ok(other) => {
                return Err(format!(
                    "unknown ARKVKSP2 tangent extension tag 0x{other:02x} in {}",
                    path.display()
                ));
            }
        }

        Ok(Self {
            version: 2,
            base,
            materials,
            nanite_meshes,
            landscape_weightmaps,
            clutter_batches,
            slate_overlay,
            universal_materials,
            material_table_hash,
            material_bindings,
            frame_params,
        })
    }

    /// Merges any v2 clutter instance batches into a cloned `LiveFramePacket` so offline replay
    /// can draw them through the existing mesh pipelines alongside base draws.
    pub fn build_replay_packet(&self) -> LiveFramePacket {
        let mut pkt = LiveFramePacket {
            view_projection: self.base.packet.view_projection,
            inv_view_projection: self.base.packet.inv_view_projection,
            camera_world_z: self.base.packet.camera_world_z,
            water_level_rel_z: self.base.packet.water_level_rel_z,
            water_enabled: self.base.packet.water_enabled,
            time_seconds: self.base.packet.time_seconds,
            sun_direction: self.base.packet.sun_direction,
            sun_color: self.base.packet.sun_color,
            sun_intensity: self.base.packet.sun_intensity,
            instances: self.base.packet.instances.clone(),
            skinned_instances: self.base.packet.skinned_instances.clone(),
            bone_matrices: self.base.packet.bone_matrices.clone(),
            lights: self.base.packet.lights.clone(),
            draws: self.base.packet.draws.clone(),
            skinned_draws: self.base.packet.skinned_draws.clone(),
            landscape_draws: self.base.packet.landscape_draws.clone(),
        };
        for batch in &self.clutter_batches {
            if batch.instances.is_empty() {
                continue;
            }
            let mesh_idx_count = self
                .base
                .meshes
                .iter()
                .find(|m| m.key == batch.mesh_key)
                .map(|m| m.indices.len() as u32)
                .or_else(|| {
                    self.nanite_meshes
                        .iter()
                        .find(|m| m.key == batch.mesh_key)
                        .map(|m| m.indices.len() as u32)
                })
                .unwrap_or(0);
            if mesh_idx_count == 0 {
                continue;
            }
            let start = pkt.instances.len() as u32;
            pkt.instances.extend_from_slice(&batch.instances);
            let end = pkt.instances.len() as u32;
            pkt.draws.push(LiveMeshDraw {
                mesh_key: batch.mesh_key,
                texture_key: batch.texture_key,
                indices: 0..mesh_idx_count,
                instances: start..end,
                alpha_masked: batch.alpha_masked,
                two_sided: batch.two_sided,
                cast_shadow: batch.cast_shadow,
                near_shadow: batch.cast_shadow,
                shadow_only: false,
            });
        }
        pkt
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_v1_snapshot() -> SceneSnapshot {
        let ident = [
            [1.0, 0.0, 0.0, 0.0],
            [0.0, 1.0, 0.0, 0.0],
            [0.0, 0.0, 1.0, 0.0],
        ];
        SceneSnapshot {
            width: 320,
            height: 180,
            meshes: vec![SavedMesh {
                key: 101,
                vertices: vec![
                    LiveVertex {
                        pos: [0.0, 100.0, 0.0],
                        normal: [0.0, -1.0, 0.0],
                        uv: [0.0, 0.0],
                        tangent: [1.0, 0.0, 0.0, 1.0],
                    },
                    LiveVertex {
                        pos: [10.0, 100.0, 0.0],
                        normal: [0.0, -1.0, 0.0],
                        uv: [1.0, 0.0],
                        tangent: [1.0, 0.0, 0.0, 1.0],
                    },
                    LiveVertex {
                        pos: [5.0, 100.0, 10.0],
                        normal: [0.0, -1.0, 0.0],
                        uv: [0.5, 1.0],
                        tangent: [1.0, 0.0, 0.0, 1.0],
                    },
                ],
                indices: vec![0, 1, 2],
            }],
            skinned_meshes: Vec::new(),
            textures: vec![SavedTexture {
                key: 55,
                width: 2,
                height: 2,
                format: LiveTextureFormat::Rgba8Srgb,
                bytes: vec![200u8; 16],
            }],
            packet: LiveFramePacket {
                view_projection: [[1.0; 4]; 4],
                inv_view_projection: [[1.0; 4]; 4],
                camera_world_z: 120.0,
                water_level_rel_z: -50.0,
                water_enabled: true,
                time_seconds: 12.5,
                sun_direction: [0.3, -0.4, 0.86],
                sun_color: [1.0, 0.95, 0.88],
                sun_intensity: 3.1,
                instances: vec![LiveInstance {
                    rows: ident,
                    tint: [1.0, 1.0, 1.0, 0.0],
                    material_params: [0.7, 0.0, 0.0, 0.0],
                }],
                skinned_instances: Vec::new(),
                bone_matrices: Vec::new(),
                lights: Vec::new(),
                draws: vec![LiveMeshDraw {
                    mesh_key: 101,
                    texture_key: 55,
                    indices: 0..3,
                    instances: 0..1,
                    alpha_masked: false,
                    two_sided: false,
                    cast_shadow: true,
                    near_shadow: true,
                    shadow_only: false,
                }],
                skinned_draws: Vec::new(),
                landscape_draws: Vec::new(),
            },
        }
    }

    #[test]
    fn v1_snapshot_reads_cleanly_in_both_v1_and_v2_loaders() {
        let dir = std::env::temp_dir().join(format!("ark_snap_v1_{}", std::process::id()));
        let path = dir.join("scene_v1.bin");
        let mut snap = sample_v1_snapshot();
        snap.skinned_meshes.push(SavedSkinnedMesh {
            key: 202,
            vertices: vec![
                LiveSkinnedVertex {
                    pos: [0.0, 100.0, 10.0],
                    normal: [0.0, -1.0, 0.0],
                    uv: [0.0, 0.0],
                    tangent: [0.0; 4], // deliberately zeroed -> v1 read must synthesize real UV tangent!
                    joints: [0, 0, 0, 0],
                    weights: [1.0, 0.0, 0.0, 0.0],
                },
                LiveSkinnedVertex {
                    pos: [10.0, 100.0, 10.0],
                    normal: [0.0, -1.0, 0.0],
                    uv: [1.0, 0.0],
                    tangent: [0.0; 4],
                    joints: [0, 0, 0, 0],
                    weights: [1.0, 0.0, 0.0, 0.0],
                },
                LiveSkinnedVertex {
                    pos: [0.0, 100.0, 0.0],
                    normal: [0.0, -1.0, 0.0],
                    uv: [0.0, 1.0],
                    tangent: [0.0; 4],
                    joints: [0, 0, 0, 0],
                    weights: [1.0, 0.0, 0.0, 0.0],
                },
            ],
            indices: vec![0, 1, 2],
        });
        snap.save_to_file(&path).expect("save v1");

        let loaded_v1 = SceneSnapshot::load_from_file(&path).expect("load v1");
        assert_eq!(loaded_v1.width, 320);
        assert_eq!(loaded_v1.meshes.len(), 1);
        assert_eq!(loaded_v1.skinned_meshes.len(), 1);
        assert_eq!(loaded_v1.textures.len(), 1);
        for v in &loaded_v1.meshes[0].vertices {
            assert!((v.tangent[0] - 1.0).abs() < 1e-4 && v.tangent[1].abs() < 1e-4 && v.tangent[2].abs() < 1e-4);
            assert_eq!(v.tangent[3], 1.0);
        }
        // Skinned wall facing -Y with +U = +X and +V = -Z => T = (+1, 0, 0), B = cross(N, T) * (-1) = (0, 0, -1)!
        for v in &loaded_v1.skinned_meshes[0].vertices {
            assert!((v.tangent[0] - 1.0).abs() < 1e-4 && v.tangent[1].abs() < 1e-4 && v.tangent[2].abs() < 1e-4);
            assert_eq!(v.tangent[3], -1.0);
        }

        let loaded_v2 = SceneSnapshotV2::load_from_file(&path).expect("load v1 via v2 reader");
        assert_eq!(loaded_v2.version, 1);
        assert_eq!(loaded_v2.base.width, 320);
        assert_eq!(loaded_v2.base.skinned_meshes[0].vertices[0].tangent[3], -1.0);
        assert!(loaded_v2.materials.is_empty());
        assert!(loaded_v2.nanite_meshes.is_empty());
        assert!(loaded_v2.landscape_weightmaps.is_empty());
        assert!(loaded_v2.clutter_batches.is_empty());
        assert!(loaded_v2.slate_overlay.is_none());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn v2_snapshot_roundtrips_all_pillars_and_is_v1_readable() {
        let dir = std::env::temp_dir().join(format!("ark_snap_v2_{}", std::process::id()));
        let path = dir.join("scene_v2.bin");

        let mut v2 = SceneSnapshotV2::from_v1(sample_v1_snapshot());
        v2.materials.push(SavedPbrMaterial {
            material_key: 9001,
            name: "MI_PalmFrond_Tropical".into(),
            albedo_tex_key: 55,
            normal_tex_key: 56,
            orm_tex_key: 57,
            emissive_tex_key: 0,
            base_tint: [0.45, 0.72, 0.22, 1.0],
            emissive_tint: [0.0, 0.0, 0.0, 0.0],
            pbr_scalars: [0.62, 0.0, 0.5, 1.0],
            alpha_cutoff: 0.33,
            flags: 0b111,
        });
        v2.nanite_meshes.push(SavedNaniteMesh {
            key: 7007,
            cluster_count: 14,
            lod_error_px: 0.85,
            vertices: vec![
                LiveVertex {
                    pos: [1.0, 2.0, 3.0],
                    normal: [0.0, 0.0, 1.0],
                    uv: [0.0, 0.0],
                    tangent: [1.0, 0.0, 0.0, -1.0],
                },
                LiveVertex {
                    pos: [4.0, 2.0, 3.0],
                    normal: [0.0, 0.0, 1.0],
                    uv: [1.0, 0.0],
                    tangent: [1.0, 0.0, 0.0, -1.0],
                },
                LiveVertex {
                    pos: [2.0, 5.0, 3.0],
                    normal: [0.0, 0.0, 1.0],
                    uv: [0.5, 1.0],
                    tangent: [1.0, 0.0, 0.0, -1.0],
                },
            ],
            indices: vec![0, 1, 2],
            material_keys: vec![9001],
        });
        v2.landscape_weightmaps.push(SavedLandscapeWeightmap {
            tile_mesh_key: 101,
            width: 4,
            height: 4,
            layer_count: 4,
            layer_names: vec![
                "BeachSand".into(),
                "WetSand".into(),
                "JungleGrass".into(),
                "CliffRock".into(),
            ],
            layer_albedo_keys: vec![1, 2, 3, 4],
            layer_normal_keys: vec![11, 12, 13, 14],
            splat_weights: vec![255, 0, 0, 0].repeat(16),
        });
        v2.clutter_batches.push(SavedClutterBatch {
            mesh_key: 7007,
            material_key: 9001,
            texture_key: 55,
            instances: vec![LiveInstance {
                rows: [
                    [1.0, 0.0, 0.0, 15.0],
                    [0.0, 1.0, 0.0, 25.0],
                    [0.0, 0.0, 1.0, 0.0],
                ],
                tint: [0.8, 0.75, 0.65, 0.0],
                material_params: [0.85, 0.0, 0.0, 0.0],
            }],
            alpha_masked: true,
            two_sided: true,
            cast_shadow: true,
        });
        v2.slate_overlay = Some(SavedSlateOverlay {
            width: 4,
            height: 2,
            blend_mode: 3,
            rgba8: vec![255, 220, 90, 128].repeat(8),
        });
        let mut custom_mat = UniversalMaterialGpu::default();
        custom_mat.tex_primary = [10, 11, 12, 13];
        custom_mat.tex_secondary = [14, 15, 16, 0x0201];
        custom_mat.flags_and_swizzle = [0x1F5, 0x3210, 0x0302_0100, 0xCAFE_BABE];
        custom_mat.base_color_alpha_clip = [0.45, 0.72, 0.22, 0.33];
        custom_mat.pbr_scalars = [0.62, 0.15, 0.95, 1.25];
        custom_mat.emissive_color_intensity = [0.2, 0.8, 1.0, 3.5];
        custom_mat.subsurface_color_strength = [0.4, 0.7, 0.1, 0.6];
        custom_mat.detail_triplanar_wind = [12.0, 0.4, 0.02, 0.35];
        custom_mat.coat_wetness_uv = [0.25, 0.10, 0.8, 2.0];
        v2.universal_materials = vec![UniversalMaterialGpu::default(), custom_mat];
        v2.material_table_hash = 0xDEAD_BEEF_1234_5678;
        v2.material_bindings = vec![SavedMaterialBinding {
            key: 9001,
            binding: LiveMaterialBinding {
                material_slot: 1,
                feature_flags: 0x1F5,
                albedo_tex_key: 55,
                normal_tex_key: 56,
                orm_tex_key: 57,
                emissive_tex_key: 58,
            },
        }];
        v2.frame_params = Some(LiveFrameParams {
            sun_intensity: 8.5,
            sun_color_rgb: [1.0, 0.92, 0.81],
            sky_intensity: 1.35,
            sky_zenith_rgb: [0.13, 0.41, 0.64],
            sky_horizon_rgb: [0.81, 0.86, 0.79],
            lower_hemisphere_rgb: [0.44, 0.32, 0.20],
            fog_density: 0.021,
            fog_height_falloff: 0.23,
            fog_inscattering_rgb: [0.65, 0.77, 0.83],
            fog_start_distance: 3800.0,
            cloud_bottom_km: 1.45,
            cloud_height_km: 3.60,
            exposure_ev100: -0.25,
            bloom_intensity: 0.18,
            ao_intensity: 0.95,
        });

        v2.save_to_file(&path).expect("save v2");
        let bytes_first = std::fs::read(&path).expect("read v2 bytes");

        // Backward-compatible base load from v2 file succeeds
        let base_only = SceneSnapshot::load_from_file(&path).expect("v1 loader reads v2 base");
        assert_eq!(base_only.width, 320);

        // Full v2 roundtrip preserves every pillar cleanly + byte-exact on re-save
        let back = SceneSnapshotV2::load_from_file(&path).expect("load v2");
        assert_eq!(back.version, 2);
        assert_eq!(back.materials, v2.materials);
        assert_eq!(back.nanite_meshes.len(), 1);
        assert_eq!(back.nanite_meshes[0].cluster_count, 14);
        assert_eq!(back.nanite_meshes[0].material_keys, vec![9001]);
        assert_eq!(back.landscape_weightmaps, v2.landscape_weightmaps);
        assert_eq!(back.clutter_batches.len(), 1);
        assert_eq!(back.clutter_batches[0].instances.len(), 1);
        assert_eq!(back.slate_overlay, v2.slate_overlay);
        assert_eq!(back.material_table_hash, v2.material_table_hash);
        assert_eq!(back.universal_materials, v2.universal_materials);
        assert_eq!(back.material_bindings, v2.material_bindings);
        assert_eq!(back.frame_params, v2.frame_params);

        // Verify exact tangents (including custom w = -1.0 on nanite mesh) roundtrip bit-for-bit!
        assert_eq!(back.base.meshes[0].vertices[0].tangent, [1.0, 0.0, 0.0, 1.0]);
        assert_eq!(back.nanite_meshes[0].vertices[0].tangent, [1.0, 0.0, 0.0, -1.0]);

        let path2 = dir.join("scene_v2_resaved.bin");
        back.save_to_file(&path2).expect("resave v2");
        let bytes_second = std::fs::read(&path2).expect("read resaved v2 bytes");
        assert_eq!(
            bytes_first, bytes_second,
            "ARKVKSP2 save -> load -> save must be byte-exact"
        );

        // Backward-compatibility 1: legacy 8-section ARKVKSP2 file (EOF right after frame_params,
        // before Section 9 V2_TANGENT_EXT_TAG) loads cleanly and synthesizes unit UV tangents!
        let tan_ext_len = 1
            + 4
            + v2.base
                .meshes
                .iter()
                .map(|m| 4 + m.vertices.len() * 16)
                .sum::<usize>()
            + 4
            + v2.base
                .skinned_meshes
                .iter()
                .map(|m| 4 + m.vertices.len() * 16)
                .sum::<usize>()
            + 4
            + v2.nanite_meshes
                .iter()
                .map(|m| 4 + m.vertices.len() * 16)
                .sum::<usize>();
        let legacy8_path = dir.join("scene_v2_legacy8.bin");
        std::fs::write(&legacy8_path, &bytes_first[..bytes_first.len() - tan_ext_len])
            .expect("write legacy 8-section v2");
        let legacy8 =
            SceneSnapshotV2::load_from_file(&legacy8_path).expect("load legacy 8-section v2");
        assert_eq!(legacy8.version, 2);
        assert_eq!(legacy8.universal_materials, v2.universal_materials);
        assert_eq!(legacy8.frame_params, v2.frame_params);
        for v in &legacy8.base.meshes[0].vertices {
            let len_sq = v.tangent[0] * v.tangent[0]
                + v.tangent[1] * v.tangent[1]
                + v.tangent[2] * v.tangent[2];
            assert!((len_sq - 1.0).abs() < 1e-4, "synthesized tangent must be unit: {:?}", v.tangent);
            assert!(v.tangent[3].abs() == 1.0);
        }
        for v in &legacy8.nanite_meshes[0].vertices {
            let len_sq = v.tangent[0] * v.tangent[0]
                + v.tangent[1] * v.tangent[1]
                + v.tangent[2] * v.tangent[2];
            assert!((len_sq - 1.0).abs() < 1e-4, "synthesized nanite tangent must be unit: {:?}", v.tangent);
        }

        // Backward-compatibility 2: legacy 5-section ARKVKSP2 file (EOF right after slate_overlay)
        // still loads cleanly with empty live PBR sections, frame_params = None, and synthesized tangents.
        // LiveFrameParams has 25 f32 scalars (100 bytes).
        let ext_len = tan_ext_len
            + 1
            + 8
            + 4
            + v2.universal_materials.len() * UniversalMaterialGpu::SIZE_BYTES
            + 4
            + v2.material_bindings.len() * (8 + 4 + 4 + 8 * 4)
            + 1
            + 25 * 4;
        let legacy_path = dir.join("scene_v2_legacy5.bin");
        std::fs::write(&legacy_path, &bytes_first[..bytes_first.len() - ext_len])
            .expect("write legacy 5-section v2");
        let legacy = SceneSnapshotV2::load_from_file(&legacy_path).expect("load legacy 5-section v2");
        assert_eq!(legacy.version, 2);
        assert_eq!(legacy.landscape_weightmaps, v2.landscape_weightmaps);
        assert_eq!(legacy.slate_overlay, v2.slate_overlay);
        assert!(legacy.universal_materials.is_empty());
        assert_eq!(legacy.material_table_hash, 0);
        assert!(legacy.material_bindings.is_empty());
        assert!(legacy.frame_params.is_none());
        assert!(
            legacy.base.meshes[0]
                .vertices
                .iter()
                .all(|v| (v.tangent[0] * v.tangent[0] + v.tangent[1] * v.tangent[1] + v.tangent[2] * v.tangent[2] - 1.0).abs() < 1e-4)
        );

        // Replay packet merges clutter batch cleanly
        let pkt = back.build_replay_packet();
        assert_eq!(pkt.draws.len(), 2);
        assert_eq!(pkt.instances.len(), 2);

        let _ = std::fs::remove_dir_all(&dir);
    }
}
