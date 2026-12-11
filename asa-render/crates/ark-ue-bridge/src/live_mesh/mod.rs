//! CPU-resident ASA 98.15 mesh geometry (positions, normals, UVs, sections), ISM transforms,
//! FNamePool strings, UMaterialInterface texture resolution, resident UTexture2D mips, and
//! ULandscapeComponent heightfield mesh extraction.

pub mod iostore_bulk;
pub mod ism;
pub mod landscape;
pub mod material_vt;
pub mod nanite;
pub mod skeletal;
pub mod static_mesh;
#[cfg(test)]
mod tests;

use crate::extract::is_valid_user_range;
use crate::MemoryReader;

pub use nanite::{
    decode_static_mesh_nanite, decode_static_mesh_nanite_budgeted_diag, decode_static_mesh_nanite_diag,
    decode_static_mesh_nanite_ex, decode_static_mesh_nanite_ex_diag, read_static_mesh_nanite_header,
    NaniteFallbackReason, NaniteResourcesMeta,
};

pub use ism::{read_fname, read_ism_batch, read_ism_cull_distances, read_object_name};
pub use landscape::{
    diagnose_chaos_heightfield, read_chaos_heightfield_mesh, read_chaos_heightfield_mesh_step, read_landscape_tile_mesh,
};
pub use material_vt::{
    diagnose_texture2d, expected_mip_bytes, morton_encode_2d, read_texture2d_mip, read_texture2d_mip_ex,
    read_virtual_texture_mip, resolve_material, resolve_pixel_format, vt_get_tile_offset,
};
pub use skeletal::{
    read_leader_pose_binding, read_leader_pose_bones, read_skeletal_mesh_materials, read_skeletal_ref_bases_inv_matrix,
    resolve_weak_object, skeletal_mesh_skinned_data, skeletal_mesh_triangles,
};
pub use static_mesh::{
    decimate_mesh_far_lod, read_override_materials, read_static_mesh_materials, static_mesh_lod_pair,
    static_mesh_triangles,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MeshSection {
    pub material_index: u32,
    pub first_index: u32,
    pub num_triangles: u32,
}

/// Diagnosed outcome of a Nanite decode attempt: either decoded geometry, or the EXACT
/// [`NaniteFallbackReason`] (stable `snake_case_code:...` token) that forced classic
/// `LODResources` — never an opaque "unspecified fallback" (Stage 3B.3).
pub struct NaniteDecodeReport {
    pub mesh: Option<MeshTriangles>,
    pub fallback_reason: Option<String>,
    pub used_nanite: bool,
}

/// Decodes a `UStaticMesh`'s near Nanite geometry (CPU-resident `RootData`/`StreamablePages`)
/// and reports the exact failure reason on fallback. `render_data_ptr` is only stamped onto the
/// returned [`MeshTriangles`]; pass `0` when unknown (the host overwrites it with the real
/// `FStaticMeshRenderData*`).
pub fn decode_static_mesh_nanite_report(
    reader: &impl MemoryReader,
    static_mesh_ptr: u64,
    render_data_ptr: u64,
    target_lod_error: f32,
) -> NaniteDecodeReport {
    match nanite::decode_static_mesh_nanite_diag(reader, static_mesh_ptr, target_lod_error) {
        Ok(decoded) => NaniteDecodeReport {
            mesh: Some(decoded.into_mesh_triangles(render_data_ptr, 0)),
            fallback_reason: None,
            used_nanite: true,
        },
        Err(reason) => NaniteDecodeReport {
            mesh: None,
            fallback_reason: Some(reason.to_string()),
            used_nanite: false,
        },
    }
}

/// Memory-free diagnosis for callers that already hold a [`NaniteResourcesMeta`] snapshot and
/// have no live memory reader (offline audits, cached headers): reports the exact fallback
/// reason when the header claims Nanite data that is not CPU-decodable, or `None` when resident
/// root/streamable pages exist. This is the `fallback_reason` vocabulary the host's parity
/// audit records instead of its old generic strings (Stage 3B.3).
pub fn diagnose_nanite_mesh(meta: &NaniteResourcesMeta) -> Option<String> {
    if meta.resources_ptr == 0 {
        return Some(nanite::NaniteFallbackReason::NaniteResourcesPtrNull.to_string());
    }
    if !meta.has_nanite_data() {
        return Some(
            meta.diagnose_missing_data()
                .expect("no-nanite-data meta must diagnose")
                .to_string(),
        );
    }
    if !meta.has_resident_root_data() && !meta.has_resident_streamable_pages() {
        return Some(
            meta.diagnose_missing_data()
                .expect("non-resident meta must diagnose")
                .to_string(),
        );
    }
    None
}

pub struct MeshTriangles {
    pub positions: Vec<[f32; 3]>,
    pub normals: Vec<[f32; 3]>,
    pub tangents: Vec<[f32; 4]>,
    pub uvs: Vec<[f32; 2]>,
    pub indices: Vec<u32>,
    pub sections: Vec<MeshSection>,
    pub render_data_ptr: u64,
    pub lod_index: u32,
}

/// Complete CPU-extracted skeletal mesh with remapped global skeleton joint indices,
/// normalized 4-influence skin weights, inverse bind matrices (`RefBasesInvMatrix`),
/// and `FSkeletalMaterial` pointers.
pub struct SkeletalMeshData {
    pub triangles: MeshTriangles,
    pub joints: Vec<[u16; 4]>,
    pub weights: Vec<[f32; 4]>,
    pub inv_bind_matrices: Vec<[[f32; 4]; 3]>,
    pub material_ptrs: Vec<u64>,
    pub has_skin_weights: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct MeshBuffers {
    positions: u64,
    vertex_count: usize,
    indices: u64,
    index_bytes: usize,
    index_stride: usize,
    tangents_ptr: u64,
    high_precision_tangents: bool,
    texcoords_ptr: u64,
    num_texcoords: usize,
    full_precision_uvs: bool,
    lod_ptr: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PixelFormatKind {
    Bgra8,
    Rgba8,
    Bc1,
    Bc2,
    Bc3,
    Bc4,
    Bc5,
    Bc7,
    G8,
    G16,
}

pub struct TextureMipData {
    pub width: u32,
    pub height: u32,
    pub format: PixelFormatKind,
    pub bytes: Vec<u8>,
}

/// Unreal `EBlendMode` subset relevant for opaque/masked/translucent routing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BlendModeKind {
    Opaque,
    Masked,
    Translucent,
}

#[derive(Clone, Debug)]
pub struct ResolvedMaterial {
    pub blend_mode: BlendModeKind,
    pub two_sided: bool,
    pub opacity_mask_clip: f32,
    pub base_color: Option<[f32; 4]>,
    pub albedo_texture_ptr: u64,
    pub material_name: String,
    pub texture_name: String,
}

impl Default for ResolvedMaterial {
    fn default() -> Self {
        Self {
            blend_mode: BlendModeKind::Opaque,
            two_sided: false,
            opacity_mask_clip: 0.333,
            base_color: None,
            albedo_texture_ptr: 0,
            material_name: String::new(),
            texture_name: String::new(),
        }
    }
}

pub struct LandscapeMeshData {
    pub positions: Vec<[f32; 3]>,
    pub normals: Vec<[f32; 3]>,
    pub uvs: Vec<[f32; 2]>,
    pub indices: Vec<u32>,
    pub min_local: [f32; 3],
    pub max_local: [f32; 3],
}

trait ReaderExt {
    fn read_u16_le(&self, addr: u64) -> Option<u16>;
    fn read_u32_le(&self, addr: u64) -> Option<u32>;
}

impl<R: MemoryReader> ReaderExt for R {
    #[inline]
    fn read_u16_le(&self, addr: u64) -> Option<u16> {
        let mut b = [0u8; 2];
        self.read_bytes(addr, &mut b).then(|| u16::from_le_bytes(b))
    }
    #[inline]
    fn read_u32_le(&self, addr: u64) -> Option<u32> {
        let mut b = [0u8; 4];
        self.read_bytes(addr, &mut b).then(|| u32::from_le_bytes(b))
    }
}

fn array_data(reader: &impl MemoryReader, field: u64) -> Option<u64> {
    let encoded = reader.read_u64(field)?;
    if encoded & 1 != 0 {
        field.checked_add_signed((encoded as i64) >> 24)
    } else {
        Some(encoded)
    }
}

fn position_buffer(reader: &impl MemoryReader, storage: u64, positions: u64, count: usize) -> Option<u64> {
    // FPositionVertexBuffer::AllocateData (0x03430C10) constructs
    // TStaticMeshVertexData<FVector3f> with its CPU array at +0x10.
    let object = reader.read_u64(storage)?;
    let data = array_data(reader, object + 0x10)?;
    let array_count = usize::try_from(reader.read_i32(object + 0x18)?).ok()?;
    (array_count == count && data == reader.read_u64(positions)?).then_some(data)
}

fn vertex_data_buffer(
    reader: &impl MemoryReader,
    storage: u64,
    cached_ptr: u64,
    expected_elements: usize,
) -> Option<u64> {
    let object = reader.read_u64(storage)?;
    if !is_valid_user_range(object, 0x24) {
        return None;
    }
    let data = array_data(reader, object + 0x10)?;
    let array_count = usize::try_from(reader.read_i32(object + 0x18)?).ok()?;
    let ptr = reader.read_u64(cached_ptr).unwrap_or(0);
    if array_count >= expected_elements && data != 0 && (ptr == 0 || ptr == data) {
        Some(data)
    } else {
        None
    }
}

/// Convert IEEE 754 binary16 (half-precision float) to f32.
#[inline]
pub fn f16_to_f32(bits: u16) -> f32 {
    let sign = u32::from(bits >> 15) << 31;
    let exp = u32::from((bits >> 10) & 0x1F);
    let mant = u32::from(bits & 0x03FF);
    if exp == 0 {
        if mant == 0 {
            f32::from_bits(sign)
        } else {
            // Subnormal half-float
            let mut m = mant;
            let mut e = 127 - 14;
            while (m & 0x0400) == 0 {
                m <<= 1;
                e -= 1;
            }
            m &= 0x03FF;
            f32::from_bits(sign | (e << 23) | (m << 13))
        }
    } else if exp == 31 {
        // Inf / NaN -> clamp to 0.0 for UV safety
        0.0
    } else {
        let e = exp + (127 - 15);
        f32::from_bits(sign | (e << 23) | (mant << 13))
    }
}

/// Compute smooth area-weighted vertex normals when CPU tangent buffers are absent.
pub fn compute_smooth_normals(positions: &[[f32; 3]], indices: &[u32]) -> Vec<[f32; 3]> {
    let mut normals = vec![[0.0f32; 3]; positions.len()];
    for tri in indices.chunks_exact(3) {
        let (i0, i1, i2) = (tri[0] as usize, tri[1] as usize, tri[2] as usize);
        if i0 >= positions.len() || i1 >= positions.len() || i2 >= positions.len() {
            continue;
        }
        let p0 = positions[i0];
        let p1 = positions[i1];
        let p2 = positions[i2];
        let e1 = [p1[0] - p0[0], p1[1] - p0[1], p1[2] - p0[2]];
        let e2 = [p2[0] - p0[0], p2[1] - p0[1], p2[2] - p0[2]];
        // UE left-handed cross product for outward normal
        let nx = e2[1] * e1[2] - e2[2] * e1[1];
        let ny = e2[2] * e1[0] - e2[0] * e1[2];
        let nz = e2[0] * e1[1] - e2[1] * e1[0];
        for idx in [i0, i1, i2] {
            normals[idx][0] += nx;
            normals[idx][1] += ny;
            normals[idx][2] += nz;
        }
    }
    for n in &mut normals {
        let len_sq = n[0] * n[0] + n[1] * n[1] + n[2] * n[2];
        if len_sq > 1e-12 {
            let inv = len_sq.sqrt().recip();
            n[0] *= inv;
            n[1] *= inv;
            n[2] *= inv;
        } else {
            *n = [0.0, 0.0, 1.0];
        }
    }
    normals
}

/// Constructs a deterministic unit tangent `[tx, ty, tz, +1.0]` orthogonal to `normal`.
#[inline]
pub fn orthonormal_tangent(normal: [f32; 3]) -> [f32; 4] {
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

/// Deterministic area-weighted MikkTSpace-style triangle-UV tangent generation (`[tx, ty, tz, w]`)
/// where `T = +dP/du`, `B = cross(N, T) * w` matches `+dP/dv` (DirectX / UE5 `-Y` normal map
/// convention), and vertices with degenerate UVs fall back cleanly to [`orthonormal_tangent`].
pub fn compute_mikkt_tangents(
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

        // Weight each triangle's normalized UV basis by 2x geometric area so stretched UV shells
        // never overpower large clean triangles.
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
            // B = cross(N, T) * w must align with accumulated +dP/dv (tan2).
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
