//! Chaos `FHeightField` and `ULandscapeComponent` heightfield mesh extraction,
//! mesh sampling, and landscape world-coordinate transforms.

use super::offsets;
use super::{
    HF_HEIGHTS_TARRAY, HF_HEIGHT_PER_UNIT, HF_MAX_VALUE, HF_MIN_VALUE, HF_NUM_COLS, HF_NUM_ROWS, HF_REF_GEOMETRY_PTR,
    HF_SCALE_XYZ,
};
use crate::extract::is_valid_user_range;
use crate::live_mesh::material_vt::read_texture2d_mip;
use crate::live_mesh::{LandscapeMeshData, PixelFormatKind, ReaderExt};
use crate::{LandscapeTilePod, MemoryReader, TransformPod};

/// Diagnostic summary of a `ULandscapeHeightfieldCollisionComponent`'s `HeightfieldRef -> Chaos::FHeightField`.
pub fn diagnose_chaos_heightfield(reader: &impl MemoryReader, hf_ref_ptr: u64) -> String {
    if !is_valid_user_range(hf_ref_ptr, 0x40) {
        return format!("hf_ref={hf_ref_ptr:#x} invalid");
    }
    let Some(hf_ptr) = reader.read_u64(hf_ref_ptr + HF_REF_GEOMETRY_PTR) else {
        return format!("hf_ref={hf_ref_ptr:#x} unreadable");
    };
    if !is_valid_user_range(hf_ptr, 0xB0) {
        return format!("hf_ptr={hf_ptr:#x} invalid");
    }
    let heights = reader.read_tarray_header(hf_ptr + HF_HEIGHTS_TARRAY);
    let sx = reader.read_f64(hf_ptr + HF_SCALE_XYZ).unwrap_or(f64::NAN);
    let sy = reader.read_f64(hf_ptr + HF_SCALE_XYZ + 8).unwrap_or(f64::NAN);
    let sz = reader.read_f64(hf_ptr + HF_SCALE_XYZ + 16).unwrap_or(f64::NAN);
    let min_v = reader.read_f64(hf_ptr + HF_MIN_VALUE).unwrap_or(f64::NAN);
    let max_v = reader.read_f64(hf_ptr + HF_MAX_VALUE).unwrap_or(f64::NAN);
    let rows = reader.read_u16_le(hf_ptr + HF_NUM_ROWS).unwrap_or(0);
    let cols = reader.read_u16_le(hf_ptr + HF_NUM_COLS).unwrap_or(0);
    let hpu = reader.read_f64(hf_ptr + HF_HEIGHT_PER_UNIT).unwrap_or(f64::NAN);
    format!(
        "hf={hf_ptr:#x} rows={rows} cols={cols} heights={:?} scale=[{sx:.2},{sy:.2},{sz:.4}] min={min_v:.1} max={max_v:.1} hpu={hpu:.6}",
        heights.map(|h| (h.data, h.num))
    )
}

/// Extracts a real terrain triangle mesh from a live `ULandscapeHeightfieldCollisionComponent`'s
/// CPU-resident `Chaos::FHeightField` (16-bit heights, exact world scale, smooth normals).
/// Coordinates are already scaled by `Chaos::FHeightField::Scale`, so the caller transforms by
/// `ComponentToWorld` rotation + translation ONLY (unit scale).
pub fn read_chaos_heightfield_mesh(reader: &impl MemoryReader, tile: &LandscapeTilePod) -> Option<LandscapeMeshData> {
    read_chaos_heightfield_mesh_step(reader, tile, 0)
}

/// Extracts a real terrain triangle mesh from a live `ULandscapeHeightfieldCollisionComponent`'s
/// CPU-resident `Chaos::FHeightField` with an optional grid stride (`0` = auto `1` or `2`).
pub fn read_chaos_heightfield_mesh_step(
    reader: &impl MemoryReader,
    tile: &LandscapeTilePod,
    requested_step: usize,
) -> Option<LandscapeMeshData> {
    let hf_ref_ptr = tile.heightmap_texture_ptr;
    if !is_valid_user_range(hf_ref_ptr, 0x40) {
        return None;
    }
    let hf_ptr = reader.read_u64(hf_ref_ptr + HF_REF_GEOMETRY_PTR)?;
    if !is_valid_user_range(hf_ptr, 0xB0) {
        return None;
    }
    let heights_arr = reader.read_tarray_header(hf_ptr + HF_HEIGHTS_TARRAY)?;
    let num_rows = usize::from(reader.read_u16_le(hf_ptr + HF_NUM_ROWS)?);
    let num_cols = usize::from(reader.read_u16_le(hf_ptr + HF_NUM_COLS)?);
    if !(2..=513).contains(&num_rows) || !(2..=513).contains(&num_cols) {
        return None;
    }
    let total_samples = num_rows.checked_mul(num_cols)?;
    if (heights_arr.num as usize) < total_samples {
        return None;
    }
    let scale_x = reader.read_f64(hf_ptr + HF_SCALE_XYZ)?;
    let scale_y = reader.read_f64(hf_ptr + HF_SCALE_XYZ + 8)?;
    let scale_z = reader.read_f64(hf_ptr + HF_SCALE_XYZ + 16)?;
    if !scale_x.is_finite()
        || !scale_y.is_finite()
        || !scale_z.is_finite()
        || scale_x.abs() < 1e-4
        || scale_y.abs() < 1e-4
    {
        return None;
    }
    let min_val = reader.read_f64(hf_ptr + HF_MIN_VALUE).unwrap_or(-32768.0);
    let height_per_unit = reader.read_f64(hf_ptr + HF_HEIGHT_PER_UNIT).unwrap_or(1.0);
    let use_min_hpu = min_val.is_finite() && height_per_unit.is_finite() && height_per_unit > 0.0;

    let raw_bytes_len = total_samples * 2;
    if !is_valid_user_range(heights_arr.data, raw_bytes_len) {
        return None;
    }
    let mut raw = vec![0u8; raw_bytes_len];
    if !reader.read_bytes(heights_arr.data, &mut raw) {
        return None;
    }

    let step = if requested_step >= 1 {
        requested_step
    } else if num_rows > 96 || num_cols > 96 {
        2
    } else {
        1
    };
    let mut xs: Vec<usize> = (0..num_cols).step_by(step).collect();
    if *xs.last().unwrap() != num_cols - 1 {
        xs.push(num_cols - 1);
    }
    let mut ys: Vec<usize> = (0..num_rows).step_by(step).collect();
    if *ys.last().unwrap() != num_rows - 1 {
        ys.push(num_rows - 1);
    }
    let nx = xs.len();
    let ny = ys.len();

    let mut positions = Vec::with_capacity(nx * ny);
    let mut uvs = Vec::with_capacity(nx * ny);
    let mut min_local = [f32::INFINITY; 3];
    let mut max_local = [f32::NEG_INFINITY; 3];
    for &row in &ys {
        for &col in &xs {
            let idx = row * num_cols + col;
            let h16 = u16::from_le_bytes([raw[idx * 2], raw[idx * 2 + 1]]);
            let unscaled_h = if use_min_hpu {
                min_val + f64::from(h16) * height_per_unit
            } else {
                f64::from(h16) - 32768.0
            };
            let px = (col as f64 * scale_x) as f32;
            let py = (row as f64 * scale_y) as f32;
            let pz = (unscaled_h * scale_z) as f32;
            let p = [px, py, pz];
            for k in 0..3 {
                min_local[k] = min_local[k].min(p[k]);
                max_local[k] = max_local[k].max(p[k]);
            }
            positions.push(p);
            uvs.push([
                (tile.section_base_x as f32 + col as f32) * 0.25,
                (tile.section_base_y as f32 + row as f32) * 0.25,
            ]);
        }
    }

    let mut normals = Vec::with_capacity(nx * ny);
    for iy in 0..ny {
        let y0 = iy.saturating_sub(1);
        let y1 = (iy + 1).min(ny - 1);
        for ix in 0..nx {
            let x0 = ix.saturating_sub(1);
            let x1 = (ix + 1).min(nx - 1);
            let p_x0 = positions[iy * nx + x0];
            let p_x1 = positions[iy * nx + x1];
            let p_y0 = positions[y0 * nx + ix];
            let p_y1 = positions[y1 * nx + ix];
            let dx = (p_x1[0] - p_x0[0]).abs().max(1.0);
            let dy = (p_y1[1] - p_y0[1]).abs().max(1.0);
            let dz_dx = (p_x1[2] - p_x0[2]) / dx;
            let dz_dy = (p_y1[2] - p_y0[2]) / dy;
            let n = [-dz_dx, -dz_dy, 1.0f32];
            let inv = (n[0] * n[0] + n[1] * n[1] + n[2] * n[2]).sqrt().recip();
            normals.push([n[0] * inv, n[1] * inv, n[2] * inv]);
        }
    }

    let mut indices = Vec::with_capacity((nx - 1) * (ny - 1) * 6);
    for iy in 0..(ny - 1) {
        for ix in 0..(nx - 1) {
            let i00 = (iy * nx + ix) as u32;
            let i10 = (iy * nx + ix + 1) as u32;
            let i01 = ((iy + 1) * nx + ix) as u32;
            let i11 = ((iy + 1) * nx + ix + 1) as u32;
            indices.extend_from_slice(&[i00, i01, i10, i10, i01, i11]);
        }
    }

    Some(LandscapeMeshData {
        positions,
        normals,
        uvs,
        indices,
        min_local,
        max_local,
    })
}

/// Extracts a real terrain triangle mesh from a live `ULandscapeComponent` or
/// `ULandscapeHeightfieldCollisionComponent` (`_pad0 == 1` -> Chaos `FHeightField`).
pub fn read_landscape_tile_mesh(
    reader: &impl MemoryReader,
    exe_base: u64,
    tile: &LandscapeTilePod,
) -> Option<LandscapeMeshData> {
    if tile._pad0 == 1 {
        return read_chaos_heightfield_mesh(reader, tile);
    }
    if tile.heightmap_texture_ptr == 0
        || tile.component_size_quads <= 0
        || tile.component_size_quads > 512
        || tile.subsection_size_quads <= 0
        || tile.num_subsections <= 0
        || tile.num_subsections > 4
    {
        return None;
    }
    let mip = read_texture2d_mip(reader, exe_base, tile.heightmap_texture_ptr, 2048)?;
    if !matches!(
        mip.format,
        PixelFormatKind::Bgra8 | PixelFormatKind::Rgba8 | PixelFormatKind::G16
    ) {
        return None;
    }
    let fmt = mip.format;
    let w = mip.width as usize;
    let h = mip.height as usize;

    let comp_quads = tile.component_size_quads as usize;
    let sub_quads = tile.subsection_size_quads as usize;
    let num_subs = tile.num_subsections as usize;
    let sub_verts = sub_quads + 1;

    // HeightmapScaleBias: (ScaleU, ScaleV, BiasU, BiasV) in normalized [0, 1] UV space.
    let [sx, sy, bx, by] = tile.heightmap_scale_bias;
    if !sx.is_finite() || !sy.is_finite() || !bx.is_finite() || !by.is_finite() {
        return None;
    }

    // Downsample step=2 for large 127+ quad components to keep GPU terrain raster <0.3 ms.
    let step = if comp_quads > 64 { 2 } else { 1 };
    let mut xs: Vec<usize> = (0..=comp_quads).step_by(step).collect();
    if *xs.last().unwrap() != comp_quads {
        xs.push(comp_quads);
    }
    let mut ys: Vec<usize> = (0..=comp_quads).step_by(step).collect();
    if *ys.last().unwrap() != comp_quads {
        ys.push(comp_quads);
    }
    let nx = xs.len();
    let ny = ys.len();

    let sample_height = |qx: usize, qy: usize| -> f32 {
        // Map component quad coord -> subsection index + local subsection vertex coord.
        let sub_x = (qx / sub_quads).min(num_subs - 1);
        let sub_y = (qy / sub_quads).min(num_subs - 1);
        let lx = qx - sub_x * sub_quads;
        let ly = qy - sub_y * sub_quads;
        // Subsection UV offset in UE5: each subsection occupies sub_verts texels.
        let tex_x_f = bx * (w as f64) + (sub_x * sub_verts + lx) as f64 * (sx * (w as f64));
        let tex_y_f = by * (h as f64) + (sub_y * sub_verts + ly) as f64 * (sy * (h as f64));
        let tx = (tex_x_f.round() as isize).clamp(0, (w - 1) as isize) as usize;
        let ty = (tex_y_f.round() as isize).clamp(0, (h - 1) as isize) as usize;
        let h16 = match fmt {
            PixelFormatKind::Bgra8 => {
                let off = (ty * w + tx) * 4;
                (u16::from(mip.bytes[off + 2]) << 8) | u16::from(mip.bytes[off + 1])
            }
            PixelFormatKind::Rgba8 => {
                let off = (ty * w + tx) * 4;
                (u16::from(mip.bytes[off]) << 8) | u16::from(mip.bytes[off + 1])
            }
            PixelFormatKind::G16 => {
                let off = (ty * w + tx) * 2;
                u16::from_le_bytes([mip.bytes[off], mip.bytes[off + 1]])
            }
            _ => 32768,
        };
        // UE5 LANDSCAPE_ZSCALE = 1 / 128 in component local units (before ComponentToWorld scale).
        (f32::from(h16) - 32768.0) * (1.0 / 128.0)
    };

    let mut positions = Vec::with_capacity(nx * ny);
    let mut uvs = Vec::with_capacity(nx * ny);
    let mut min_local = [f32::INFINITY; 3];
    let mut max_local = [f32::NEG_INFINITY; 3];
    for &qy in &ys {
        for &qx in &xs {
            let z = sample_height(qx, qy);
            let p = [qx as f32, qy as f32, z];
            for k in 0..3 {
                min_local[k] = min_local[k].min(p[k]);
                max_local[k] = max_local[k].max(p[k]);
            }
            positions.push(p);
            uvs.push([
                (tile.section_base_x as f32 + qx as f32) * 0.25,
                (tile.section_base_y as f32 + qy as f32) * 0.25,
            ]);
        }
    }

    // Smooth finite-difference local normals (accounting for component XYZ scale ratio).
    let scale_x = tile.transform.scale_xyz[0].abs().max(1.0) as f32;
    let scale_y = tile.transform.scale_xyz[1].abs().max(1.0) as f32;
    let scale_z = tile.transform.scale_xyz[2].abs().max(1.0) as f32;
    let mut normals = Vec::with_capacity(nx * ny);
    for iy in 0..ny {
        let y0 = iy.saturating_sub(1);
        let y1 = (iy + 1).min(ny - 1);
        let dy = (ys[y1] - ys[y0]).max(1) as f32 * scale_y;
        for ix in 0..nx {
            let x0 = ix.saturating_sub(1);
            let x1 = (ix + 1).min(nx - 1);
            let dx = (xs[x1] - xs[x0]).max(1) as f32 * scale_x;
            let dz_dx = (positions[iy * nx + x1][2] - positions[iy * nx + x0][2]) * scale_z / dx;
            let dz_dy = (positions[y1 * nx + ix][2] - positions[y0 * nx + ix][2]) * scale_z / dy;
            let n = [-dz_dx, -dz_dy, 1.0f32];
            let inv = (n[0] * n[0] + n[1] * n[1] + n[2] * n[2]).sqrt().recip();
            normals.push([n[0] * inv, n[1] * inv, n[2] * inv]);
        }
    }

    let mut indices = Vec::with_capacity((nx - 1) * (ny - 1) * 6);
    for iy in 0..(ny - 1) {
        for ix in 0..(nx - 1) {
            let i00 = (iy * nx + ix) as u32;
            let i10 = (iy * nx + ix + 1) as u32;
            let i01 = ((iy + 1) * nx + ix) as u32;
            let i11 = ((iy + 1) * nx + ix + 1) as u32;
            // Upward-facing winding in UE left-handed (+X right, +Y forward, +Z up) space.
            indices.extend_from_slice(&[i00, i01, i10, i10, i01, i11]);
        }
    }

    Some(LandscapeMeshData {
        positions,
        normals,
        uvs,
        indices,
        min_local,
        max_local,
    })
}

/// Resolves the live `ULandscapeComponent*` pointer from a `LandscapeTilePod`.
///
/// - When `tile._pad0 == 0`, `tile.component_ptr` is already a `ULandscapeComponent*`.
/// - When `tile._pad0 == 1`, `tile.component_ptr` is a `ULandscapeHeightfieldCollisionComponent*`,
///   and this follows `RenderComponentRef` (`+0x0730`, verified at `0x049B4DD5`) to the paired
///   `ULandscapeComponent*`.
pub fn resolve_landscape_render_component(reader: &impl MemoryReader, tile: &LandscapeTilePod) -> Option<u64> {
    if tile._pad0 == 0 {
        return is_valid_user_range(tile.component_ptr, 0x800).then_some(tile.component_ptr);
    }
    if !is_valid_user_range(tile.component_ptr, 0x770) {
        return None;
    }
    let render_comp = reader.read_u64(tile.component_ptr + offsets::COLLISION_RENDER_COMPONENT_REF)?;
    is_valid_user_range(render_comp, 0x800).then_some(render_comp)
}

/// Reads `ALandscapeProxy::LandscapeComponents` (`+0x0688`) into a `Vec<u64>`.
pub fn read_landscape_proxy_components(reader: &impl MemoryReader, proxy_ptr: u64) -> Vec<u64> {
    read_pointer_tarray(reader, proxy_ptr, offsets::PROXY_LANDSCAPE_COMPONENTS, 4096)
}

/// Reads `ALandscapeProxy::FoliageComponents` (`+0x06A8`, `TArray<UHierarchicalInstancedStaticMeshComponent*>`)
/// so ground-clutter grass/pebble/twig HISM components owned by the landscape proxy are never missed.
pub fn read_landscape_proxy_foliage_components(reader: &impl MemoryReader, proxy_ptr: u64) -> Vec<u64> {
    read_pointer_tarray(reader, proxy_ptr, offsets::PROXY_FOLIAGE_COMPONENTS, 4096)
}

/// Reads `ALandscapeProxy::LandscapeMaterial` (`+0x0650`).
pub fn read_landscape_proxy_material(reader: &impl MemoryReader, proxy_ptr: u64) -> Option<u64> {
    if !is_valid_user_range(proxy_ptr, 0x660) {
        return None;
    }
    let mat = reader.read_u64(proxy_ptr + offsets::PROXY_LANDSCAPE_MATERIAL)?;
    is_valid_user_range(mat, 0x40).then_some(mat)
}

pub(crate) fn read_pointer_tarray(
    reader: &impl MemoryReader,
    base_ptr: u64,
    field_offset: u64,
    cap: usize,
) -> Vec<u64> {
    if !is_valid_user_range(base_ptr, (field_offset + 16) as usize) {
        return Vec::new();
    }
    let Some(hdr) = reader.read_tarray_header(base_ptr + field_offset) else {
        return Vec::new();
    };
    let count = (hdr.num as usize).min(cap);
    if count == 0 || !is_valid_user_range(hdr.data, count * 8) {
        return Vec::new();
    }
    let mut raw = vec![0u8; count * 8];
    if !reader.read_bytes(hdr.data, &mut raw) {
        return Vec::new();
    }
    raw.chunks_exact(8)
        .map(|c| u64::from_le_bytes(c.try_into().unwrap()))
        .filter(|&p| is_valid_user_range(p, 0x20))
        .collect()
}

/// Infers regular `(nx, ny)` grid dimensions from a `LandscapeMeshData` emitted by
/// `read_chaos_heightfield_mesh` or `read_landscape_tile_mesh`.
pub(crate) fn infer_mesh_grid_dims(mesh: &LandscapeMeshData) -> Option<(usize, usize)> {
    let n = mesh.positions.len();
    if n < 4 || mesh.normals.len() != n {
        return None;
    }
    // Find row stride from the first row's monotonic X sweep.
    let y0 = mesh.positions[0][1];
    let mut nx = 1usize;
    while nx < n && (mesh.positions[nx][1] - y0).abs() < 1e-3 && mesh.positions[nx][0] > mesh.positions[nx - 1][0] {
        nx += 1;
    }
    if nx >= 2 && n % nx == 0 {
        let ny = n / nx;
        if ny >= 2 {
            return Some((nx, ny));
        }
    }
    let side = (n as f64).sqrt().round() as usize;
    (side >= 2 && side * side == n).then_some((side, side))
}

/// Bilinearly interpolates position and re-normalized surface normal from a regular `(nx, ny)` heightfield mesh.
pub(crate) fn sample_heightfield_mesh(
    mesh: &LandscapeMeshData,
    nx: usize,
    ny: usize,
    u: f32,
    v: f32,
) -> ([f32; 3], [f32; 3]) {
    let fx = u.clamp(0.0, 1.0) * (nx - 1) as f32;
    let fy = v.clamp(0.0, 1.0) * (ny - 1) as f32;
    let x0 = (fx.floor() as usize).min(nx - 1);
    let y0 = (fy.floor() as usize).min(ny - 1);
    let x1 = (x0 + 1).min(nx - 1);
    let y1 = (y0 + 1).min(ny - 1);
    let tx = fx - x0 as f32;
    let ty = fy - y0 as f32;

    let i00 = y0 * nx + x0;
    let i10 = y0 * nx + x1;
    let i01 = y1 * nx + x0;
    let i11 = y1 * nx + x1;

    let a = (1.0 - tx) * (1.0 - ty);
    let b = tx * (1.0 - ty);
    let c = (1.0 - tx) * ty;
    let d = tx * ty;

    let mut pos = [0.0f32; 3];
    let mut nrm = [0.0f32; 3];
    for k in 0..3 {
        pos[k] = mesh.positions[i00][k] * a
            + mesh.positions[i10][k] * b
            + mesh.positions[i01][k] * c
            + mesh.positions[i11][k] * d;
        nrm[k] =
            mesh.normals[i00][k] * a + mesh.normals[i10][k] * b + mesh.normals[i01][k] * c + mesh.normals[i11][k] * d;
    }
    (pos, normalize3(nrm))
}

pub(crate) fn transform_landscape_local_point(tile: &LandscapeTilePod, local: [f32; 3], is_chaos: bool) -> [f64; 3] {
    let s = if is_chaos {
        [1.0, 1.0, 1.0]
    } else {
        tile.transform.scale_xyz
    };
    let scaled = [
        f64::from(local[0]) * s[0],
        f64::from(local[1]) * s[1],
        f64::from(local[2]) * s[2],
    ];
    let rotated = rotate_vec3_quat_f64(tile.transform.rotation_xyzw, scaled);
    [
        rotated[0] + tile.transform.translation_xyz[0],
        rotated[1] + tile.transform.translation_xyz[1],
        rotated[2] + tile.transform.translation_xyz[2],
    ]
}

pub(crate) fn transform_landscape_normal(tile: &LandscapeTilePod, local_normal: [f32; 3]) -> [f32; 3] {
    let r = rotate_vec3_quat_f64(
        tile.transform.rotation_xyzw,
        [
            f64::from(local_normal[0]),
            f64::from(local_normal[1]),
            f64::from(local_normal[2]),
        ],
    );
    normalize3([r[0] as f32, r[1] as f32, r[2] as f32])
}

#[inline]
fn rotate_vec3_quat_f64(q: [f64; 4], v: [f64; 3]) -> [f64; 3] {
    let len_sq = q[0] * q[0] + q[1] * q[1] + q[2] * q[2] + q[3] * q[3];
    if !len_sq.is_finite() || len_sq < 1e-12 {
        return v;
    }
    let inv = len_sq.sqrt().recip();
    let (qx, qy, qz, qw) = (q[0] * inv, q[1] * inv, q[2] * inv, q[3] * inv);
    let tx = 2.0 * (qy * v[2] - qz * v[1]);
    let ty = 2.0 * (qz * v[0] - qx * v[2]);
    let tz = 2.0 * (qx * v[1] - qy * v[0]);
    [
        v[0] + qw * tx + (qy * tz - qz * ty),
        v[1] + qw * ty + (qz * tx - qx * tz),
        v[2] + qw * tz + (qx * ty - qy * tx),
    ]
}

#[inline]
pub(crate) fn dist_xy(a: [f64; 3], b: [f64; 3]) -> f64 {
    let dx = b[0] - a[0];
    let dy = b[1] - a[1];
    (dx * dx + dy * dy).sqrt()
}

#[inline]
pub(crate) fn normalize3(v: [f32; 3]) -> [f32; 3] {
    let len_sq = v[0] * v[0] + v[1] * v[1] + v[2] * v[2];
    if len_sq > 1e-12 && len_sq.is_finite() {
        let inv = len_sq.sqrt().recip();
        [v[0] * inv, v[1] * inv, v[2] * inv]
    } else {
        [0.0, 0.0, 1.0]
    }
}

#[inline]
fn cross3(a: [f32; 3], b: [f32; 3]) -> [f32; 3] {
    [
        a[1] * b[2] - a[2] * b[1],
        a[2] * b[0] - a[0] * b[2],
        a[0] * b[1] - a[1] * b[0],
    ]
}

/// Builds a right-handed orthonormal `[basis_x, basis_y, basis_z]` frame whose `+Z` axis matches
/// `up_axis` and whose tangent plane is rotated by `yaw_rad`, returning `(basis_cols, quat_xyzw)`.
pub(crate) fn build_aligned_yaw_frame(up_axis: [f32; 3], yaw_rad: f32) -> ([[f32; 3]; 3], [f32; 4]) {
    let z = normalize3(up_axis);
    let ref_x = if z[2].abs() < 0.999 {
        [1.0f32, 0.0, 0.0]
    } else {
        [0.0f32, 1.0, 0.0]
    };
    let t0 = normalize3(cross3(z, ref_x));
    let b0 = normalize3(cross3(z, t0));
    let (sy, cy) = yaw_rad.sin_cos();
    let x = normalize3([
        t0[0] * cy + b0[0] * sy,
        t0[1] * cy + b0[1] * sy,
        t0[2] * cy + b0[2] * sy,
    ]);
    let y = normalize3(cross3(z, x));
    let q = basis_to_quat(x, y, z);
    ([x, y, z], q)
}

fn basis_to_quat(x: [f32; 3], y: [f32; 3], z: [f32; 3]) -> [f32; 4] {
    let m00 = x[0];
    let m01 = y[0];
    let m02 = z[0];
    let m10 = x[1];
    let m11 = y[1];
    let m12 = z[1];
    let m20 = x[2];
    let m21 = y[2];
    let m22 = z[2];
    let tr = m00 + m11 + m22;
    let q = if tr > 0.0 {
        let s = (tr + 1.0).sqrt() * 2.0;
        [(m21 - m12) / s, (m02 - m20) / s, (m10 - m01) / s, 0.25 * s]
    } else if m00 > m11 && m00 > m22 {
        let s = (1.0 + m00 - m11 - m22).sqrt() * 2.0;
        [0.25 * s, (m01 + m10) / s, (m02 + m20) / s, (m21 - m12) / s]
    } else if m11 > m22 {
        let s = (1.0 + m11 - m00 - m22).sqrt() * 2.0;
        [(m01 + m10) / s, 0.25 * s, (m12 + m21) / s, (m02 - m20) / s]
    } else {
        let s = (1.0 + m22 - m00 - m11).sqrt() * 2.0;
        [(m02 + m20) / s, (m12 + m21) / s, 0.25 * s, (m10 - m01) / s]
    };
    let len = (q[0] * q[0] + q[1] * q[1] + q[2] * q[2] + q[3] * q[3]).sqrt();
    if len > 1e-6 && len.is_finite() {
        [q[0] / len, q[1] / len, q[2] / len, q[3] / len]
    } else {
        [0.0, 0.0, 0.0, 1.0]
    }
}

/// Ensures `TransformPod` stays referenced even if callers import only heightfield APIs.
#[inline]
#[allow(dead_code)]
fn _assert_transform_pod_align(_: &TransformPod) {}
