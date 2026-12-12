//! GPU-driven frustum + Hi-Z occlusion culler and zero-allocation `DrawIndexedIndirectCommand` batcher.
//!
//! Designed to process **100,000 static/foliage instances + 500 animated skeletal dinos** in `< 1.0 ms`
//! on CPU (mirroring the exact culling math used in the GPU compute culler) with zero per-frame heap
//! allocations once `CullWorkspace` is warmed up.

use bytemuck::{Pod, Zeroable};
use rayon::prelude::*;

use crate::math::{extract_frustum_planes_zo, Mat4};
use crate::scene_abi::{
    unpack_bucket, vis_mask, MeshAssetDesc, MeshInstance, PipelineBucket, SceneFrameHeader, SkeletalInstance,
};

/// Exact binary layout of Vulkan `VkDrawIndexedIndirectCommand`, D3D12 `D3D12_DRAW_INDEXED_ARGUMENTS`,
/// and wgpu `DrawIndexedIndirectArgs` (20 bytes).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Pod, Zeroable)]
pub struct DrawIndexedIndirectCommand {
    pub index_count: u32,
    pub instance_count: u32,
    pub first_index: u32,
    pub base_vertex: i32,
    pub first_instance: u32,
}

const _: () = {
    assert!(core::mem::size_of::<DrawIndexedIndirectCommand>() == 20);
};

/// Contiguous slice of indirect commands belonging to one `PipelineBucket`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct BucketDrawRange {
    pub bucket: u8,
    pub command_offset: u32,
    pub command_count: u32,
    pub total_instances: u32,
}

/// Metadata accompanying each emitted `DrawIndexedIndirectCommand` (for pipeline/material binding or stats).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct DrawBatchMeta {
    pub bucket: u8,
    pub lod_level: u8,
    pub material_handle: u32,
    pub mesh_handle: u32,
}

/// Per-frame culling & batching counters.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CullStats {
    pub input_instances: u32,
    pub input_skeletal: u32,
    pub skipped_vis_mask: u32,
    pub culled_frustum: u32,
    pub culled_hiz: u32,
    pub visible_instances: u32,
    pub visible_skeletal: u32,
    pub indirect_batch_count: u32,
    pub skeletal_batch_count: u32,
}

/// Precomputed 6-plane frustum with absolute normal components for branchless center+extent AABB tests.
#[derive(Clone, Copy, Debug)]
pub struct FrustumPlanes {
    pub nx: [f32; 6],
    pub ny: [f32; 6],
    pub nz: [f32; 6],
    pub d: [f32; 6],
    pub ax: [f32; 6],
    pub ay: [f32; 6],
    pub az: [f32; 6],
}

impl FrustumPlanes {
    #[inline]
    pub fn from_view_proj(vp: &Mat4) -> Self {
        let planes = extract_frustum_planes_zo(vp);
        let mut out = Self {
            nx: [0.0; 6],
            ny: [0.0; 6],
            nz: [0.0; 6],
            d: [0.0; 6],
            ax: [0.0; 6],
            ay: [0.0; 6],
            az: [0.0; 6],
        };
        for i in 0..6 {
            let p = planes[i];
            out.nx[i] = p[0];
            out.ny[i] = p[1];
            out.nz[i] = p[2];
            out.d[i] = p[3];
            out.ax[i] = p[0].abs();
            out.ay[i] = p[1].abs();
            out.az[i] = p[2].abs();
        }
        out
    }

    /// Branchless AABB-vs-frustum test using center `(cx, cy, cz)` and half-extents `(ex, ey, ez)`.
    /// Returns `true` if the AABB intersects or lies inside the frustum.
    #[inline(always)]
    pub fn intersects_aabb_ce(&self, cx: f32, cy: f32, cz: f32, ex: f32, ey: f32, ez: f32) -> bool {
        // Unrolled across all 6 planes for auto-vectorization and zero inner loop overhead.
        let d0 = cx * self.nx[0]
            + cy * self.ny[0]
            + cz * self.nz[0]
            + self.d[0]
            + (ex * self.ax[0] + ey * self.ay[0] + ez * self.az[0]);
        let d1 = cx * self.nx[1]
            + cy * self.ny[1]
            + cz * self.nz[1]
            + self.d[1]
            + (ex * self.ax[1] + ey * self.ay[1] + ez * self.az[1]);
        let d2 = cx * self.nx[2]
            + cy * self.ny[2]
            + cz * self.nz[2]
            + self.d[2]
            + (ex * self.ax[2] + ey * self.ay[2] + ez * self.az[2]);
        let d3 = cx * self.nx[3]
            + cy * self.ny[3]
            + cz * self.nz[3]
            + self.d[3]
            + (ex * self.ax[3] + ey * self.ay[3] + ez * self.az[3]);
        let d4 = cx * self.nx[4]
            + cy * self.ny[4]
            + cz * self.nz[4]
            + self.d[4]
            + (ex * self.ax[4] + ey * self.ay[4] + ez * self.az[4]);
        let d5 = cx * self.nx[5]
            + cy * self.ny[5]
            + cz * self.nz[5]
            + self.d[5]
            + (ex * self.ax[5] + ey * self.ay[5] + ez * self.az[5]);

        (d0 >= 0.0) & (d1 >= 0.0) & (d2 >= 0.0) & (d3 >= 0.0) & (d4 >= 0.0) & (d5 >= 0.0)
    }

    #[inline(always)]
    pub fn intersects_aabb_minmax(&self, min: [f32; 3], max: [f32; 3]) -> bool {
        let cx = 0.5 * (min[0] + max[0]);
        let cy = 0.5 * (min[1] + max[1]);
        let cz = 0.5 * (min[2] + max[2]);
        let ex = 0.5 * (max[0] - min[0]);
        let ey = 0.5 * (max[1] - min[1]);
        let ez = 0.5 * (max[2] - min[2]);
        self.intersects_aabb_ce(cx, cy, cz, ex, ey, ez)
    }
}

/// Hierarchical-Z (Hi-Z) conservative depth pyramid for occlusion culling (`[0, 1]` standard-Z where
/// `0.0` = near, `1.0` = far, and each coarser mip stores the conservative `max` depth of its 2×2 child texels).
#[derive(Clone, Debug)]
pub struct HiZPyramid {
    pub width: u32,
    pub height: u32,
    /// Flat mip storage; `mip_offsets[m]` gives the starting index for mip `m`.
    data: Vec<f32>,
    mip_dims: Vec<(u32, u32)>,
    mip_offsets: Vec<usize>,
}

impl HiZPyramid {
    /// Allocates an empty Hi-Z pyramid cleared to `1.0` (far plane = nothing occluded).
    pub fn new(width: u32, height: u32) -> Self {
        let width = width.max(1);
        let height = height.max(1);
        let mut mip_dims = Vec::new();
        let mut mip_offsets = Vec::new();
        let mut total = 0usize;
        let (mut w, mut h) = (width, height);
        loop {
            mip_dims.push((w, h));
            mip_offsets.push(total);
            total += (w as usize) * (h as usize);
            if w == 1 && h == 1 {
                break;
            }
            w = (w >> 1).max(1);
            h = (h >> 1).max(1);
        }
        Self {
            width,
            height,
            data: vec![1.0; total],
            mip_dims,
            mip_offsets,
        }
    }

    /// Builds all conservative `max` mip levels from a base depth buffer (`width * height` floats in `[0, 1]`).
    pub fn build_from_depth(&mut self, base_depth: &[f32]) {
        let base_len = (self.width as usize) * (self.height as usize);
        assert_eq!(base_depth.len(), base_len, "Hi-Z base depth size mismatch");
        self.data[..base_len].copy_from_slice(base_depth);
        self.rebuild_mips();
    }

    /// Stamps an axis-aligned rectangular occluder into mip 0 (useful for tests and analytic occluders)
    /// and updates the mip hierarchy.
    pub fn stamp_ndc_occluder(&mut self, ndc_min_x: f32, ndc_max_x: f32, ndc_min_y: f32, ndc_max_y: f32, depth: f32) {
        let w = self.width as i32;
        let h = self.height as i32;
        let x0 = (((ndc_min_x * 0.5 + 0.5) * w as f32).floor() as i32).clamp(0, w - 1);
        let x1 = (((ndc_max_x * 0.5 + 0.5) * w as f32).ceil() as i32).clamp(0, w - 1);
        // NDC +Y is top, UV +Y is bottom
        let y0 = (((-ndc_max_y * 0.5 + 0.5) * h as f32).floor() as i32).clamp(0, h - 1);
        let y1 = (((-ndc_min_y * 0.5 + 0.5) * h as f32).ceil() as i32).clamp(0, h - 1);

        let stride = self.width as usize;
        for y in y0..=y1 {
            let row = (y as usize) * stride;
            for x in x0..=x1 {
                let idx = row + x as usize;
                if depth < self.data[idx] {
                    self.data[idx] = depth;
                }
            }
        }
        self.rebuild_mips();
    }

    fn rebuild_mips(&mut self) {
        for m in 1..self.mip_dims.len() {
            let (pw, ph) = self.mip_dims[m - 1];
            let (cw, ch) = self.mip_dims[m];
            let p_off = self.mip_offsets[m - 1];
            let c_off = self.mip_offsets[m];
            for y in 0..ch {
                let py0 = (y * 2).min(ph - 1);
                let py1 = (y * 2 + 1).min(ph - 1);
                for x in 0..cw {
                    let px0 = (x * 2).min(pw - 1);
                    let px1 = (x * 2 + 1).min(pw - 1);
                    let d00 = self.data[p_off + (py0 * pw + px0) as usize];
                    let d10 = self.data[p_off + (py0 * pw + px1) as usize];
                    let d01 = self.data[p_off + (py1 * pw + px0) as usize];
                    let d11 = self.data[p_off + (py1 * pw + px1) as usize];
                    self.data[c_off + (y * cw + x) as usize] = d00.max(d10).max(d01).max(d11);
                }
            }
        }
    }

    pub fn mip_count(&self) -> usize {
        self.mip_dims.len()
    }

    /// Tests whether a world-space AABB is **strictly occluded** behind the Hi-Z pyramid.
    /// Uses incremental 8-corner projection (1 matrix multiply + 7 vector adds).
    /// Returns `true` if provably occluded (safe to skip), `false` if potentially visible.
    #[inline]
    pub fn is_aabb_occluded(&self, vp: &Mat4, min: [f32; 3], max: [f32; 3]) -> bool {
        let sx = max[0] - min[0];
        let sy = max[1] - min[1];
        let sz = max[2] - min[2];

        // Base corner (min.x, min.y, min.z, 1.0)
        let c000 = [
            vp[0][0] * min[0] + vp[1][0] * min[1] + vp[2][0] * min[2] + vp[3][0],
            vp[0][1] * min[0] + vp[1][1] * min[1] + vp[2][1] * min[2] + vp[3][1],
            vp[0][2] * min[0] + vp[1][2] * min[1] + vp[2][2] * min[2] + vp[3][2],
            vp[0][3] * min[0] + vp[1][3] * min[1] + vp[2][3] * min[2] + vp[3][3],
        ];
        let dx = [vp[0][0] * sx, vp[0][1] * sx, vp[0][2] * sx, vp[0][3] * sx];
        let dy = [vp[1][0] * sy, vp[1][1] * sy, vp[1][2] * sy, vp[1][3] * sy];
        let dz = [vp[2][0] * sz, vp[2][1] * sz, vp[2][2] * sz, vp[2][3] * sz];

        let add4 = |a: [f32; 4], b: [f32; 4]| [a[0] + b[0], a[1] + b[1], a[2] + b[2], a[3] + b[3]];
        let c100 = add4(c000, dx);
        let c010 = add4(c000, dy);
        let c110 = add4(c100, dy);
        let c001 = add4(c000, dz);
        let c101 = add4(c100, dz);
        let c011 = add4(c010, dz);
        let c111 = add4(c110, dz);

        let corners = [c000, c100, c010, c110, c001, c101, c011, c111];
        let mut ndc_min_x = f32::INFINITY;
        let mut ndc_max_x = f32::NEG_INFINITY;
        let mut ndc_min_y = f32::INFINITY;
        let mut ndc_max_y = f32::NEG_INFINITY;
        let mut min_z = f32::INFINITY;

        for c in corners {
            // If any corner crosses or sits behind the near plane, conservatively treat as visible.
            if c[3] <= 1e-4 {
                return false;
            }
            let inv_w = c[3].recip();
            let x = c[0] * inv_w;
            let y = c[1] * inv_w;
            let z = c[2] * inv_w;
            ndc_min_x = ndc_min_x.min(x);
            ndc_max_x = ndc_max_x.max(x);
            ndc_min_y = ndc_min_y.min(y);
            ndc_max_y = ndc_max_y.max(y);
            min_z = min_z.min(z);
        }

        if min_z <= 0.0 {
            return false;
        }

        let u0 = (ndc_min_x * 0.5 + 0.5).clamp(0.0, 1.0);
        let u1 = (ndc_max_x * 0.5 + 0.5).clamp(0.0, 1.0);
        let v0 = (-ndc_max_y * 0.5 + 0.5).clamp(0.0, 1.0);
        let v1 = (-ndc_min_y * 0.5 + 0.5).clamp(0.0, 1.0);

        let rect_w = (u1 - u0) * (self.width as f32);
        let rect_h = (v1 - v0) * (self.height as f32);
        let max_dim = rect_w.max(rect_h).max(1.0);
        let mip = (max_dim.log2().ceil() as usize).min(self.mip_dims.len() - 1);

        let (mw, mh) = self.mip_dims[mip];
        let off = self.mip_offsets[mip];
        let x0 = ((u0 * mw as f32).floor() as u32).min(mw - 1);
        let x1 = ((u1 * mw as f32).floor() as u32).min(mw - 1);
        let y0 = ((v0 * mh as f32).floor() as u32).min(mh - 1);
        let y1 = ((v1 * mh as f32).floor() as u32).min(mh - 1);

        // Conservative max depth across the 4 corner texels at the chosen mip level.
        let d00 = self.data[off + (y0 * mw + x0) as usize];
        let d10 = self.data[off + (y0 * mw + x1) as usize];
        let d01 = self.data[off + (y1 * mw + x0) as usize];
        let d11 = self.data[off + (y1 * mw + x1) as usize];
        let occluder_max_z = d00.max(d10).max(d01).max(d11);

        min_z > occluder_max_z + 1e-5
    }
}

/// Compact Structure-of-Arrays (SoA) bounds representation for maximum cache efficiency when
/// culling 100k+ persistent world instances (32 bytes/instance vs 144 bytes AoS = 4.5× less memory BW).
#[derive(Clone, Debug, Default)]
pub struct CullBoundsSoA {
    pub cx: Vec<f32>,
    pub cy: Vec<f32>,
    pub cz: Vec<f32>,
    pub ex: Vec<f32>,
    pub ey: Vec<f32>,
    pub ez: Vec<f32>,
    /// Packed `(vis_mask_bit0:1 | bucket:3 | lod:4 | material:24 | mesh:32)` for O(1) batch key build.
    pub packed_meta: Vec<u64>,
}

impl CullBoundsSoA {
    pub fn from_instances(instances: &[MeshInstance]) -> Self {
        let n = instances.len();
        let mut soa = Self {
            cx: Vec::with_capacity(n),
            cy: Vec::with_capacity(n),
            cz: Vec::with_capacity(n),
            ex: Vec::with_capacity(n),
            ey: Vec::with_capacity(n),
            ez: Vec::with_capacity(n),
            packed_meta: Vec::with_capacity(n),
        };
        for inst in instances {
            soa.cx.push(0.5 * (inst.aabb_min[0] + inst.aabb_max[0]));
            soa.cy.push(0.5 * (inst.aabb_min[1] + inst.aabb_max[1]));
            soa.cz.push(0.5 * (inst.aabb_min[2] + inst.aabb_max[2]));
            soa.ex.push(0.5 * (inst.aabb_max[0] - inst.aabb_min[0]));
            soa.ey.push(0.5 * (inst.aabb_max[1] - inst.aabb_min[1]));
            soa.ez.push(0.5 * (inst.aabb_max[2] - inst.aabb_min[2]));
            let vis_bit = u64::from((inst.vis_mask & vis_mask::MAIN_VIEW) != 0);
            let bucket = u64::from(unpack_bucket(inst.lod_flags) as u8);
            let mat = u64::from(inst.material_handle & 0x00FF_FFFF);
            let mesh = u64::from(inst.mesh_handle);
            soa.packed_meta
                .push((mesh << 32) | (mat << 8) | (bucket << 1) | vis_bit);
        }
        soa
    }

    #[inline]
    pub fn len(&self) -> usize {
        self.cx.len()
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.cx.is_empty()
    }
}

/// Generation-stamped open-addressing hash slot so resetting the batch map between frames is O(1).
#[derive(Clone, Copy, Debug, Default)]
struct BatchMapSlot {
    key: u64,
    batch_id: u32,
    generation: u32,
}

#[derive(Clone, Copy, Debug, Default)]
struct BatchAccum {
    key: u64,
    bucket: u8,
    lod_level: u8,
    material_handle: u32,
    mesh_handle: u32,
    count: u32,
    write_cursor: u32,
}

#[derive(Clone, Copy, Debug, Default)]
struct ChunkSurvivor {
    batch_key: u64,
    instance_idx: u32,
}

#[derive(Clone, Debug, Default)]
struct ChunkScratch {
    survivors: Vec<ChunkSurvivor>,
    skipped_vis: u32,
    culled_frustum: u32,
    culled_hiz: u32,
}

/// Reusable, zero-per-frame-allocation culling & indirect-draw batching workspace.
pub struct CullWorkspace {
    /// Emitted indirect draw commands sorted contiguously by `PipelineBucket`.
    pub indirect_commands: Vec<DrawIndexedIndirectCommand>,
    /// Matching metadata for each entry in `indirect_commands`.
    pub batch_meta: Vec<DrawBatchMeta>,
    /// Flat indirection table read by vertex shaders (`visible_instance_indices[first_instance + gl_InstanceIndex]`).
    pub visible_instance_indices: Vec<u32>,
    /// Per-bucket command ranges into `indirect_commands`.
    pub bucket_ranges: [BucketDrawRange; PipelineBucket::COUNT],

    /// Separate indirect commands & indirection indices for skeletal dino instances.
    pub skeletal_commands: Vec<DrawIndexedIndirectCommand>,
    pub skeletal_batch_meta: Vec<DrawBatchMeta>,
    pub visible_skeletal_indices: Vec<u32>,

    pub stats: CullStats,

    // Pre-allocated internal scratch (never freed/reallocated on steady-state frames).
    batch_table: Vec<BatchMapSlot>,
    batch_table_mask: usize,
    generation: u32,
    accum_batches: Vec<BatchAccum>,
    bucket_order: Vec<u32>,
    pair_scratch: Vec<(u32, u32)>,
    chunk_scratch: Vec<ChunkScratch>,
}

const PARALLEL_CHUNK_SIZE: usize = 4096;

#[inline(always)]
fn pack_batch_key(bucket: u8, lod: u8, material_handle: u32, mesh_handle: u32) -> u64 {
    ((bucket as u64) << 60)
        | ((lod as u64 & 0xF) << 56)
        | ((material_handle as u64 & 0x00FF_FFFF) << 32)
        | (mesh_handle as u64)
}

#[inline(always)]
fn hash_key(mut x: u64) -> usize {
    x ^= x >> 33;
    x = x.wrapping_mul(0xff51_afd7_ed55_8ccd);
    x ^= x >> 33;
    x as usize
}

mod workspace;

#[cfg(test)]
mod tests;
