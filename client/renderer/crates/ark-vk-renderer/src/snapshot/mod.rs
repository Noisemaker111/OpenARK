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
    LiveBoneMatrix, LiveFramePacket, LiveFrameParams, LiveInstance, LiveLandscapeDraw, LiveLight, LiveMaterialBinding,
    LiveMeshDraw, LiveSkinnedDraw, LiveSkinnedInstance, LiveSkinnedVertex, LiveTextureFormat, LiveVertex,
    UniversalMaterialGpu,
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
            let sign_w = if handed.is_finite() && handed < 0.0 { -1.0 } else { 1.0 };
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

fn upgrade_legacy_skinned_vertices(legacy: Vec<LegacyLiveSkinnedVertex>, indices: &[u32]) -> Vec<LiveSkinnedVertex> {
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

mod borrowed;
mod io;
mod v2;

#[cfg(test)]
mod tests;

pub use borrowed::{write_v2_snapshot_borrowed, BorrowedSnapshotV2};
pub use io::{universal_material_from_le_bytes, universal_material_to_exact_le_bytes};
