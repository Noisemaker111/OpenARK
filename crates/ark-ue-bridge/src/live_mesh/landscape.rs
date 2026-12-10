//! Chaos 16-bit FHeightField and ULandscapeComponent heightmap tile mesh generation.

use crate::extract::is_valid_user_range;
use crate::{LandscapeTilePod, MemoryReader};

use super::material_vt::read_texture2d_mip;
use super::{LandscapeMeshData, PixelFormatKind, ReaderExt};

/// Chaos::FHeightField offsets verified against ArkAscended.exe 98.15:
/// - `ULandscapeHeightfieldCollisionComponent + 0x768`: `FHeightfieldGeometryRef*` (0x049CAE9F)
/// - `FHeightfieldGeometryRef + 0x30`: `Chaos::FHeightField*` (0x049CB3BF)
/// - `Chaos::FHeightField + 0x20`: `TArray<uint16> Heights` (0x021F7E84 -> 0x0220BFB0)
/// - `Chaos::FHeightField + 0x50`: `FVec3 Scale` (`[f64; 3]`, 0x049CB3FF & 0x021F7E95)
/// - `Chaos::FHeightField + 0x80`: `MinValue: f64`, `+0x88`: `MaxValue: f64` (0x021F7F7D..A8)
/// - `Chaos::FHeightField + 0x90`: `NumRows: u16`, `+0x92`: `NumCols: u16` (0x021F8063..94)
/// - `Chaos::FHeightField + 0x98`: `Range: f64`, `+0xA0`: `HeightPerUnit: f64` (0x021F8143..821D)
pub(super) const HF_REF_GEOMETRY_PTR: u64 = 0x30;
pub(super) const HF_HEIGHTS_TARRAY: u64 = 0x20;
pub(super) const HF_SCALE_XYZ: u64 = 0x50;
pub(super) const HF_MIN_VALUE: u64 = 0x80;
pub(super) const HF_MAX_VALUE: u64 = 0x88;
pub(super) const HF_NUM_ROWS: u64 = 0x90;
pub(super) const HF_NUM_COLS: u64 = 0x92;
pub(super) const HF_HEIGHT_PER_UNIT: u64 = 0xA0;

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
pub fn read_chaos_heightfield_mesh(
    reader: &impl MemoryReader,
    tile: &LandscapeTilePod,
) -> Option<LandscapeMeshData> {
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
